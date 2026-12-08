//! Assemble one source revision with the exports selected for it.
use std::io::Read;
use std::path::Path;

use bimcraft_core::engine::Session;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{revit, revit_details, revit_drawings, revit_layout, revit_links, revit_reference, revit_semantics, revit_sheets};

const MAX_MANIFEST_BYTES: u64 = 1 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct References {
    reference: Option<String>,
    details: Option<String>,
    sheets: Option<String>,
    project_semantics: Option<String>,
    links: Option<String>,
    #[serde(default)]
    legend_layouts: Vec<String>,
}

type Attach = fn(&mut Session, &str) -> Result<Value, String>;

pub fn run(session: &mut Session, input: &str, manifest: &str, output: &str) -> Result<Value, String> {
    let extension = |path: &str, expected: &str| {
        Path::new(path).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
    };
    if !extension(input, "rvt") || !extension(output, "bimc") {
        return Err("import-revit needs an .rvt source and a .bimc output".into());
    }
    let manifest = Path::new(manifest);
    let exports = read_manifest(manifest)?;
    let directory = manifest.parent().unwrap_or_else(|| Path::new(""));
    let imported = revit::open(session, input)?;
    let mut reports = Map::new();
    let mut attach = |key: &str, file: Option<&str>, importer: Attach| -> Result<(), String> {
        if let Some(file) = file {
            reports.insert(key.into(), attach_file(session, directory, file, importer)?);
        }
        Ok(())
    };
    attach("reference", exports.reference.as_deref(), revit_reference::attach)?;
    attach("details", exports.details.as_deref(), revit_details::attach)?;
    if exports.reference.is_some() {
        reports.insert("drawings".into(), revit_drawings::present(session)?);
    }
    if !exports.legend_layouts.is_empty() {
        let layouts = exports
            .legend_layouts
            .iter()
            .map(|file| attach_file(session, directory, file, revit_layout::attach))
            .collect::<Result<Vec<_>, _>>()?;
        reports.insert("legend_layouts".into(), json!(layouts));
    }
    // As with a saved project, relative companion paths are resolved beside the host's .bimc file.
    session.path = Some(output.into());
    for (key, file, importer) in [
        ("sheets", exports.sheets.as_deref(), revit_sheets::attach as Attach),
        ("project_semantics", exports.project_semantics.as_deref(), revit_semantics::attach),
        ("links", exports.links.as_deref(), attach_links),
    ] {
        if let Some(file) = file {
            reports.insert(key.into(), attach_file(session, directory, file, importer)?);
        }
    }
    let destination = Path::new(output);
    if let (Ok(existing), Some(folder)) = (destination.canonicalize(), destination.parent())
        && session.model.loaded.keys().any(|link| folder.join(link).canonicalize().is_ok_and(|path| path == existing))
    {
        return Err(format!("{output}: the output is also a linked project"));
    }
    let saved = session.execute("save", &json!({"path":output}))?;
    Ok(json!({"import":imported,"references":reports,"saved":saved}))
}

fn read_manifest(path: &Path) -> Result<References, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|why| format!("{}: {why}", path.display()))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!("{}: the Revit import manifest exceeds {MAX_MANIFEST_BYTES} bytes", path.display()));
    }
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).map_err(|why| format!("{}: {why}", path.display()))
}

fn attach_file(session: &mut Session, directory: &Path, file: &str, importer: Attach) -> Result<Value, String> {
    let path = directory.join(file);
    let path = path.to_str().ok_or_else(|| format!("{}: the export path is not valid UTF-8", path.display()))?;
    importer(session, path).map_err(|why| format!("{path}: {why}"))
}

fn attach_links(session: &mut Session, path: &str) -> Result<Value, String> {
    let report = revit_links::attach(session, path)?;
    let failures = &report["skipped_revit_links"];
    if failures.as_array().is_some_and(|failures| !failures.is_empty()) {
        return Err(format!("could not import the bound Revit links: {failures}"));
    }
    Ok(report)
}
