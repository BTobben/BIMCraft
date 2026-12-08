//! Import paper, view placement records and legend graphics exported by Revit.
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::ids::Guid;
use bimcraft_core::model::{Element, MAX_PAPER, MIN_PAPER, Model, Note, Sheet, SheetPicture, paper};
use bimcraft_core::revit_source::{LegendSheet, Object, RevitSource};
use bimcraft_core::text::{MAX_NOTE, TextType};
use bimcraft_core::texture::{MAX_BYTES, MAX_IMAGES, Picture};
use serde_json::{Value, json};

use crate::revit_drawings::{name, point};
use crate::revit_reference::{id, unique_id};

const MARKER: &str = "sheet-reference-v1";

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let path = Path::new(path);
    let folder = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
    let reference = serde_json::from_slice(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
    present(session, &reference, folder.parent().ok_or("the reference has no directory")?)
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > MAX_BYTES {
        return Err(format!("{} exceeds the reference file size limit", path.display()));
    }
    Ok(bytes)
}

fn source_id(v: &Value) -> Result<u32, String> {
    id(&v["id"]).filter(|&id| unique_id(&v["uid"], id).is_some()).ok_or_else(|| "invalid Revit element identity".into())
}

fn list<'a>(v: &'a Value, key: &str) -> Result<&'a [Value], String> {
    v[key].as_array().map(Vec::as_slice).ok_or_else(|| format!("the Revit reference has no {key} array"))
}

pub(crate) fn outline(v: &Value) -> Option<[P2; 2]> {
    let b: [[f64; 2]; 2] = serde_json::from_value(v["outline"].clone()).ok()?;
    let [a, b] = b.map(|[x, y]| P2(x, y));
    (a.is_finite() && b.is_finite() && (b.0 > a.0) && (b.1 > a.1)).then_some([a, b])
}

fn dimensions(width: f64, height: f64) -> Result<(String, P2), String> {
    let size = P2(width.max(MIN_PAPER), height.max(MIN_PAPER));
    if !(size.is_finite() && size.0 <= MAX_PAPER && size.1 <= MAX_PAPER) {
        return Err(format!("unsupported Revit paper size {} x {} mm", size.0, size.1));
    }
    Ok((format!("{:.6}x{:.6}", size.0, size.1), size))
}

pub(crate) fn picture(model: &mut Model, reference: &Value, id: &str, folder: &Path) -> Result<Option<String>, String> {
    let Some(relative) = reference.as_str() else { return Ok(None) };
    let absolute = folder.join(relative).canonicalize().map_err(|e| format!("Revit reference image {relative}: {e}"))?;
    if !absolute.starts_with(folder) {
        return Err("a Revit image path leaves the reference directory".into());
    }
    let bytes = read(&absolute)?;
    if let Some((key, _)) = model.images.iter().find(|(_, picture)| picture.file() == bytes) {
        return Ok(Some(key.clone()));
    }
    let key = format!("revit-sheet-reference-{id}");
    if model.images.contains_key(&key) || model.images.len() >= MAX_IMAGES {
        return Err(format!("the project cannot add Revit image {id}"));
    }
    model.images.insert(key.clone(), Picture::from_file(&key, bytes)?);
    Ok(Some(key))
}

fn attach_picture(sh: &mut Sheet, key: String, lo: P2, size: P2) {
    sh.pictures.push(SheetPicture { picture: key, bounds: [lo, lo + size], front: false });
}

fn present(session: &mut Session, reference: &Value, folder: &Path) -> Result<Value, String> {
    let mut model = (*session.model).clone();
    let mut source = model.revit_source.as_deref().ok_or("open a project with Revit source data first")?.clone();
    if !source.document.sha256.as_ref().zip(reference["sourceSha256"].as_str()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)) {
        return Err("the Revit sheet reference belongs to a different source revision".into());
    }
    let mut report = [0; 6];
    let mut views = BTreeSet::new();
    for (is_sheet, view) in
        list(reference, "sheets")?.iter().map(|v| (true, v)).chain(list(reference, "legends")?.iter().map(|v| (false, v)))
    {
        let id = source_id(view)?;
        if !views.insert(id) {
            return Err(format!("duplicate Revit view {id}"));
        }
        let prior = source.legend_sheets.get(&id).cloned().filter(|v| model.sheet(v.sheet).is_some());
        if prior.as_ref().and_then(|v| v.layout.as_ref()).is_some_and(|v| v["importer"] == MARKER) {
            continue;
        }
        let view_name = name(&view["name"]).ok_or_else(|| format!("Revit view {id} has no name"))?;
        let number = if is_sheet {
            name(&view["number"]).ok_or_else(|| format!("Revit sheet {id} has no number"))?
        } else {
            format!("RVT-DETAIL-{id}")
        };
        let placeholder = view["placeholder"].as_bool().unwrap_or(false);
        let [lo, hi] = outline(view).unwrap_or([P2(0.0, 0.0), P2(297.0, 210.0)]);
        let keep = prior.as_ref().filter(|_| !is_sheet);
        let (origin, top) = if let Some(old) = keep {
            let old_origin = P2(old.origin_mm[0], old.origin_mm[1]);
            let old_size = model.sheet(old.sheet).and_then(|sh| paper(&sh.size)).ok_or("invalid native legend paper size")?;
            let top = old_origin + old_size;
            (P2(lo.0.min(old_origin.0), lo.1.min(old_origin.1)), P2(hi.0.max(top.0), hi.1.max(top.1)))
        } else {
            (lo, hi)
        };
        let (size, _) = dimensions(top.0 - origin.0, top.1 - origin.1)?;
        let mut sheet = Sheet {
            number: number.clone(),
            name: view_name.clone(),
            size,
            title_block: bimcraft_core::titleblock::NONE.into(),
            ..Sheet::default()
        };
        if let Some(id) = model.sheet_numbered(&number)
            && prior.as_ref().is_none_or(|v| model.guid(id) != v.sheet)
        {
            return Err(format!("a BIMCraft sheet already uses number {number}"));
        }
        if let Some(old) = &prior {
            let prior_sheet = model.sheet(old.sheet).ok_or("missing native sheet")?;
            let shift = P2(old.origin_mm[0], old.origin_mm[1]) - origin;
            sheet.fields = prior_sheet.fields.clone();
            sheet.pictures = prior_sheet
                .pictures
                .iter()
                .cloned()
                .map(|mut p| {
                    p.bounds = p.bounds.map(|q| q + shift);
                    p
                })
                .collect();
        }
        let image = if is_sheet && view["paperGraphics"].is_object() {
            &Value::Null
        } else if is_sheet {
            &view["image"]
        } else {
            &view["symbolImage"]
        };
        if let Some(key) = picture(&mut model, image, &id.to_string(), folder)? {
            attach_picture(&mut sheet, key, lo - origin, hi - lo);
            report[if is_sheet { 1 } else { 5 }] += 1;
        }
        let guid = if let Some(old) = &prior {
            let shift = P2(old.origin_mm[0], old.origin_mm[1]) - origin;
            if shift != P2(0.0, 0.0) {
                for item in model.on_sheet(old.sheet) {
                    if let Some(Element::DetailLine(line)) = model.elements.get_mut(item) {
                        line.curve = line.curve.map(|p| p + shift);
                    }
                }
            }
            let Some(Element::Sheet(existing)) = model.elements.get_mut(old.sheet) else { return Err("missing native sheet".into()) };
            *existing = sheet;
            old.sheet
        } else {
            let inserted = model.insert(Element::Sheet(sheet));
            model.guid(inserted)
        };
        if is_sheet {
            report[0] += 1;
            report[2] += list(view, "viewports")?.len();
        } else {
            report[3] += annotate(&mut model, &mut source, view, guid, origin)?;
        }
        let mut metadata = view.clone();
        if let Some(fields) = metadata.as_object_mut() {
            fields.remove("paperGraphics");
        }
        source.legend_sheets.insert(
            id,
            LegendSheet {
                sheet: guid,
                origin_mm: [origin.0, origin.1],
                layout: Some(json!({"importer":MARKER,"placeholder":placeholder,"reference":metadata})),
            },
        );
    }
    let mut native_titles = 0;
    let native_pages = list(reference, "sheets")?.iter().filter(|sheet| sheet["paperGraphics"].is_object());
    let native_legends = list(reference, "legends")?.iter().filter(|legend| {
        legend["symbolImage"].is_null()
            && legend["symbols"].as_array().is_some_and(|s| !s.is_empty() && s.iter().all(|symbol| symbol["graphics"].is_object()))
    });
    crate::revit_paper::retire_previews(
        &mut model,
        native_pages
            .chain(native_legends)
            .filter_map(|view| id(&view["id"]).and_then(|id| source.legend_sheets.get(&id)).map(|page| page.sheet)),
    );
    for (is_sheet, view) in
        list(reference, "sheets")?.iter().map(|v| (true, v)).chain(list(reference, "legends")?.iter().map(|v| (false, v)))
    {
        let eid = source_id(view)?;
        if let Some(page) = source.legend_sheets.get(&eid) {
            let (category_id, category) = if is_sheet { (-2_000_310, "Sheets") } else { (-2_000_279, "Views") };
            source.elements.entry(page.sheet).or_insert(source_object(view, eid, category_id, category)?);
        }
    }
    for sheet in list(reference, "sheets")? {
        let sheet_id = source_id(sheet)?;
        let Some(page) = source.legend_sheets.get_mut(&sheet_id) else { continue };
        let Some(layout) = &mut page.layout else { continue };
        if layout["paperApplied"] == true {
            continue;
        }
        if crate::revit_paper::title(&mut model, page.sheet, sheet, P2(page.origin_mm[0], page.origin_mm[1]), folder)? {
            layout["paperApplied"] = json!(true);
            let mut metadata = sheet.clone();
            if let Some(fields) = metadata.as_object_mut() {
                fields.remove("paperGraphics");
            }
            layout["reference"] = metadata;
            native_titles += 1;
        }
    }
    let mut groups = Vec::new();
    for legend in list(reference, "legends")? {
        let legend_id = source_id(legend)?;
        let Some(page) = source.legend_sheets.get(&legend_id) else { continue };
        let (sheet, origin) = (page.sheet, P2(page.origin_mm[0], page.origin_mm[1]));
        let mut added = false;
        for symbol in list(legend, "symbols")? {
            let eid = source_id(symbol)?;
            if source.elements.iter().any(|(guid, object)| object.element_id == eid && model.elements.get(*guid).is_some()) {
                continue;
            }
            if let Some(group) = crate::revit_paper::detail_item(&mut model, symbol, sheet, origin)? {
                source.elements.insert(model.guid(group), source_object(symbol, eid, -2_000_154, "Generic Annotations")?);
                groups.push(group);
                added = true;
            }
        }
        if added && legend["symbols"].as_array().is_some_and(|symbols| symbols.iter().any(|s| s["graphics"].is_object())) {
            let [lo, hi] = outline(legend).unwrap_or([origin, origin]);
            let key = picture(&mut model, &legend["symbolImage"], &format!("{legend_id}-symbols"), folder)?;
            let Some(Element::Sheet(sh)) = model.elements.get_mut(sheet) else { continue };
            sh.pictures.retain(|p| !crate::revit_paper::imported_picture(&p.picture));
            if let Some(key) = key {
                attach_picture(sh, key, lo - origin, hi - lo);
            }
        }
    }
    report[4] = groups.len();
    crate::revit_paper::regenerate(&mut model, &groups)?;
    let mut native_viewports = 0;
    let mut reference_viewports = 0;
    for sheet in list(reference, "sheets")? {
        let (native, retained) = crate::revit_model_views::place(&mut model, &mut source, sheet)?;
        native_viewports += native;
        reference_viewports += retained;
    }
    model.revit_source = Some(source.into());
    model.sync_library();
    model.check()?;
    session.model = model.into();
    Ok(json!({"sheets_imported":report[0],"sheet_images_imported":report[1],"registered_viewports":report[2],
        "editable_legend_notes":report[3],"legend_symbols_with_editable_strokes":report[4],"legend_symbol_layers":report[5],
        "native_viewports":native_viewports,"reference_viewports":reference_viewports,"native_title_blocks":native_titles,
        "revit_export_errors":reference["errors"]}))
}

fn xy(v: &Value) -> Option<P2> {
    let [x, y, _] = point(v)?;
    Some(P2(x, y))
}

fn annotate(model: &mut Model, source: &mut RevitSource, view: &Value, sheet: Guid, origin: P2) -> Result<usize, String> {
    if view["scale"].as_u64() != Some(1) {
        return Ok(0);
    }
    let mut notes = 0;
    for v in list(view, "notes")? {
        let eid = source_id(v)?;
        let content = v["text"].as_str().ok_or("Revit note has no text")?;
        if content.trim().is_empty() {
            continue;
        }
        if content.chars().count() > MAX_NOTE {
            return Err(format!("Revit note {eid} exceeds the BIMCraft text limit"));
        }
        let size = v["size"].as_f64().ok_or("invalid Revit text size")?;
        let mut note_type = TextType { size, ..TextType::default() };
        if let Some(font) = name(&v["font"]) {
            note_type.font = font;
        }
        let type_name = format!("Revit {:.6} mm {}", size, note_type.font);
        note_type.check(&type_name)?;
        model.text_types.entry(type_name.clone()).or_insert(note_type);
        let mut at = xy(&v["at"]).ok_or("invalid Revit text position")? - origin;
        let width = v["width"].as_f64().unwrap_or(0.0);
        match v["horizontal"].as_str() {
            Some("Center" | "2") => at.0 -= width * 0.5,
            Some("Right" | "1") => at.0 -= width,
            _ => {}
        }
        let id = model.insert(Element::Text(Note {
            view: sheet,
            ceiling: false,
            at,
            text: content.trim_end_matches(['\r', '\n']).replace("\r\n", "\n").replace('\r', "\n"),
            type_name,
            size: None,
            angle: v["angle"].as_f64().unwrap_or(0.0),
            leader: None,
            leader_kind: Default::default(),
            override_format: false,
            runs: Vec::new(),
        }));
        source.elements.insert(model.guid(id), source_object(v, eid, -2_000_300, "Text Notes")?);
        notes += 1;
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn keeps_source_sheet_numbers_viewports_and_editable_notes_without_duplicates() {
        let mut session = Session::new();
        let mut source = RevitSource::default();
        let sha = "cd".repeat(32);
        source.document.sha256 = Some(sha.clone());
        session.model_mut().revit_source = Some(source.into());
        let uid = "ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73";
        let reference = json!({
            "sourceSha256":sha,
            "sheets":[{"id":10,"uid":format!("{uid}-0000000a"),"number":"S-1","name":"Source sheet",
                "outline":[[0,0],[297,210]],"viewports":[{"id":13,"scale":1,"rotation":0,
                    "view":{"id":11,"name":"Fixture legend"},"bounds":[[25,30,0],[125,130,0]]}],
                "paperGraphics":{"lines":[{"points":[[2,2],[80,2]],"width":0.18}],
                    "texts":[{"at":[210,12],"text":"S-1","size":2.5},{"at":[210,8],"text":"Installation","size":2.5}]},
                "labelValues":{"Discipline":"Installation"}},
                {"id":15,"uid":format!("{uid}-0000000f"),"number":"S-2","name":"Second sheet","outline":[[0,0],[297,210]],
                    "viewports":[{"id":16,"scale":1,"rotation":0,"view":{"id":11,"name":"Fixture legend"},
                        "bounds":[[10,20,0],[110,120,0]]}]}],
            "legends":[{"id":11,"uid":format!("{uid}-0000000b"),"name":"Fixture legend","scale":1,"outline":[[0,0],[100,100]],
                "symbols":[{"id":14,"uid":format!("{uid}-0000000e"),"name":"Symbol","paths":[[[10,10,0],[12,13,0],[15,10,0]]],
                    "graphics":{"fills":[{"rings":[[[11,11],[11.4,11],[11,11.4]]],"color":[0,0,0]}]}}],
                "notes":[{"id":12,"uid":format!("{uid}-0000000c"),"text":"Fixture note\r","size":2.5,
                "at":[30,70,0],"width":10,"horizontal":"1"}]}]
        });
        let report = present(&mut session, &reference, Path::new(".")).unwrap();
        assert_eq!(report["registered_viewports"], 2);
        assert_eq!(report["native_viewports"], 2);
        assert_eq!(report["native_title_blocks"], 1);
        assert_eq!(report["legend_symbols_with_editable_strokes"], 1);
        assert_eq!(present(&mut session, &reference, Path::new(".")).unwrap()["editable_legend_notes"], 0);
        let reload = Model::from_json(&serde_json::to_string(&*session.model).unwrap()).unwrap();
        let sheet = reload.sheet_numbered("S-1").unwrap();
        let source = reload.revit_source.as_ref().unwrap();
        assert_eq!(source.legend_sheets[&10].sheet, reload.guid(sheet));
        assert_eq!(source.legend_sheets[&10].layout.as_ref().unwrap()["reference"]["viewports"][0]["view"]["id"], 11);
        let note_id = reload.on_sheet(source.legend_sheets[&11].sheet)[0];
        let Some(Element::Text(note)) = reload.elements.get(note_id) else { panic!("missing editable text") };
        assert_eq!((&*note.text, note.at), ("Fixture note", P2(20.0, 70.0)));
        assert_eq!(reload.revit_source_of(note_id).unwrap().element_id, 12);
        assert!(reload.is_revit_legend(source.legend_sheets[&11].sheet));
        assert_eq!(reload.rare("viewport").len(), 2);
        assert_eq!(reload.rare("detailgroup").len(), 1);
        assert_eq!(reload.rare("region").len(), 1);
        let sh = reload.sheet(sheet).unwrap();
        let (_, block) = reload.title_block_of(sh).unwrap();
        assert_eq!(block.texts[0].text, "{SHEET_NUMBER}");
        assert_eq!(sh.fields["REVIT_1"], "Installation");
        assert!(bimcraft_core::sheet::draw(&reload, sheet).is_some());
    }
}

pub(crate) fn source_object(v: &Value, eid: u32, category_id: i64, category: &str) -> Result<Object, String> {
    Ok(Object {
        element_id: eid,
        unique_id: Some(unique_id(&v["uid"], eid).ok_or("invalid source UID")?.into()),
        category_id,
        category: Some(category.into()),
        family_id: None,
        family: None,
        type_id: id(&v["type"]["id"]),
        type_name: name(&v["type"]["name"]),
        level_id: None,
        host_id: None,
        group_id: None,
        instance_parameters: Vec::new(),
        notes: Vec::new(),
    })
}
