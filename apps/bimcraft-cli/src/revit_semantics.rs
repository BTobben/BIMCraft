//! Attach source sheet-list rules and reusable view settings from Revit's project API.
use std::collections::BTreeMap;
use std::path::Path;

use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::model::{Element, Guid, Model, ParameterKind, ProjectParameter, Schedule, View3D, Viewport, paper};
use bimcraft_core::revit_source::RevitSource;
use bimcraft_core::schedule::{self, Field, Filter, Op, Paper, Sort};
use serde_json::{Value, json};

use crate::revit_drawings::name;
use crate::revit_reference::id;
use crate::revit_sheets::{read, source_object};

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let data: Value = serde_json::from_slice(&read(Path::new(path))?).map_err(|why| format!("{path}: {why}"))?;
    attach_data(session, data)
}

fn attach_data(session: &mut Session, data: Value) -> Result<Value, String> {
    let mut model = (*session.model).clone();
    let mut source = model.revit_source.as_deref().ok_or("open a project with Revit source data first")?.clone();
    if !source.document.sha256.as_ref().zip(data["sourceSha256"].as_str()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)) {
        return Err("the Revit project semantics belong to a different source revision".into());
    }
    let mut schedules = 0;
    let mut placements = 0;
    let mut views = 0;
    let mut skipped = Vec::new();
    let mut skipped_views = Vec::new();
    for spec in list(&data, "schedules")? {
        let Some(key) = id(&spec["id"]) else { continue };
        if source.elements.iter().any(|(guid, o)| o.element_id == key && model.elements.get(*guid).is_some()) {
            continue;
        }
        let mut candidate = model.clone();
        let mut candidate_source = source.clone();
        match sheet_list(&mut candidate, &mut candidate_source, &data, spec, key) {
            Ok(n) => {
                model = candidate;
                source = candidate_source;
                schedules += 1;
                placements += n;
            }
            Err(error) => skipped.push(json!({"id":key,"name":spec["name"],"reason":error})),
        }
    }
    for spec in list(&data, "views")? {
        let Some(key) = id(&spec["id"]) else { continue };
        let Some(label) = name(&spec["name"]) else { continue };
        if model.view_named(&label).is_some()
            || source.elements.iter().any(|(guid, o)| o.element_id == key && model.elements.get(*guid).is_some())
        {
            continue;
        }
        let camera = &spec["camera"];
        if !camera.is_object() || label == "{3D}" {
            continue;
        }
        if camera["perspective"] != false || camera["activeSectionBox"] != false {
            skipped_views.push(json!({"id":key,"name":label,"reason":"the source uses perspective or an active section box"}));
            continue;
        }
        let Ok([x, y, z]) = serde_json::from_value::<[f64; 3]>(camera["forward"].clone()) else { continue };
        let elevation = (-z).atan2(x.hypot(y)).to_degrees();
        if !(0.99..=1.01).contains(&x.hypot(y).hypot(z)) || !(-89.0..=89.0).contains(&elevation) {
            skipped_views.push(json!({"id":key,"name":label,"reason":"the source camera direction is outside the supported range"}));
            continue;
        }
        let identity = match source_object(spec, key, -2_000_279, "Views") {
            Ok(identity) => identity,
            Err(error) => {
                skipped_views.push(json!({"id":key,"name":label,"reason":error}));
                continue;
            }
        };
        let view = View3D { name: label, azimuth: (-y).atan2(-x).to_degrees(), elevation, ..View3D::default_view() };
        let inserted = model.insert(Element::View3D(view));
        source.elements.insert(model.guid(inserted), identity);
        views += 1;
    }
    let families = list(&data, "families")?.iter().filter(|v| v["formulas"].as_array().is_some_and(|f| !f.is_empty())).count();
    source.project_semantics = Some(data);
    model.revit_source = Some(source.into());
    model.sync_library();
    model.check()?;
    session.model = model.into();
    Ok(json!({"sheet_lists":schedules, "placed_sheet_lists":placements, "named_orthographic_views":views,
        "families_with_preserved_formulas":families,"skipped_sheet_lists":skipped,"skipped_3d_views":skipped_views}))
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], String> {
    value[key].as_array().map(Vec::as_slice).ok_or_else(|| format!("missing {key} in Revit project semantics"))
}

fn op(value: &Value) -> Option<Op> {
    Some(match value.as_str()? {
        "Equal" => Op::Equals,
        "NotEqual" => Op::NotEquals,
        "GreaterThan" => Op::Greater,
        "GreaterThanOrEqual" => Op::GreaterOrEqual,
        "LessThan" => Op::Less,
        "LessThanOrEqual" => Op::LessOrEqual,
        "Contains" => Op::Contains,
        "NotContains" => Op::NotContains,
        "BeginsWith" => Op::BeginsWith,
        "NotBeginsWith" => Op::NotBeginsWith,
        "EndsWith" => Op::EndsWith,
        "NotEndsWith" => Op::NotEndsWith,
        "HasValue" => Op::HasValue,
        "HasNoValue" => Op::HasNoValue,
        _ => return None,
    })
}

fn field_name(model: &mut Model, rows: &[Value], data: &Value, field: &Value) -> Result<String, String> {
    let param = field["parameter"].as_i64().ok_or("schedule field has no parameter identity")?;
    if field["calculated"] == true {
        return Err("calculated Revit schedule fields are not supported".into());
    }
    if data["numberParameter"] == param || data["nameParameter"] == param {
        return Ok(if data["numberParameter"] == param { "Number".into() } else { "Name".into() });
    }
    let key = param.to_string();
    let qualified = format!("Revit sheet parameter {key}");
    let label = field["name"].as_str().ok_or("Revit schedule field has no name")?;
    if let Some((name, _)) = model.parameters.iter().find(|(_, p)| p.description == qualified) {
        return Ok(name.clone());
    }
    let mut cleaned = String::new();
    for word in label.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()) {
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(word);
    }
    if !bimcraft_core::family::nameable(&cleaned)
        || model.parameters.contains_key(&cleaned)
        || schedule::own_field("sheet", &cleaned)
        || bimcraft_core::phasing::reserved(&cleaned)
    {
        cleaned = format!("Revit sheet field {}", param.unsigned_abs());
    }
    if model.parameters.contains_key(&cleaned) {
        return Err(format!("parameter name {cleaned} already exists"));
    }
    let values = rows.iter().filter_map(|row| row["values"].get(&key).filter(|v| !v.is_null()));
    let values: Vec<_> = values.collect();
    let kind = if values.iter().all(|v| v.is_string()) {
        ParameterKind::Text
    } else if values.iter().all(|v| v.as_i64().is_some()) {
        ParameterKind::Integer
    } else {
        return Err(format!("Revit field {label} needs unit or type translation"));
    };
    model.parameters.insert(
        cleaned.clone(),
        ProjectParameter { categories: vec!["sheet".into()], description: qualified, kind, ..ProjectParameter::default() },
    );
    Ok(cleaned)
}

fn sheet_list(model: &mut Model, source: &mut RevitSource, data: &Value, spec: &Value, eid: u32) -> Result<usize, String> {
    if spec["totals"] == true || list(spec, "sorting")?.iter().any(|s| s["header"] == true || s["footer"] == true || s["blank"] == true) {
        return Err("the Revit schedule uses totals or grouping decorations".into());
    }
    let instances = list(spec, "instances")?;
    if instances.len() > 1 || instances.iter().any(|v| v["segment"] != -1) {
        return Err("split or repeated Revit schedule placements are not supported".into());
    }
    let rows = list(data, "sheets")?;
    let mut names = BTreeMap::new();
    for f in list(spec, "fields")? {
        let key = f["id"].as_i64().ok_or("invalid Revit field identity")?;
        let name = field_name(model, rows, data, f)?;
        names.insert(key, name);
    }
    let get_field = |f: &Value, key: &str| f[key].as_i64().and_then(|id| names.get(&id)).cloned().ok_or("unknown Revit schedule field");
    for f in list(spec, "fields")? {
        let name = get_field(f, "id")?;
        if !model.parameters.contains_key(&name) {
            continue;
        }
        let key = f["parameter"].as_i64().ok_or("invalid Revit field parameter")?.to_string();
        for row in rows {
            let Some(page) = id(&row["id"]).and_then(|id| source.legend_sheets.get(&id)) else { continue };
            let Some(value) = row["values"].get(&key).filter(|v| !v.is_null() && v.as_str() != Some("")) else { continue };
            if let Some(params) = model.elements.get_mut(page.sheet).and_then(Element::params_mut) {
                params.entry(name.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    let mut fields = Vec::new();
    let mut columns = Vec::new();
    for f in list(spec, "fields")?.iter().filter(|f| f["hidden"] != true) {
        fields.push(Field { name: get_field(f, "id")?, heading: name(&f["heading"]), ..Field::default() });
        columns.push(f["width"].as_f64().filter(|w| *w >= 1.0).ok_or("invalid Revit column width")?);
    }
    if fields.is_empty() {
        return Err("a sheet list needs at least one visible column".into());
    }
    let filters = list(spec, "filters")?
        .iter()
        .map(|f| {
            Ok(Filter {
                field: get_field(f, "field")?,
                op: op(&f["op"]).ok_or("unsupported Revit schedule filter")?,
                value: f["value"].clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let sort = list(spec, "sorting")?
        .iter()
        .map(|s| Ok(Sort { field: get_field(s, "field")?, descending: s["descending"] == true }))
        .collect::<Result<Vec<_>, String>>()?;
    let original = &spec["paper"];
    let rows = list(original, "rows")?;
    let height = |key| original[key].as_f64().unwrap_or(0.0);
    let title = if spec["showTitle"] == true { height("title") } else { 0.0 };
    let header = if spec["showHeaders"] == true { height("header") } else { 0.0 };
    let row = rows.iter().filter_map(Value::as_f64).reduce(f64::min).unwrap_or(3.0).max(1.0);
    let anchor_height = title + header + rows.iter().filter_map(Value::as_f64).sum::<f64>();
    let label = name(&spec["name"]).ok_or("Revit schedule has no name")?;
    if model.view_named(&label).is_some() {
        return Err(format!("another view is already named {label}"));
    }
    let sc = Schedule {
        name: label,
        of: "sheet".into(),
        fields,
        filters,
        sort,
        grouped: spec["grouped"] == true,
        paper: Some(Paper { columns, title, header, row, anchor_height }),
        ..Schedule::default()
    };
    schedule::check(model, &sc)?;
    let schedule_id = model.insert(Element::Schedule(sc));
    let view = model.guid(schedule_id);
    source.elements.insert(view, source_object(spec, eid, -2_000_279, "Views")?);
    let mut placed = 0;
    for instance in instances {
        let key = id(&instance["id"]).ok_or("Revit schedule instance has no identity")?;
        let page =
            id(&instance["sheet"]).and_then(|id| source.legend_sheets.get(&id)).ok_or("import Revit sheets before placing their lists")?;
        let [lo, hi]: [P2; 2] = serde_json::from_value(instance["bounds"].clone()).map_err(|_| "invalid Revit schedule box")?;
        if !(lo.is_finite() && hi.is_finite() && lo.0 < hi.0 && lo.1 < hi.1) {
            return Err("invalid Revit schedule box".into());
        }
        let origin = P2(page.origin_mm[0], page.origin_mm[1]);
        remove_paper_ink(model, page.sheet, origin, lo, hi);
        let id = model.insert(Element::Viewport(Viewport {
            sheet: page.sheet,
            view,
            at: (lo + hi) * 0.5 - origin,
            scale: 1.0,
            angle: 0.0,
            follow_scale: false,
            detail_number: None,
        }));
        source.elements.insert(model.guid(id), source_object(instance, key, -2_000_510, "Schedule instances")?);
        placed += 1;
    }
    Ok(placed)
}

fn remove_paper_ink(model: &mut Model, sheet: Guid, origin: P2, lo: P2, hi: P2) {
    let Some(sh) = model.sheet(sheet) else { return };
    let Some((name, tb)) = model.title_block_of(sh) else { return };
    if !name.starts_with("Revit ")
        || model.sheets().into_iter().filter(|&id| model.sheet(id).is_some_and(|p| p.title_block == name)).nth(1).is_some()
    {
        return;
    }
    let Some(size) = paper(&sh.size) else { return };
    let margins = model.standard().sheet_margins(&sh.size);
    let anchor = origin + P2(size.0 - margins.right - tb.width, margins.bottom);
    let contains = |p: P2| {
        let p = p + anchor;
        (lo.0..=hi.0).contains(&p.0) && (lo.1..=hi.1).contains(&p.1)
    };
    let name = name.to_string();
    if let Some(tb) = model.title_blocks.get_mut(&name) {
        tb.lines.retain(|line| !line.points.iter().all(|&p| contains(p)));
        tb.fills.retain(|fill| !fill.rings.iter().flatten().all(|&p| contains(p)));
        tb.texts.retain(|text| !contains(text.at));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn revit_sheet_schedule_filters_typed_live_rows_and_keeps_source_identity() {
        use bimcraft_core::revit_source::LegendSheet;

        let mut session = Session::new();
        session.execute("sheet", &json!({"number":"S1","name":"Power ground floor","size":"A4"})).unwrap();
        session.execute("sheet", &json!({"number":"S2","name":"Site lighting","size":"A4"})).unwrap();
        let page = session.model.sheet_numbered("S1").unwrap();
        let guid = session.model.guid(page);
        let hash = "df".repeat(32);
        let mut source = RevitSource::default();
        source.document.sha256 = Some(hash.clone());
        source.legend_sheets.insert(10, LegendSheet { sheet: guid, origin_mm: [0.0, 0.0], layout: None });
        session.model_mut().revit_source = Some(source.into());
        let data = json!({
            "sourceSha256":hash,"numberParameter":-1007401,"nameParameter":-1007400,
            "families":[],"views":[],"sheets":[{"id":10,"values":{"-42":"Issued"}}],
            "schedules":[{
                "id":12,"uid":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-0000000c","name":"Power sheet list",
                "fields":[{"id":1,"parameter":-1007401,"heading":"No.","width":22},
                    {"id":2,"parameter":-1007400,"heading":"Description","width":45},
                    {"id":3,"parameter":-42,"name":"Issue status","width":32}],
                "filters":[{"field":2,"op":"Contains","value":"Power"}],"sorting":[{"field":1}],
                "paper":{"title":10,"header":6,"rows":[3]},"showTitle":true,"showHeaders":true,
                "instances":[{"id":13,"uid":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-0000000d",
                    "sheet":10,"bounds":[[15,110],[114,129]],"segment":-1}]
            }]
        });
        let mut wrong = data.clone();
        wrong["sourceSha256"] = json!("0".repeat(64));
        assert!(attach_data(&mut session, wrong).is_err());
        assert_eq!(attach_data(&mut session, data.clone()).unwrap()["placed_sheet_lists"], 1);
        let table = |s: &mut Session| s.execute("schedule", &json!({"name":"Power sheet list"})).unwrap();
        assert_eq!(table(&mut session)["rows"], json!([["S1", "Power ground floor", "Issued"]]));
        session.execute("modify", &json!({"ids":[guid],"params":{"Issue status":"Revised"}})).unwrap();
        session.execute("sheet", &json!({"number":"S0","name":"Power roof","size":"A4"})).unwrap();
        assert_eq!(attach_data(&mut session, data).unwrap()["sheet_lists"], 0);
        let edited = table(&mut session);
        assert_eq!(edited["rows"], json!([["S0", "Power roof", null], ["S1", "Power ground floor", "Revised"]]));
        let encoded = serde_json::to_string(&*session.model).unwrap();
        let reopened = Model::from_json(&encoded).unwrap();
        let schedule = reopened.view_named("Power sheet list").unwrap();
        assert_eq!(reopened.revit_source_of(schedule).unwrap().element_id, 12);
        assert!(bimcraft_core::sheet::draw(&reopened, page).is_some());
    }
}
