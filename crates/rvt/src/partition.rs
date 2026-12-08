//! Stream a partition a gzip member at a time, keeping the stored page layout described by `gzip`.
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use flate2::{Crc, bufread::DeflateDecoder};

use crate::error::{Error, Result};
use crate::gzip::{MAGIC, PAGE_PAYLOAD, PAGE_STORED};

// CFB starts each read by walking the sector chain. Fetch many pages per read.
const STORED_BUFFER: usize = 8 << 20;
const MEMBER_OUTPUT: usize = 16 << 20;
const HEADER_BYTES: u64 = 256 << 10;
pub const MAX_PARTITION_OUTPUT: u64 = 16 << 30;

const WINDOW_BYTES: usize = 8 << 20;

/// A temporary partition kept on disk for passes that need to revisit bytes in it.
pub(crate) struct Spool {
    pub file: File,
    pub len: usize,
}

impl Spool {
    pub(crate) fn new(revit: &mut crate::Revit, name: &str) -> Result<Self> {
        let context = |error| Error::Io(format!("temporary partition {name}: {error}"));
        let mut file = tempfile::tempfile().map_err(context)?;
        let limit = usize::try_from(MAX_PARTITION_OUTPUT).unwrap_or(usize::MAX);
        let mut writer = BufWriter::with_capacity(1 << 20, &mut file);
        let len = revit.copy_partition(name, &mut writer, limit)?.bytes;
        writer.flush().map_err(context)?;
        drop(writer);
        Ok(Self { file, len })
    }

    /// Reads each window with context on both sides. A search owns anchors in `core` only.
    pub(crate) fn windows(&mut self, context: usize, mut visit: impl FnMut(usize, Range<usize>, &[u8])) -> io::Result<()> {
        let mut bytes = vec![0; WINDOW_BYTES + 2 * context];
        for start in (0..self.len).step_by(WINDOW_BYTES) {
            let end = (start + WINDOW_BYTES).min(self.len);
            let from = start.saturating_sub(context);
            let to = end.saturating_add(context).min(self.len);
            self.file.seek(SeekFrom::Start(from as u64))?;
            self.file.read_exact(&mut bytes[..to - from])?;
            visit(from, start - from..end - from, &bytes[..to - from]);
        }
        Ok(())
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
    let mut member = Vec::new();
    let io = |error| Error::Io(format!("stream {name}: {error}"));
    while let Some(at) = find_magic(&mut reader).map_err(io)? {
        member.clear();
        let remaining = limit.saturating_sub(stats.bytes);
        let room = remaining.min(MEMBER_OUTPUT);
        match inflate_member(&mut reader, &mut member, room) {
            Ok(_) if member.len() > room && remaining > MEMBER_OUTPUT => {
                return Err(Error::Format(format!("stream {name}: gzip member at byte {at} exceeds {MEMBER_OUTPUT} inflated bytes")));
            }
            Ok(_) if member.len() > room => {
                return Err(Error::TooMuch { stream: name.into(), limit });
            }
            Ok(trailer) => {
                output.write_all(&member).map_err(io)?;
                stats.bytes += member.len();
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

fn inflate_member(reader: &mut (impl BufRead + Seek), bytes: &mut Vec<u8>, limit: usize) -> io::Result<bool> {
    read_header(reader)?;
    DeflateDecoder::new(&mut *reader).take(limit as u64 + 1).read_to_end(bytes)?;
    if bytes.len() > limit {
        return Ok(false);
    }
    let end = reader.stream_position()?;
    let mut trailer = [0; 8];
    match reader.read_exact(&mut trailer) {
        Ok(()) => {
            let mut crc = Crc::new();
            crc.update(bytes);
            if trailer[..4] == crc.sum().to_le_bytes() && trailer[4..] == (bytes.len() as u32).to_le_bytes() {
                return Ok(true);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(error) => return Err(error),
    }
    reader.seek(SeekFrom::Start(end))?;
    Ok(false)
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
