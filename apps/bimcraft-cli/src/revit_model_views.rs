//! Place native model views from the Revit sheet reference wherever its projection is supported.
use std::collections::{BTreeMap, BTreeSet};

use bimcraft_core::geom::P2;
use bimcraft_core::graphics::Graphics;
use bimcraft_core::ids::Guid;
use bimcraft_core::model::{Element, Model, PlanView, Section, Sheet, ViewRange, Viewport};
use bimcraft_core::revit_source::{Object, RevitSource};
use bimcraft_core::texture::{MAX_IMAGES, Picture};
use serde_json::Value;

use crate::revit_drawings::name;
use crate::revit_reference::{id, unique_id};
use crate::revit_sheets::outline;

pub fn place(model: &mut Model, source: &mut RevitSource, sheet: &Value) -> Result<(usize, usize), String> {
    let Some(page) = id(&sheet["id"]).and_then(|id| source.legend_sheets.get(&id)) else { return Ok((0, 0)) };
    let page_guid = page.sheet;
    let origin = P2(page.origin_mm[0], page.origin_mm[1]);
    let Some(viewports) = sheet["viewports"].as_array() else { return Ok((0, 0)) };
    let existing: BTreeMap<u32, Guid> = source.elements.iter().map(|(guid, object)| (object.element_id, *guid)).collect();
    let mut placed: BTreeSet<Guid> = model
        .elements
        .values()
        .filter_map(|e| match e {
            Element::Viewport(v) => Some(v.view),
            _ => None,
        })
        .collect();
    let mut rectangles = Vec::new();
    let mut count = 0;
    let mut retained = 0;
    for viewport in viewports {
        let Some(viewport_id) = id(&viewport["id"]) else { continue };
        let bounds = || -> Option<[P2; 2]> {
            let [lo, hi]: [[f64; 3]; 2] = serde_json::from_value(viewport["bounds"].clone()).ok()?;
            let bounds = [P2(lo[0], lo[1]), P2(hi[0], hi[1])];
            (bounds[0].is_finite() && bounds[1].is_finite() && lo[0] < hi[0] && lo[1] < hi[1]).then_some(bounds)
        };
        let Some(rect) = bounds() else { continue };
        if existing
            .get(&viewport_id)
            .is_some_and(|guid| matches!(model.elements.get(*guid), Some(Element::Viewport(v)) if v.sheet == page_guid))
        {
            rectangles.push(rect);
            continue;
        }
        let [lo, hi] = rect;
        let mut placement = (lo + hi) * 0.5 - origin;
        let Some(scale) = viewport["scale"].as_f64().filter(|s| (1.0..=100_000.0).contains(s)) else { continue };
        let view = &viewport["view"];
        let Some(view_id) = id(&view["id"]) else { continue };
        let Some(label) = name(&view["name"]) else { continue };
        if viewport["rotation"].as_i64() != Some(0) {
            retained += 1;
            continue;
        }
        let legend = source
            .legend_sheets
            .get(&view_id)
            .filter(|v| v.layout.as_ref().is_some_and(|layout| layout["reference"]["scale"].as_u64() == Some(1)));
        let view_guid = if let Some(legend) = legend.filter(|_| scale == 1.0) {
            let Some(size) = model.sheet(legend.sheet).and_then(Sheet::paper) else { continue };
            if let Some([a, b]) = legend.layout.as_ref().and_then(|layout| outline(&layout["reference"])) {
                placement = placement + size * 0.5 + P2(legend.origin_mm[0], legend.origin_mm[1]) - (a + b) * 0.5;
            }
            legend.sheet
        } else if let Some(&known) = existing.get(&view_id) {
            if !matches!(model.elements.get(known), Some(Element::PlanView(_) | Element::Section(_))) || placed.contains(&known) {
                retained += 1;
                continue;
            }
            known
        } else {
            let Some(view) = native(model, &existing, label, scale, &viewport["modelView"]) else {
                retained += 1;
                continue;
            };
            let guid = insert(model, view);
            source.elements.insert(guid, identity(&viewport["view"], view_id, -2000279, "Views"));
            guid
        };
        if legend.is_none() && !placed.insert(view_guid) {
            retained += 1;
            continue;
        }
        let guid = insert(
            model,
            Element::Viewport(Viewport {
                sheet: page_guid,
                view: view_guid,
                at: placement,
                scale,
                angle: 0.0,
                follow_scale: false,
                detail_number: None,
            }),
        );
        source.elements.insert(guid, identity(viewport, viewport_id, -2000510, "Viewports"));
        rectangles.push(rect);
        count += 1;
    }
    if count > 0
        && !sheet["paperGraphics"].is_object()
        && let Some(bounds) = outline(sheet)
    {
        clear_preview(model, page_guid, id(&sheet["id"]).unwrap(), bounds, &rectangles)?;
    }
    Ok((count, retained))
}

fn insert(model: &mut Model, element: Element) -> Guid {
    let key = model.insert(element);
    model.guid(key)
}

fn identity(value: &Value, element_id: u32, category_id: i64, category: &str) -> Object {
    Object {
        element_id,
        category_id,
        category: Some(category.into()),
        unique_id: unique_id(&value["uid"], element_id).map(str::to_owned),
        family_id: None,
        family: None,
        type_id: None,
        type_name: None,
        level_id: None,
        host_id: None,
        group_id: None,
        instance_parameters: Vec::new(),
        notes: Vec::new(),
    }
}

fn native(model: &Model, existing: &BTreeMap<u32, Guid>, name: String, scale: f64, view: &Value) -> Option<Element> {
    if model.view_named(&name).is_some() {
        return None;
    }
    let graphics = Graphics { scale: Some(scale), ..Graphics::default() };
    match view["kind"].as_str()? {
        "FloorPlan" => {
            let level = *existing.get(&id(&view["level"])?)?;
            let elevation = model.level(level)?.elevation;
            let [rx, ry]: [f64; 2] = serde_json::from_value(view["right"].clone()).ok()?;
            let [ux, uy]: [f64; 2] = serde_json::from_value(view["up"].clone()).ok()?;
            if (rx - 1.0).abs() > 1e-6 || ry.abs() > 1e-6 || ux.abs() > 1e-6 || (uy - 1.0).abs() > 1e-6 {
                return None;
            }
            let [[x0, y0, _], [x1, y1, _]]: [[f64; 3]; 2] = serde_json::from_value(view["crop"].clone()).ok()?;
            if !(x0 < x1 && y0 < y1) {
                return None;
            }
            let [top, cut, bottom, depth]: [Option<f64>; 4] = serde_json::from_value(view["heights"].clone()).ok()?;
            let (top, cut, bottom, depth) = (top?, cut?, bottom?, depth?);
            if !(bottom <= cut && cut <= top) {
                return None;
            }
            let view_range = ViewRange {
                top: Some(top - elevation),
                cut: cut - elevation,
                bottom: bottom - elevation,
                // Revit permits a depth above the bottom plane. In that case there is no underlay interval.
                depth: depth.min(bottom) - elevation,
                ..ViewRange::default()
            };
            Some(Element::PlanView(PlanView {
                level,
                name,
                view_range,
                crop: Some([P2(x0, y0), P2(x1, y1)]),
                graphics,
                parent: None,
                section_box: false,
                underlay: None,
            }))
        }
        "Section" => {
            let [x0, y0, z0]: [f64; 3] = serde_json::from_value(view["start"].clone()).ok()?;
            let [x1, y1, z1]: [f64; 3] = serde_json::from_value(view["end"].clone()).ok()?;
            let toward: [f64; 2] = serde_json::from_value(view["toward"].clone()).ok()?;
            let top = view["top"].as_f64()?;
            let depth = view["depth"].as_f64()?;
            let (start, end) = (P2(x0, y0), P2(x1, y1));
            let left = (end - start).unit().perp();
            if (z0 - z1).abs() > 0.01
                || top <= z0
                || depth <= 0.0
                || (end - start).length() < 1.0
                || (view["up"].as_f64()? - 1.0).abs() > 1e-6
                || (left.0 - toward[0]).abs() > 1e-6
                || (left.1 - toward[1]).abs() > 1e-6
            {
                return None;
            }
            Some(Element::Section(Section {
                name,
                type_name: None,
                number: None,
                start,
                end,
                near: None,
                depth: Some(depth),
                crop: Some([z0, top]),
                reference: None,
                mark: None,
                graphics,
                underlay: None,
            }))
        }
        _ => None,
    }
}

fn clear_preview(model: &mut Model, sheet: Guid, id: u32, [lo, hi]: [P2; 2], rectangles: &[[P2; 2]]) -> Result<(), String> {
    let variant = format!("revit-sheet-{id}-with-native-views");
    let Some(page) = model.sheet(sheet) else { return Ok(()) };
    let Some(index) = page.pictures.iter().position(|p| p.picture.starts_with("revit-sheet-reference-") || p.picture == variant) else {
        return Ok(());
    };
    let original = &page.pictures[index].picture;
    let picture = model.images.get(original).ok_or("missing Revit sheet preview")?;
    let shared = model
        .elements
        .values()
        .filter_map(|e| match e {
            Element::Sheet(sheet) => Some(&sheet.pictures),
            _ => None,
        })
        .flatten()
        .filter(|p| p.picture == *original)
        .nth(1)
        .is_some();
    let key = if shared { variant } else { original.clone() };
    let (width, height, rgb) = picture.pixels();
    let mut rgba: Vec<u8> = rgb.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    let col = |x: f64| (width as f64 * (x - lo.0) / (hi.0 - lo.0)).clamp(0.0, width as f64);
    let row = |y: f64| (height as f64 * (hi.1 - y) / (hi.1 - lo.1)).clamp(0.0, height as f64);
    let mut changed = false;
    for &[a, b] in rectangles {
        let start = col(a.0).floor() as usize;
        let end = col(b.0).ceil() as usize;
        for y in row(b.1).floor() as usize..row(a.1).ceil() as usize {
            let row = &mut rgba[4 * (y * width + start)..4 * (y * width + end)];
            changed |= row.iter().any(|&v| v != 255);
            row.fill(255);
        }
    }
    if !changed {
        return Ok(());
    }
    if !model.images.contains_key(&key) && model.images.len() >= MAX_IMAGES {
        return Err("the project cannot add another Revit sheet preview".into());
    }
    let png = bimcraft_core::render::rgba_png(width as u32, height as u32, &rgba)?;
    model.images.insert(key.clone(), Picture::from_file(&key, png)?);
    let Some(Element::Sheet(page)) = model.elements.get_mut(sheet) else { return Err("missing Revit sheet".into()) };
    page.pictures[index].picture = key;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimcraft_core::model::Sheet;
    use bimcraft_core::revit_source::LegendSheet;
    use serde_json::json;

    #[test]
    fn places_a_real_plan_on_the_sheet_at_source_scale_and_does_not_duplicate_it() {
        let mut model = Model::new("Revit floor plan");
        let level = model.guid(model.levels()[0].0);
        let paper = insert(
            &mut model,
            Element::Sheet(Sheet {
                number: "A1".into(),
                name: "Revit sheet".into(),
                size: "297x210".into(),
                title_block: bimcraft_core::titleblock::NONE.into(),
                ..Sheet::default()
            }),
        );
        let mut source = RevitSource::default();
        source.elements.insert(level, identity(&Value::Null, 20, -2000240, "Levels"));
        source.legend_sheets.insert(21, LegendSheet { sheet: paper, origin_mm: [-100.0, -20.0], layout: None });
        let z = model.level(level).unwrap().elevation;
        let imported = json!({"id":21,"viewports":[{
            "id":22,"view":{"id":23,"name":"Fitted Revit floor plan"},"rotation":0,"scale":25,
            "bounds":[[-50.0,10.0,0.0],[30.0,60.0,0.0]],
            "modelView":{"kind":"FloorPlan","level":20,"right":[1,0],"up":[0,1],
            "crop":[[100,200,0],[2100,1450,0]],"heights":[z+3000.,z+1200.,z,z]}
        }]});
        assert_eq!(place(&mut model, &mut source, &imported).unwrap(), (1, 0));
        model.check().unwrap();
        let viewport = model
            .on_sheet(paper)
            .into_iter()
            .find_map(|id| match model.elements.get(id) {
                Some(Element::Viewport(v)) => Some(v),
                _ => None,
            })
            .unwrap();
        assert_eq!((viewport.at, viewport.scale), (P2(90.0, 55.0), 25.0));
        let plan = model.plan_view(viewport.view).unwrap();
        assert_eq!(plan.level, level);
        assert_eq!(plan.crop, Some([P2(100.0, 200.0), P2(2100.0, 1450.0)]));
        assert_eq!(source.elements[&viewport.view].element_id, 23);
        assert_eq!(place(&mut model, &mut source, &imported).unwrap(), (0, 0));
        assert_eq!(model.on_sheet(paper).len(), 1);
    }
}
