//! Stream a partition a gzip member at a time, keeping the stored page layout described by `gzip`.
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

use flate2::{CrcReader, bufread::DeflateDecoder};
use mmap_io::MemoryMappedFile;

use crate::error::{Error, Result};
use crate::gzip::{MAGIC, PAGE_PAYLOAD, PAGE_STORED};

// CFB starts each read by walking the sector chain. Fetch many pages per read.
const STORED_BUFFER: usize = 8 << 20;
const MEMBER_MEMORY: usize = 16 << 20;
const HEADER_BYTES: u64 = 256 << 10;
pub const MAX_PARTITION_OUTPUT: u64 = 16 << 30;

/// An immutable temporary partition shared by the inventory and geometry passes.
pub(crate) struct DiskPartition {
    mapping: MemoryMappedFile,
    // Drop the mapping before deleting the file on Windows.
    _file: tempfile::TempPath,
}

impl DiskPartition {
    pub(crate) fn new(revit: &mut crate::Revit, name: &str, limit: usize) -> Result<Option<Self>> {
        let context = |error| Error::Io(format!("temporary partition {name}: {error}"));
        let mut writer = BufWriter::with_capacity(1 << 20, tempfile::NamedTempFile::new().map_err(context)?);
        let len = revit.copy_partition(name, &mut writer, limit)?.bytes;
        let file = writer.into_inner().map_err(|error| context(error.into_error()))?.into_temp_path();
        if len == 0 {
            return Ok(None);
        }
        // Only this reader owns the temporary file, and all writers are closed before mapping it.
        let mapping = MemoryMappedFile::open_ro(&file).map_err(|error| Error::Io(format!("temporary partition {name}: {error}")))?;
        Ok(Some(Self { mapping, _file: file }))
    }

    pub(crate) fn len(&self) -> u64 {
        self.mapping.len()
    }

    pub(crate) fn with_bytes<T>(&self, name: &str, visit: impl FnOnce(&[u8]) -> T) -> Result<T> {
        let bytes = self.mapping.as_slice(0, self.len()).map_err(|error| Error::Io(format!("temporary partition {name}: {error}")))?;
        Ok(visit(&bytes))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PartitionStats {
    pub bytes: usize,
    pub members: usize,
    pub trailers_ok: usize,
    pub skipped: usize,
}

pub(crate) fn copy_stream(
    stream: impl Read + Seek,
    stored: u64,
    name: &str,
    output: &mut impl Write,
    limit: usize,
) -> Result<PartitionStats> {
    let mut reader = BufReader::with_capacity(PAGE_PAYLOAD, Pages::new(stream, stored));
    let mut stats = PartitionStats::default();
    let mut last = None;
    // Keep an incomplete member separate, so corrupt deflate data never reaches the output.
    let mut member = tempfile::spooled_tempfile(MEMBER_MEMORY);
    let io = |error| Error::Io(format!("stream {name}: {error}"));
    while let Some(at) = find_magic(&mut reader).map_err(io)? {
        let remaining = limit.saturating_sub(stats.bytes);
        match inflate_member(&mut reader, &mut member, remaining) {
            Ok((bytes, _)) if bytes > remaining as u64 => {
                return Err(Error::TooMuch { stream: name.into(), limit });
            }
            Ok((bytes, trailer)) => {
                member.rewind().map_err(io)?;
                io::copy(&mut member, output).map_err(io)?;
                stats.bytes += bytes as usize;
                stats.members += 1;
                stats.trailers_ok += usize::from(trailer);
            }
            Err(error)
                if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidInput) =>
            {
                stats.skipped += 1;
                last = Some(Error::BadDeflate { stream: name.into(), offset: at as usize, reason: error.to_string() });
                reader.seek(SeekFrom::Start(at + 1)).map_err(io)?;
            }
            Err(error) => return Err(io(error)),
        }
        if member.is_rolled() {
            member = tempfile::spooled_tempfile(MEMBER_MEMORY);
        } else {
            member.rewind().map_err(io)?;
            member.set_len(0).map_err(io)?;
        }
    }
    if stats.members == 0 { Err(last.unwrap_or_else(|| Error::NoGzip(name.into()))) } else { Ok(stats) }
}

/// A seekable view of the payload bytes, with runs omitted only from complete stored pages.
struct Pages<R> {
    raw: BufReader<R>,
    payload_in_pages: u64,
    len: u64,
    at: u64,
    raw_at: u64,
}

impl<R: Read> Pages<R> {
    fn new(raw: R, stored: u64) -> Self {
        let payload_in_pages = stored / PAGE_STORED as u64 * PAGE_PAYLOAD as u64;
        let len = payload_in_pages + stored % PAGE_STORED as u64;
        Self { raw: BufReader::with_capacity(STORED_BUFFER, raw), payload_in_pages, len, at: 0, raw_at: 0 }
    }
}

impl<R: Read + Seek> Read for Pages<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let page = self.at / PAGE_PAYLOAD as u64;
        let in_page = self.at % PAGE_PAYLOAD as u64;
        let (raw_at, remaining) = if self.at < self.payload_in_pages {
            (page * PAGE_STORED as u64 + in_page, PAGE_PAYLOAD as u64 - in_page)
        } else {
            let raw_start = self.payload_in_pages / PAGE_PAYLOAD as u64 * PAGE_STORED as u64;
            (raw_start + self.at - self.payload_in_pages, self.len - self.at)
        };
        let take = out.len().min(remaining as usize);
        if take == 0 {
            return Ok(0);
        }
        if raw_at != self.raw_at {
            if let Ok(delta) = i64::try_from(i128::from(raw_at) - i128::from(self.raw_at)) {
                self.raw.seek_relative(delta)?;
            } else {
                self.raw.seek(SeekFrom::Start(raw_at))?;
            }
            self.raw_at = raw_at;
        }
        let count = self.raw.read(&mut out[..take])?;
        if count == 0 {
            return Err(io::Error::other("the partition ends before the declared stream length"));
        }
        self.at += count as u64;
        self.raw_at += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for Pages<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let at = match position {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(delta) => self.at.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        self.at =
            at.filter(|&at| at <= self.len).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek outside the partition"))?;
        Ok(self.at)
    }
}

/// Find the next header, retaining the two bytes that can straddle a buffer boundary.
fn find_magic(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<u64>> {
    let finder = memchr::memmem::Finder::new(&MAGIC);
    let mut at = reader.stream_position()?;
    let mut tail = [0; 2];
    let mut held = 0;
    loop {
        let data = reader.fill_buf()?;
        if data.is_empty() {
            return Ok(None);
        }
        let head = data.len().min(2);
        let mut joint = [0; 4];
        joint[..held].copy_from_slice(&tail[..held]);
        joint[held..held + head].copy_from_slice(&data[..head]);
        if let Some(hit) = finder.find(&joint[..held + head]) {
            let start = at - (held - hit) as u64;
            reader.seek(SeekFrom::Start(start))?;
            return Ok(Some(start));
        }
        if let Some(hit) = finder.find(data) {
            reader.consume(hit);
            return Ok(Some(at + hit as u64));
        }
        let len = data.len();
        if len >= 2 {
            tail.copy_from_slice(&data[len - 2..]);
            held = 2;
        } else {
            let available = held + head;
            held = available.min(2);
            tail[..held].copy_from_slice(&joint[available - held..available]);
        }
        reader.consume(len);
        at += len as u64;
    }
}

fn inflate_member(reader: &mut (impl BufRead + Seek), member: &mut impl Write, limit: usize) -> io::Result<(u64, bool)> {
    read_header(reader)?;
    let mut decoded = CrcReader::new(DeflateDecoder::new(&mut *reader)).take((limit as u64).saturating_add(1));
    let bytes = io::copy(&mut decoded, member)?;
    if bytes > limit as u64 {
        return Ok((bytes, false));
    }
    let crc = decoded.into_inner().crc().sum();
    let end = reader.stream_position()?;
    let mut trailer = [0; 8];
    match reader.read_exact(&mut trailer) {
        Ok(()) => {
            if trailer[..4] == crc.to_le_bytes() && trailer[4..] == (bytes as u32).to_le_bytes() {
                return Ok((bytes, true));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(error) => return Err(error),
    }
    reader.seek(SeekFrom::Start(end))?;
    Ok((bytes, false))
}

fn read_header(reader: &mut impl BufRead) -> io::Result<()> {
    let mut header = [0; 10];
    reader.read_exact(&mut header)?;
    if header[..3] != MAGIC || header[3] & 0xe0 != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid gzip header"));
    }
    let mut fields = reader.take(HEADER_BYTES);
    if header[3] & 4 != 0 {
        let mut size = [0; 2];
        fields.read_exact(&mut size)?;
        let size = u64::from(u16::from_le_bytes(size));
        if io::copy(&mut fields.by_ref().take(size), &mut io::sink())? != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    for flag in [8, 16] {
        if header[3] & flag != 0 {
            let mut field = Vec::new();
            fields.read_until(0, &mut field)?;
            if field.last() != Some(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "unterminated gzip header field"));
            }
        }
    }
    if header[3] & 2 != 0 {
        fields.read_exact(&mut [0; 2])?;
    }
    Ok(())
}
