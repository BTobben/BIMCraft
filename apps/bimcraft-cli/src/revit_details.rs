//! Recover exact Revit detail geometry with a reference export for the imported file revision.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use bimcraft_core::curves::Curve;
use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::lines::{DetailLine, LineStyle};
use bimcraft_core::model::{Element, Sheet};
use bimcraft_core::pen::{MAX_PEN, Pen};
use bimcraft_core::revit_source::{CurveGeometry, CurveKind, CurveRecord, LegendSheet, Object};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::revit_drawings::{SourceStyle, install_style, name, paper_for, point};
use crate::revit_reference::{id, unique_id};

const MAX_BYTES: u64 = 32 << 20;

#[derive(Deserialize)]
struct Export {
    #[serde(rename = "sourceSha256")]
    source_sha256: String,
    lines: BTreeMap<u32, Value>,
    views: BTreeMap<u32, Value>,
}

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{path}: the Revit detail reference exceeds {MAX_BYTES} bytes"));
    }
    let export = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).map_err(|e| format!("{path}: {e}"))?;
    present(session, export)
}

struct Detail {
    id: u32,
    uid: String,
    plane_id: Option<u32>,
    source: CurveGeometry,
    curve: Curve,
    style: SourceStyle,
}

fn present(session: &mut Session, export: Export) -> Result<Value, String> {
    let mut model = (*session.model).clone();
    let mut source = model.revit_source.as_deref().ok_or("open a project with Revit source data first")?.clone();
    if source.document.sha256.as_ref().is_none_or(|sha| !sha.eq_ignore_ascii_case(&export.source_sha256)) {
        return Err("the Revit detail reference has a different source revision".into());
    }
    let existing: BTreeSet<_> =
        source.elements.iter().filter(|(g, _)| model.elements.id(**g).is_some()).map(|(_, o)| o.element_id).collect();
    let mut views = BTreeMap::<u32, Vec<Detail>>::new();
    for (element, value) in export.lines {
        let record = source
            .curves
            .get(&element)
            .filter(|r| r.kind != CurveKind::Sketch)
            .ok_or_else(|| format!("Revit line {element} is absent from the source inventory"))?;
        if existing.contains(&element) {
            continue;
        }
        let view = id(&value["view"])
            .filter(|id| record.view_id.is_none_or(|known| known == *id))
            .ok_or_else(|| format!("Revit line {element} has no matching owner view"))?;
        let detail = detail(element, &value, record)
            .ok_or_else(|| format!("Revit line {element} has unsupported or inconsistent geometry or style"))?;
        views.entry(view).or_default().push(detail);
    }
    let mut added = 0;
    for (&view, details) in &views {
        let v = export.views.get(&view).ok_or_else(|| format!("Revit view {view} is not in the reference"))?;
        let class = match v["kind"].as_u64() {
            Some(6) => "DBViewSheet",
            Some(11) => "DBViewLegend",
            _ => return Err(format!("Revit view {view} is not a sheet or a legend")),
        };
        if id(&v["id"]) != Some(view)
            || unique_id(&v["uid"], view).is_none()
            || v["scale"].as_u64() != Some(1)
            || point(&v["origin"]) != Some([0.0, 0.0, 0.0])
            || point(&v["right"]) != Some([1.0, 0.0, 0.0])
            || point(&v["up"]) != Some([0.0, 1.0, 0.0])
        {
            return Err(format!("Revit view {view} needs a supported 1:1 XY sheet or legend"));
        }
        let (origin, size) =
            paper_for(details.iter().map(|d| &d.curve)).ok_or_else(|| format!("Revit view {view} does not fit on paper"))?;
        let number = format!("RVT-DETAIL-{view}");
        if model.sheet_numbered(&number).is_some() || source.legend_sheets.contains_key(&view) {
            return Err(format!("Revit view {view} already has a sheet; use a fresh import for an expanded reference"));
        }
        let id = model.insert(Element::Sheet(Sheet {
            number,
            name: name(&v["name"]).ok_or_else(|| format!("Revit view {view} has no name"))?,
            size,
            title_block: bimcraft_core::titleblock::NONE.into(),
            ..Sheet::default()
        }));
        let sheet = model.guid(id);
        source.legend_sheets.insert(view, LegendSheet { sheet, origin_mm: [origin.0, origin.1], layout: None });
        for d in details {
            let style = install_style(&mut model, d.style.clone());
            let id = model.insert(Element::DetailLine(DetailLine {
                view: sheet,
                ceiling: false,
                curve: d.curve.map(|p| p - origin),
                style,
                insulation: None,
                centre_mark: false,
                cloud: None,
                revision: None,
            }));
            let record = source.curves.get_mut(&d.id).ok_or("missing Revit detail record")?;
            record.kind = CurveKind::Detail;
            record.view_id = Some(view);
            record.view_class = Some(class.into());
            record.plane_id = d.plane_id;
            record.style_id = Some(d.style.id);
            record.geometry = Some(d.source.clone());
            source.elements.insert(
                model.guid(id),
                Object {
                    element_id: d.id,
                    unique_id: Some(d.uid.clone()),
                    category_id: -2_000_051,
                    category: Some("Lines".into()),
                    family_id: None,
                    family: None,
                    type_id: None,
                    type_name: None,
                    level_id: None,
                    host_id: None,
                    group_id: None,
                    instance_parameters: Vec::new(),
                    notes: Vec::new(),
                },
            );
            added += 1;
        }
    }
    if added > 0 {
        model.revit_source = Some(source.into());
        model.sync_library();
        model.check()?;
        session.model = model.into();
    }
    Ok(json!({"detail_lines_added": added, "detail_sheets_added": views.len()}))
}

fn detail(element: u32, v: &Value, record: &CurveRecord) -> Option<Detail> {
    if id(&v["id"])? != element {
        return None;
    }
    let uid = unique_id(&v["uid"], element)?.to_string();
    let plane_id = id(&v["plane"]);
    if record.plane_id.is_some_and(|known| Some(known) != plane_id) {
        return None;
    }
    let c = &v["curve"];
    let xy = |[x, y, z]: [f64; 3]| (z.abs() <= 0.01).then_some(P2(x, y));
    let (source, curve) = match (v["class"].as_str()?, c["kind"].as_str()?, c["bounded"].as_bool()?) {
        ("DetailLine", "Line", true) => {
            let (start, end) = (point(&c["a"])?, point(&c["b"])?);
            if let Some(known) = &record.geometry {
                let CurveGeometry::Line { start: a, end: b } = *known else { return None };
                let near = |p: [f64; 3], q: [f64; 3]| p.into_iter().zip(q).all(|(p, q)| (p - q).abs() <= 0.01);
                if !(near(a, start) && near(b, end) || near(b, start) && near(a, end)) {
                    return None;
                }
            }
            (CurveGeometry::Line { start, end }, Curve::line(xy(start)?, xy(end)?))
        }
        ("DetailArc", "Arc", false) if record.geometry.is_none() => {
            let (centre, radius) = (point(&c["center"])?, c["radius"].as_f64()?);
            let (x_axis, y_axis) = (point(&c["x"])?, point(&c["y"])?);
            let dot = |p: [f64; 3], q: [f64; 3]| p.into_iter().zip(q).map(|(p, q)| p * q).sum::<f64>();
            if x_axis[2].abs() > 1e-9
                || y_axis[2].abs() > 1e-9
                || dot(x_axis, y_axis).abs() > 1e-9
                || (dot(x_axis, x_axis) - 1.0).abs() > 1e-9
                || (dot(y_axis, y_axis) - 1.0).abs() > 1e-9
            {
                return None;
            }
            (
                CurveGeometry::Arc { centre, radius, x_axis, y_axis, start_angle: 0.0, end_angle: std::f64::consts::TAU },
                Curve::Circle { centre: xy(centre)?, radius },
            )
        }
        _ => return None,
    };
    DetailLine::check_curve(&curve, "Revit detail curve").ok()?;
    let v = &v["style"];
    let style_id = id(&v["id"])?;
    if record.style_id.is_some_and(|known| known != style_id) || v["pattern"].as_i64() != Some(-3_000_010) {
        return None;
    }
    let weight = u8::try_from(v["weight"].as_u64()?).ok().filter(|&n| n <= MAX_PEN)?;
    let style = SourceStyle {
        id: style_id,
        name: name(&v["name"])?,
        style: LineStyle { pen: Pen(weight), color: serde_json::from_value(v["color"].clone()).ok()?, pattern: None },
    };
    Some(Detail { id: element, uid, plane_id, source, curve, style })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use bimcraft_core::model::Model;
    use bimcraft_core::revit_source::RevitSource;

    #[test]
    fn a_recovered_detail_circle_keeps_its_radius_and_can_be_moved_and_reopened() {
        let mut session = Session::new();
        let mut source = RevitSource::default();
        let sha = "ab".repeat(32);
        source.document.sha256 = Some(sha.clone());
        source.curves.insert(
            20,
            CurveRecord {
                kind: CurveKind::Detail,
                view_id: Some(5),
                view_class: None,
                plane_id: None,
                owner_id: None,
                style_id: None,
                geometry: None,
            },
        );
        session.model_mut().revit_source = Some(source.into());
        let uid = "ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73";
        let mut export = json!({
            "sourceSha256":sha,
            "lines":{"20":{"id":20,"uid":format!("{uid}-00000014"),"view":5,"plane":10,"class":"DetailArc",
                "curve":{"kind":"Arc","bounded":false,"center":[200,100,0],"radius":0.325,"x":[1,0,0],"y":[0,1,0]},
                "style":{"id":7,"name":"Fixture","color":[32,0,0],"weight":2,"pattern":-3000010}}},
            "views":{"5":{"id":5,"uid":format!("{uid}-00000005"),"name":"Fixture","kind":11,"scale":1,
                "origin":[0,0,0],"right":[1,0,0],"up":[0,1,0]}}
        });
        export["sourceSha256"] = json!("00".repeat(32));
        assert!(present(&mut session, serde_json::from_value(export.clone()).unwrap()).is_err());
        export["sourceSha256"] = json!(sha);
        assert_eq!(present(&mut session, serde_json::from_value(export.clone()).unwrap()).unwrap()["detail_lines_added"], 1);
        assert_eq!(present(&mut session, serde_json::from_value(export).unwrap()).unwrap()["detail_lines_added"], 0);
        let (id, original) = session
            .model
            .elements
            .iter()
            .find_map(|(&id, e)| match e {
                Element::DetailLine(l) => Some((id, l.curve.clone())),
                _ => None,
            })
            .unwrap();
        let Curve::Circle { centre, radius } = original else { panic!("missing native circle") };
        assert_eq!(radius, 0.325);
        session.execute("move", &json!({"by":[3,7],"ids":[id]})).unwrap();
        let restored = Model::from_json(&serde_json::to_string(&*session.model).unwrap()).unwrap();
        let Some(Element::DetailLine(line)) = restored.elements.get(id) else { panic!("missing edited native circle") };
        let Curve::Circle { centre: moved, radius: kept } = line.curve else { panic!("no circle after reopen") };
        assert!(moved.dist(centre + P2(3.0, 7.0)) <= 0.001);
        assert_eq!(kept, radius);
        assert_eq!(restored.revit_source_of(id).unwrap().element_id, 20);
    }
}
