//! Place user-provided Revit API raster exports on the verified legend sheet.
use std::collections::BTreeSet;
use std::io::Read;

use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::model::{Element, MAX_COORD, MAX_PAPER, MIN_PAPER, SheetPicture};
use bimcraft_core::texture::{MAX_IMAGES, Picture};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::revit_drawings::{MARGIN_MM, Plane, plane};

const MAX_LAYOUT_BYTES: u64 = 32 << 20;
const TOLERANCE_MM: f64 = 0.01;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Layout {
    document: Document,
    legend: Legend,
    sheets_scanned: usize,
    placements: Vec<Value>,
    images: Vec<Image>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    source_sha256: String,
    source_release: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Legend {
    id: u32,
    scale: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    id: u32,
    name: String,
    owner_view_id: u32,
    width_mm: f64,
    height_mm: f64,
    corners_mm: [[f64; 3]; 4],
    layer: String,
    png_base64: String,
}

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_LAYOUT_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > MAX_LAYOUT_BYTES {
        return Err(format!("{path}: the legend layout exceeds {MAX_LAYOUT_BYTES} bytes"));
    }
    attach_value(session, serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?)
}

fn attach_value(session: &mut Session, mut reference: Value) -> Result<Value, String> {
    let layout: Layout = serde_json::from_value(reference.clone()).map_err(|e| format!("Revit legend layout: {e}"))?;
    let source = session.model.revit_source.as_deref().ok_or("open a project with Revit source data first")?;
    let document = &layout.document;
    if !source.document.sha256.as_ref().is_some_and(|sha| sha.eq_ignore_ascii_case(&document.source_sha256))
        || document.source_release != source.document.release
    {
        return Err("the Revit legend layout has a different source revision".into());
    }
    let view = layout.legend.id;
    let legend = source.legend_sheets.get(&view).ok_or("present this Revit legend with --revit-drawings first")?;
    let sheets = layout.placements.len();
    if sheets > layout.sheets_scanned {
        return Err("the Revit legend layout reports more placements than sheets visited".into());
    }
    if layout.legend.scale != 1 || layout.images.len() > MAX_IMAGES {
        return Err("the legend layout needs a 1:1 view and a supported number of pictures".into());
    }
    let mut model = (*session.model).clone();
    let id = model.elements.id(legend.sheet).ok_or("the legend sheet is missing")?;
    let mut sheet = model.sheet(id).ok_or("the legend sheet is missing")?.clone();
    let reply =
        |added| json!({"legend_images_added": added, "source_sheets_scanned": layout.sheets_scanned, "source_viewport_placements": sheets});
    if legend.layout.is_some() {
        return Ok(reply(0));
    }
    let api = source.api_reference.as_ref().ok_or("the legend's verified Revit API reference is missing")?;
    let plane = source
        .curves
        .iter()
        .find_map(|(&id, record)| (record.view_id == Some(view)).then(|| plane(&api.elements.get(&id)?["curve"]["plane"])).flatten())
        .ok_or("the legend's measured sketch plane is missing")?;
    let [x, y] = legend.origin_mm;
    let old_origin = P2(x, y);
    let old_size = bimcraft_core::model::paper(&sheet.size).ok_or("the legend has an invalid paper size")?;
    let (mut lo, mut hi) = (old_origin, old_origin + old_size);
    let mut seen = BTreeSet::new();
    let mut pictures = Vec::new();
    for image in &layout.images {
        if image.owner_view_id != view || image.id == 0 || !seen.insert(image.id) {
            return Err(format!("invalid or duplicate Revit image {}", image.id));
        }
        let bounds = image.bounds(plane)?;
        lo = P2(lo.0.min(bounds[0].0 - MARGIN_MM), lo.1.min(bounds[0].1 - MARGIN_MM));
        hi = P2(hi.0.max(bounds[1].0 + MARGIN_MM), hi.1.max(bounds[1].1 + MARGIN_MM));
        let picture: Picture = serde_json::from_value(json!({"name": image.name, "png": image.png_base64}))
            .map_err(|e| format!("Revit image {}: {e}", image.id))?;
        let key = format!("revit-{view}-image-{}", image.id);
        if model.images.contains_key(&key) || model.images.len() == MAX_IMAGES {
            return Err(format!("cannot add Revit image {} to the project's pictures", image.id));
        }
        model.images.insert(key.clone(), picture);
        let front = match image.layer.as_str() {
            "0" | "Foreground" => true,
            "1" | "Background" => false,
            _ => return Err(format!("Revit image {} has an unknown drawing layer", image.id)),
        };
        pictures.push(SheetPicture { picture: key, bounds, front });
    }
    let P2(width, height) = hi - lo;
    if !(MIN_PAPER..=MAX_PAPER).contains(&width.ceil()) || !(MIN_PAPER..=MAX_PAPER).contains(&height.ceil()) {
        return Err("the legend with all raster images does not fit on supported BIMCraft paper".into());
    }
    if lo != old_origin {
        for item in model.on_sheet(id) {
            let Some(Element::DetailLine(line)) = model.elements.get_mut(item) else {
                return Err("expanding the legend origin requires a sheet with only detail lines".into());
            };
            line.curve = line.curve.map(|p| p + old_origin - lo);
        }
        for picture in &mut sheet.pictures {
            picture.bounds = picture.bounds.map(|p| p + old_origin - lo);
        }
    }
    let added = pictures.len();
    sheet.size = format!("{}x{}", width.ceil(), height.ceil());
    for mut picture in pictures {
        picture.bounds = picture.bounds.map(|p| p - lo);
        sheet.pictures.push(picture);
    }
    let Some(Element::Sheet(native)) = model.elements.get_mut(id) else { return Err("the legend sheet is missing".into()) };
    *native = sheet;
    if let Some(images) = reference["images"].as_array_mut() {
        for image in images.iter_mut().filter_map(Value::as_object_mut) {
            image.remove("pngBase64");
        }
    }
    let mut updated = source.clone();
    let native = updated.legend_sheets.get_mut(&view).ok_or("the legend source mapping is missing")?;
    native.origin_mm = [lo.0, lo.1];
    native.layout = Some(reference);
    model.revit_source = Some(updated.into());
    model.sync_library();
    model.check()?;
    session.model = model.into();
    Ok(reply(added))
}

impl Image {
    fn bounds(&self, plane: Plane) -> Result<[P2; 2], String> {
        let invalid = || format!("Revit image {} does not have a supported rectangle in the legend plane", self.id);
        let [a, b, c, d] =
            self.corners_mm.map(|p| p.iter().all(|n| n.is_finite() && n.abs() <= MAX_COORD).then(|| plane.project(p)).flatten());
        let (Some(a), Some(b), Some(c), Some(d)) = (a, b, c, d) else { return Err(invalid()) };
        let measured = c - a;
        if measured.0 <= 0.0
            || measured.1 <= 0.0
            || b.dist(P2(c.0, a.1)) > TOLERANCE_MM
            || d.dist(P2(a.0, c.1)) > TOLERANCE_MM
            || measured.dist(P2(self.width_mm, self.height_mm)) > TOLERANCE_MM
        {
            return Err(invalid());
        }
        Ok([a, c])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use bimcraft_core::model::Model;
    use bimcraft_core::render::Prim;
    use bimcraft_core::revit_source::{ApiReference, CurveKind, CurveRecord, LegendSheet, RevitSource};

    const BLUE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAAXNSR0IArs4c6QAAAARnQU1BAACxjwv8YQUAAAAJcEhZcwAADsMAAA7DAcdvqGQAAAANSURBVBhXY2Bg+P8fAAMCAf/Jsq3uAAAAAElFTkSuQmCC";

    #[test]
    fn places_raster_and_keeps_source_line_position_after_reopen() {
        let mut session = Session::new();
        let sheet = session.execute("sheet", &json!({"number":"LEG","name":"Legend","size":"100x100","title_block":"none"})).unwrap();
        let guid = session.model.guid(sheet["id"].as_u64().unwrap());
        let line = session.execute("detail_line", &json!({"view":"LEG","points":[[12,20],[50,20]]})).unwrap()["id"].as_u64().unwrap();
        let mut source = RevitSource::default();
        let sha = "ab".repeat(32);
        source.document.release = 2013;
        source.document.sha256 = Some(sha.clone());
        source.legend_sheets.insert(10, LegendSheet { sheet: guid, origin_mm: [100.0, 100.0], layout: None });
        source.curves.insert(
            20,
            CurveRecord {
                kind: CurveKind::Detail,
                view_id: Some(10),
                view_class: None,
                plane_id: None,
                owner_id: None,
                style_id: None,
                geometry: None,
            },
        );
        source.api_reference = Some(ApiReference {
            document: Value::Null,
            elements: [(20, json!({"curve":{"plane":{"originMm":[0,0,0],"xAxis":[1,0,0],"yAxis":[0,1,0],"normal":[0,0,1]}}}))]
                .into_iter()
                .collect(),
            types: Default::default(),
        });
        session.model_mut().revit_source = Some(source.into());
        let reference = json!({
            "document":{"sourceSha256":sha,"sourceRelease":2013},"legend":{"id":10,"scale":1},
            "sheetsScanned":5,"placements":[],"images":[{
                "id":25,"name":"Fixture","ownerViewId":10,"widthMm":20,"heightMm":38,
                "cornersMm":[[112,92,0],[132,92,0],[132,130,0],[112,130,0]],
                "layer":"1","pngBase64":BLUE_PNG
            }]
        });
        let mut broken = reference.clone();
        broken["document"]["sourceSha256"] = json!("00".repeat(32));
        assert!(attach_value(&mut session, broken).is_err());
        assert_eq!(attach_value(&mut session, reference.clone()).unwrap()["legend_images_added"], 1);
        assert_eq!(attach_value(&mut session, reference).unwrap()["legend_images_added"], 0);
        let model = Model::from_json(&serde_json::to_string(&*session.model).unwrap()).unwrap();
        let legend = &model.revit_source.as_ref().unwrap().legend_sheets[&10];
        assert_eq!(legend.origin_mm, [100.0, 82.0]);
        assert_eq!(legend.layout.as_ref().unwrap()["sheetsScanned"], 5);
        assert!(legend.layout.as_ref().unwrap()["images"][0].get("pngBase64").is_none());
        let Some(Element::DetailLine(vector)) = model.elements.get(line) else { panic!("no native line") };
        assert_eq!(vector.curve.start(), P2(12.0, 38.0));
        let drawing = bimcraft_core::sheet::draw(&model, guid).unwrap();
        assert!(matches!(drawing.prims.first(), Some(Prim::Image { at, width: 100, height: 190, rgba, .. })
            if *at == (60.0, 350.0) && rgba.starts_with(&[0, 0, 255, 255])));
        assert_eq!(drawing.pick(drawing.view.px(P2(20.0, 38.0)), 1.0), Some(line));
    }
}
