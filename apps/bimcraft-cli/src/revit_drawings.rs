//! Present verified Revit legend vectors as editable sheet annotations.
use std::collections::{BTreeMap, BTreeSet};

use bimcraft_core::curves::Curve;
use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::lines::{DetailLine, LineStyle, default_style};
use bimcraft_core::model::{Element, MAX_COORD, MAX_PAPER, MAX_TEXT, MIN_PAPER, Model, Sheet};
use bimcraft_core::pen::{MAX_PEN, Pen};
use bimcraft_core::revit_source::{CurveGeometry, CurveKind, CurveRecord, LegendSheet, Object, RevitSource};
use serde_json::{Value, json};

use crate::revit_reference::id;

const LEGEND_CLASS: &str = "DBViewLegend";
const SOLID_PATTERN_ID: i64 = -3_000_010;
const TOLERANCE_MM: f64 = 0.01;
pub(super) const MARGIN_MM: f64 = 10.0;

pub fn present(session: &mut Session) -> Result<Value, String> {
    let source = session.model.revit_source.as_deref().ok_or("open a project with Revit source data first")?;
    let api = source.api_reference.as_ref().ok_or("attach the project's Revit API reference first")?;
    let mut model = (*session.model).clone();
    let mut updated = source.clone();
    let mut annotated = 0;
    let mut sheets = 0;
    let mut unread = BTreeSet::new();
    let existing: BTreeSet<_> = source.legend_sheets.iter().filter(|(_, s)| model.sheet(s.sheet).is_some()).map(|(&id, _)| id).collect();
    let mut legends: BTreeMap<u32, Vec<LegendCurve>> = BTreeMap::new();
    let mut incomplete = BTreeSet::new();
    for (&element_id, record) in &source.curves {
        if record.kind != CurveKind::Detail || record.view_class.as_deref() != Some(LEGEND_CLASS) {
            continue;
        }
        let Some(view) = record.view_id else {
            unread.insert(element_id);
            continue;
        };
        if existing.contains(&view) {
            continue;
        }
        let curve = api.elements.get(&element_id).and_then(|element| legend_curve(element_id, record, element));
        if let Some(curve) = curve {
            legends.entry(view).or_default().push(curve);
        } else {
            unread.insert(element_id);
            incomplete.insert(view);
        }
    }
    let restyled = apply_plan_styles(&mut model, source);
    for (view, curves) in legends {
        let Some(first) = curves.first() else { continue };
        if incomplete.contains(&view) || curves.iter().any(|c| c.plane != first.plane) {
            unread.extend(curves.iter().map(|c| c.element_id));
            continue;
        }
        let Some((origin, size)) = paper_for(curves.iter().map(|line| &line.curve)) else {
            unread.extend(curves.iter().map(|c| c.element_id));
            continue;
        };
        let number = sheet_number(&model, view);
        let id = model.insert(Element::Sheet(Sheet {
            number,
            name: first.view_name.clone(),
            size,
            title_block: bimcraft_core::titleblock::NONE.into(),
            ..Sheet::default()
        }));
        let sheet = model.guid(id);
        updated.legend_sheets.insert(view, LegendSheet { sheet, origin_mm: [origin.0, origin.1], layout: None });
        for line in curves {
            let style = install_style(&mut model, line.style);
            let id = model.insert(Element::DetailLine(DetailLine {
                view: sheet,
                ceiling: false,
                curve: line.curve.map(|point| point - origin),
                style,
                insulation: None,
                centre_mark: false,
                cloud: None,
                revision: None,
            }));
            updated.elements.insert(
                model.guid(id),
                Object {
                    element_id: line.element_id,
                    category_id: -2_000_051,
                    category: Some("Lines".into()),
                    unique_id: Some(line.unique_id),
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
            annotated += 1;
        }
        sheets += 1;
    }
    if sheets > 0 || restyled > 0 {
        updated.elements.retain(|guid, _| model.elements.id(*guid).is_some());
        model.revit_source = Some(updated.into());
        model.sync_library();
        model.check()?;
        session.model = std::sync::Arc::new(model);
    }
    Ok(json!({
        "legend_sheets_added": sheets,
        "legend_lines_added": annotated,
        "model_line_styles_applied": restyled,
        "legend_source_ids_unread": unread,
    }))
}

struct LegendCurve {
    element_id: u32,
    unique_id: String,
    view_name: String,
    plane: Plane,
    curve: Curve,
    style: SourceStyle,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Plane {
    origin: [f64; 3],
    x: [f64; 3],
    y: [f64; 3],
    normal: [f64; 3],
}

#[derive(Clone)]
pub(super) struct SourceStyle {
    pub id: u32,
    pub name: String,
    pub style: LineStyle,
}

pub(super) fn name(value: &Value) -> Option<String> {
    let text: String = value.as_str()?.chars().filter(|ch| !ch.is_control()).take(MAX_TEXT - 32).collect();
    (!text.trim().is_empty()).then_some(text)
}

pub(super) fn point(value: &Value) -> Option<[f64; 3]> {
    let values = value.as_array()?;
    let [x, y, z] = values.as_slice() else { return None };
    let p = [x.as_f64()?, y.as_f64()?, z.as_f64()?];
    p.iter().all(|n| n.is_finite() && n.abs() <= MAX_COORD).then_some(p)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

pub(super) fn plane(value: &Value) -> Option<Plane> {
    let origin = point(&value["originMm"])?;
    let x = point(&value["xAxis"])?;
    let y = point(&value["yAxis"])?;
    let normal = point(&value["normal"])?;
    let unit = |v| (dot(v, v) - 1.0).abs() <= 1e-8;
    (unit(x) && unit(y) && unit(normal) && dot(x, y).abs() <= 1e-8 && dot(x, normal).abs() <= 1e-8 && dot(y, normal).abs() <= 1e-8)
        .then_some(Plane { origin, x, y, normal })
}

impl Plane {
    pub(super) fn project(self, p: [f64; 3]) -> Option<P2> {
        let d = std::array::from_fn(|i| p[i] - self.origin[i]);
        (dot(d, self.normal).abs() <= TOLERANCE_MM).then(|| P2(dot(d, self.x), dot(d, self.y)))
    }
}

pub(super) fn verified_geometry(record: &CurveRecord, reference: &Value) -> Option<[[f64; 3]; 3]> {
    if record.plane_id? != id(&reference["sketchPlane"]["id"])? {
        return None;
    }
    let owner = match &reference["ownerView"] {
        Value::Null => None,
        owner => Some(id(&owner["id"])?),
    };
    if owner != record.view_id {
        return None;
    }
    let geometry = &reference["geometry"];
    let a = point(&geometry["startMm"])?;
    let b = point(&geometry["endMm"])?;
    let middle = point(&geometry["midMm"])
        .or_else(|| (geometry["kind"].as_str() == Some("Line")).then(|| std::array::from_fn(|i| (a[i] + b[i]) / 2.0)))?;
    let actual = [a, b, middle];
    let expected = match (record.geometry.as_ref()?, geometry["kind"].as_str()?) {
        (CurveGeometry::Line { start, end }, "Line") => [*start, *end, std::array::from_fn(|i| (start[i] + end[i]) / 2.0)],
        (CurveGeometry::Arc { centre, radius, x_axis, y_axis, start_angle, end_angle }, "Arc") => {
            let (start_angle, end_angle, radius) = (*start_angle, *end_angle, *radius);
            if radius <= 0.0
                || !(0.0..=std::f64::consts::TAU).contains(&(end_angle - start_angle))
                || (radius - geometry["radiusMm"].as_f64()?).abs() > TOLERANCE_MM
            {
                return None;
            }
            [start_angle, end_angle, (start_angle + end_angle) / 2.0].map(|a| {
                let (s, c) = a.sin_cos();
                std::array::from_fn(|i| centre[i] + radius * (c * x_axis[i] + s * y_axis[i]))
            })
        }
        _ => return None,
    };
    let near = |p: [f64; 3], q: [f64; 3]| p.into_iter().zip(q).map(|(x, y)| (x - y).powi(2)).sum::<f64>() <= TOLERANCE_MM.powi(2);
    let [a, b, mid] = expected;
    let [x, y, middle] = actual;
    (near(mid, middle) && ((near(a, x) && near(b, y)) || (near(a, y) && near(b, x)))).then_some(expected)
}

fn source_style(record: &CurveRecord, reference: &Value) -> Option<SourceStyle> {
    let style_id = id(&reference["style"]["id"])?;
    if record.style_id.is_some_and(|id| id != style_id) || reference["styleProjectionPatternId"].as_i64() != Some(SOLID_PATTERN_ID) {
        return None;
    }
    let weight = u8::try_from(reference["styleProjectionWeight"].as_u64()?).ok().filter(|&n| n <= MAX_PEN)?;
    let color = serde_json::from_value(reference["styleColor"].clone()).ok()?;
    Some(SourceStyle {
        id: style_id,
        name: name(&reference["style"]["name"])?,
        style: LineStyle { pen: Pen(weight), color, pattern: None },
    })
}

fn legend_curve(element_id: u32, record: &CurveRecord, element: &Value) -> Option<LegendCurve> {
    let reference = &element["curve"];
    if !matches!(reference["ownerViewType"].as_str(), Some("11" | "Legend")) {
        return None;
    }
    let plane = plane(&reference["plane"])?;
    let [start, end, mid] = verified_geometry(record, reference)?;
    let (a, b, centre) = (plane.project(start)?, plane.project(end)?, plane.project(mid)?);
    let curve =
        if matches!(record.geometry, Some(CurveGeometry::Arc { .. })) { Curve::arc_through(a, b, centre) } else { Curve::line(a, b) };
    curve.check("Revit legend curve").ok()?;
    Some(LegendCurve {
        element_id,
        unique_id: element["uniqueId"].as_str()?.to_owned(),
        view_name: name(&reference["ownerView"]["name"])?,
        plane,
        curve,
        style: source_style(record, reference)?,
    })
}

pub(super) fn paper_for<'a>(curves: impl IntoIterator<Item = &'a Curve>) -> Option<(P2, String)> {
    let mut points = curves.into_iter().flat_map(Curve::points);
    let P2(x, y) = points.next()?;
    let (mut lo, mut hi) = (P2(x, y), P2(x, y));
    for P2(x, y) in points {
        lo = P2(lo.0.min(x), lo.1.min(y));
        hi = P2(hi.0.max(x), hi.1.max(y));
    }
    let width = ((hi.0 - lo.0) + 2.0 * MARGIN_MM).ceil().max(MIN_PAPER);
    let height = ((hi.1 - lo.1) + 2.0 * MARGIN_MM).ceil().max(MIN_PAPER);
    (width <= MAX_PAPER && height <= MAX_PAPER).then(|| (P2(lo.0 - MARGIN_MM, lo.1 - MARGIN_MM), format!("{width}x{height}")))
}

fn sheet_number(model: &Model, view: u32) -> String {
    let base = format!("RVT-LEG-{view}");
    let taken: BTreeSet<_> = model
        .elements
        .values()
        .filter_map(|e| match e {
            Element::Sheet(sh) => Some(sh.number.as_str()),
            _ => None,
        })
        .collect();
    if !taken.contains(base.as_str()) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|n| !taken.contains(n.as_str())).unwrap_or(base)
}

pub(super) fn install_style(model: &mut Model, source: SourceStyle) -> String {
    let base = format!("Revit {} [{}]", source.name, source.id);
    let mut name = base.clone();
    let mut suffix = 2;
    loop {
        match model.line_styles.get(&name) {
            Some(existing) if *existing == source.style => return name,
            None => {
                model.line_styles.insert(name.clone(), source.style);
                return name;
            }
            _ => {
                name = format!("{base} ({suffix})");
                suffix += 1;
            }
        }
    }
}

fn apply_plan_styles(model: &mut Model, source: &RevitSource) -> usize {
    let Some(api) = &source.api_reference else { return 0 };
    let Some(default) = default_style(&model.line_styles, model.language).cloned() else { return 0 };
    let updates: Vec<_> = source
        .elements
        .iter()
        .filter_map(|(guid, object)| {
            let record = source.curves.get(&object.element_id).filter(|r| r.kind == CurveKind::Model)?;
            let id = model.elements.id(*guid)?;
            let Element::DetailLine(line) = model.elements.get(id)? else { return None };
            if line.style != default {
                return None;
            }
            let reference = &api.elements.get(&object.element_id)?["curve"];
            verified_geometry(record, reference)?;
            Some((id, source_style(record, reference)?))
        })
        .collect();
    let count = updates.len();
    for (id, style) in updates {
        let style = install_style(model, style);
        if let Some(Element::DetailLine(line)) = model.elements.get_mut(id) {
            line.style = style;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use bimcraft_core::revit_source::ApiReference;

    fn legend_sample() -> (CurveRecord, Value) {
        let arc = CurveGeometry::Arc {
            centre: [1000.0, 1000.0, 0.0],
            radius: 25.0,
            x_axis: [1.0, 0.0, 0.0],
            y_axis: [0.0, 1.0, 0.0],
            start_angle: 0.0,
            end_angle: std::f64::consts::PI,
        };
        let sketch = CurveRecord {
            kind: CurveKind::Detail,
            view_id: Some(5),
            view_class: Some(LEGEND_CLASS.into()),
            plane_id: Some(6),
            owner_id: None,
            style_id: Some(8),
            geometry: Some(arc),
        };
        let element = json!({
            "elementId": 20, "uniqueId":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-00000014",
            "curve":{
                "ownerView":{"id":5,"name":"Fixture legend"}, "ownerViewType":"11", "sketchPlane":{"id":6},
                "style":{"id":8,"name":"Example"}, "styleColor":[8,12,16], "styleProjectionWeight":3,
                "styleProjectionPatternId":SOLID_PATTERN_ID,
                "plane":{"originMm":[0,0,0],"xAxis":[1,0,0],"yAxis":[0,1,0],"normal":[0,0,1]},
                "geometry":{"kind":"Arc", "radiusMm":25, "startMm":[1025,1000,0],"endMm":[975,1000,0],"midMm":[1000,1025,0]}
            }
        });
        (sketch, element)
    }

    #[test]
    fn legend_sheet_keeps_arc_scale_and_style_and_can_be_edited() {
        let (sketch, element) = legend_sample();
        let mut session = Session::new();
        session.model_mut().revit_source = Some(
            RevitSource {
                curves: [(20, sketch)].into_iter().collect(),
                api_reference: Some(ApiReference {
                    document: Value::Null,
                    elements: [(20, element)].into_iter().collect(),
                    types: BTreeMap::new(),
                }),
                ..RevitSource::default()
            }
            .into(),
        );
        let reply = present(&mut session).unwrap();
        assert_eq!(reply["legend_sheets_added"], 1);
        assert_eq!(reply["legend_lines_added"], 1);
        let source = session.model.revit_source.as_ref().unwrap();
        let view = &source.legend_sheets[&5];
        let sheet = session.model.sheet(view.sheet).unwrap();
        assert_eq!(sheet.name, "Fixture legend");
        let (&guid, record) = source.elements.iter().next().unwrap();
        assert_eq!(record.element_id, 20);
        let id = session.model.elements.id(guid).unwrap();
        let line = match session.model.elements.get(id).unwrap() {
            Element::DetailLine(line) => line,
            _ => panic!("missing editable legend vector"),
        };
        assert_eq!(line.view, view.sheet);
        assert_eq!((line.curve.start().0 - line.curve.end().0).abs(), 50.0);
        assert_eq!(session.model.line_styles[&line.style].color, [8, 12, 16]);
        assert_eq!(session.model.line_styles[&line.style].pen, Pen(3));
        let drawing = bimcraft_core::sheet::draw(&session.model, view.sheet).unwrap();
        let point = drawing.view.px(line.curve.middle());
        assert!(point.0 > 0.0 && point.0 < drawing.view.width as f32);
        assert!(point.1 > 0.0 && point.1 < drawing.view.height as f32);
        assert_eq!(drawing.pick(point, 1.0), Some(id));
        session.execute("move", &json!({"ids":[id],"by":[2,0]})).unwrap();
        let edited = session.model.elements.get(id).unwrap().clone();
        assert_eq!(present(&mut session).unwrap()["legend_lines_added"], 0);
        let restored = Model::from_json(&serde_json::to_string(&*session.model).unwrap()).unwrap();
        assert_eq!(restored.elements.get(id), Some(&edited));
        assert_eq!(restored.revit_source_of(id).unwrap().element_id, 20);
    }

    #[test]
    fn source_arc_radius_and_owner_must_match_before_projection() {
        let (sketch, element) = legend_sample();
        let mut bad = element.clone();
        bad["curve"]["geometry"]["radiusMm"] = json!(26);
        assert!(legend_curve(20, &sketch, &bad).is_none());
        let mut bad = element;
        bad["curve"]["ownerView"]["id"] = json!(9);
        assert!(legend_curve(20, &sketch, &bad).is_none());
    }
}
