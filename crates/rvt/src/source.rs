//! Source relations and curves captured from the Revit import's record and data passes.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use bimcraft_core::curves::Curve;
use bimcraft_core::engine::Session;
use bimcraft_core::ids::Guid;
use bimcraft_core::lines::{DetailLine, default_style};
use bimcraft_core::model::{Element, Model};
use bimcraft_core::revit_source::{CurveGeometry, CurveKind, CurveRecord, Document, Group, Object, Parameter, ParameterValue, RevitSource};

use crate::curves::{BoundedArc, BoundedLine, arc_values_at, line_at};
use crate::floors::OST_SKETCH_LINES;
use crate::import::{Facts, Import};
use crate::inventory::{Gathered, Inventory, OST_LEVELS, Wants, category_name};
use crate::records::{Record, u32_at};

pub(crate) const OST_LINES: i64 = -2_000_051;
pub(crate) const OST_GROUPS: i64 = -2_000_095;
const OST_ROOMS: i64 = -2_000_160;
const BOX_TOLERANCE_FEET: f64 = 0.001;
const FEET_TO_MM: f64 = 304.8;
const WINDOW: usize = 8192;
const CURVE_TAG: [u8; 4] = [4, 0, 8, 1];

pub(crate) fn fingerprint(mut input: impl Read, max: u64) -> crate::Result<String> {
    use std::fmt::Write as _;
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    let mut head = [0; 65536];
    let mut size = 0;
    loop {
        let n = input.read(&mut head).map_err(|e| crate::Error::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > max {
            return Err(crate::Error::Format(format!("the Revit file is larger than {max} bytes")));
        }
        sha.update(&head[..n]);
    }
    let mut hex = String::with_capacity(64);
    for b in sha.finish().as_ref() {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

pub(crate) fn document(revit: &mut crate::Revit, name: String, release: u32, sha256: Option<String>) -> Document {
    let guid = revit
        .basic_file_info()
        .ok()
        .and_then(|basic| basic.guid)
        .and_then(|raw| {
            let value = raw.trim().trim_matches(['{', '}']);
            (value.len() == 36).then(|| Guid::parse(value)).flatten()
        })
        .filter(|guid| !guid.is_nil());
    Document { name, release, guid, sha256 }
}

pub(crate) fn wanted(f: &Facts, w: &mut Wants) {
    if f.release == 2013 {
        w.parameter_classes.extend(f.current.values().filter(|r| !r.inside).map(|r| (r.id, r.class_tag)));
        w.parameter_classes.extend(f.symbol_classes.iter().map(|(&id, &class)| (id, class)));
    }
    for category in [OST_LINES, OST_SKETCH_LINES, OST_GROUPS] {
        w.source_data.extend(f.of_category(category).map(|r| r.id));
    }
}

fn one_ref(refs: &[u64], accepts: impl Fn(u32) -> bool) -> Option<u32> {
    let mut matching = refs.iter().filter_map(|&id| u32::try_from(id).ok()).filter(|&id| accepts(id));
    let first = matching.next()?;
    matching.all(|id| id == first).then_some(first)
}

fn type_id(r: &Record, f: &Facts, g: &Gathered) -> Option<u32> {
    let declared = |id| {
        id != r.id
            && (f.types.get(&r.category).is_some_and(|ids| ids.contains(&id))
                || f.symbols.get(&r.category).is_some_and(|ids| ids.contains(&id)))
    };
    f.symbols
        .get(&r.category)
        .and_then(|symbols| crate::openings::symbol_of(r, symbols, g, r.category, f.release))
        .map(|(id, _)| id)
        .or_else(|| one_ref(&r.refs, declared))
        .or_else(|| crate::openings::symbol_of(r, &BTreeSet::new(), g, r.category, f.release).map(|(id, _)| id))
}

fn append_group_members(f: &Facts, g: &Gathered, release: u32, groups: &mut BTreeMap<u32, Group>) -> BTreeMap<u32, u32> {
    let mut owners: BTreeMap<u32, Option<u32>> = BTreeMap::new();
    if !(2012..=2014).contains(&release) {
        return BTreeMap::new();
    }
    for r in f.of_category(OST_GROUPS).filter(|r| Some(r.class_tag) == f.tags.group && !r.inside) {
        let candidates: BTreeSet<u32> = r
            .refs
            .iter()
            .filter_map(|&id| u32::try_from(id).ok())
            .filter(|&id| id != r.id && f.current.get(&id).is_some_and(|other| other.refs.contains(&u64::from(r.id))))
            .collect();
        let Some((members, _)) =
            g.data.get(&r.id).and_then(|copies| crate::data::newest(copies, |bytes| group_members(bytes, &candidates)))
        else {
            continue;
        };
        for &member in &members {
            owners.entry(member).and_modify(|held| *held = None).or_insert(Some(r.id));
        }
        let group_type =
            one_ref(&r.refs, |id| g.source_classes.get(&id).is_some_and(|s| s == "ElementGroupType")).or_else(|| type_id(r, f, g));
        groups.insert(r.id, Group { type_id: group_type, members });
    }
    // A conflicting ownership claim is not recorded on either group or its member.
    groups.retain(|&group, entry| entry.members.iter().all(|member| owners.get(member) == Some(&Some(group))));
    groups.iter().flat_map(|(&group, entry)| entry.members.iter().map(move |member| (*member, group))).collect()
}

/// Legacy ElementGroup's counted ElementId vector. Match only a complete list independently
/// corroborated by reciprocal references, with a unique result inside this group's own data.
fn group_members(bytes: &[u8], candidates: &BTreeSet<u32>) -> Option<Vec<u32>> {
    let bytes = bytes.get(..bytes.len().min(WINDOW))?;
    let mut found = None;
    for at in 0..bytes.len().saturating_sub(12) {
        let Some(n) = u32_at(bytes, at).map(|n| n as usize).filter(|n| (1..=candidates.len()).contains(n)) else { continue };
        let end = at + 4 + 4 * n;
        if u32_at(bytes, end) != Some(0) {
            continue;
        }
        let mut members = BTreeSet::new();
        for p in (at + 4..end).step_by(4) {
            if let Some(id) = u32_at(bytes, p).filter(|id| candidates.contains(id)) {
                members.insert(id);
            }
        }
        if members.len() != n {
            continue;
        }
        if found.as_ref().is_some_and(|held| held != &members) {
            return None;
        }
        found = Some(members);
    }
    found.map(|m| m.into_iter().collect())
}

pub(crate) fn capture(cx: &mut Import, document: Document, f: &Facts, g: &Gathered, inventory: &Inventory) {
    let mut source = RevitSource { document, ..RevitSource::default() };
    let memberships = append_group_members(f, g, f.release, &mut source.groups);
    capture_curves(cx, f, g, inventory, &mut source);

    let by_level: BTreeMap<Guid, u32> = cx.levels.iter().map(|(id, guid)| (*guid, *id)).collect();
    for (&id, &element_id) in &cx.source_ids {
        let Some(element) = cx.model.elements.get(id) else { continue };
        let record = f.current.get(&element_id);
        let category_id = record.map_or(OST_LEVELS, |r| r.category);
        let family = record.and_then(|r| {
            crate::openings::family_of(r, g, r.category, f.release)
                .map(|(id, _)| id)
                .or_else(|| one_ref(&r.refs2, |id| g.source_classes.get(&id).is_some_and(|class| class == "Family")))
        });
        let type_id = record.and_then(|r| type_id(r, f, g));
        let room_parameters = g.rooms.get(&element_id).filter(|_| category_id == OST_ROOMS).map_or_else(Vec::new, |(number, name)| {
            [(crate::data::ROOM_NUMBER, number), (crate::data::ROOM_NAME, name)]
                .into_iter()
                .map(|(key, value)| Parameter { key, value: ParameterValue::Text(value.clone()), unit: None })
                .collect()
        });
        let mut instance_parameters: Vec<Parameter> = g.source_parameters.get(&element_id).cloned().unwrap_or_default();
        for parameter in room_parameters {
            if !instance_parameters.iter().any(|existing| existing.key == parameter.key) {
                instance_parameters.push(parameter);
            }
        }
        if let Some((id, params)) =
            type_id.and_then(|id| g.source_parameters.get(&id).filter(|params| !params.is_empty()).map(|params| (id, params)))
        {
            source.type_parameters.entry(id).or_insert_with(|| params.clone());
        }
        let level_id = record.and_then(|r| one_ref(&r.refs, |id| f.elevations.contains_key(&id))).or_else(|| {
            let level = by_level.get(&cx.model.level_of(element)?)?;
            record?.refs.contains(&u64::from(*level)).then_some(*level)
        });
        let host_id = cx.model.host_of(id).and_then(|host| cx.source_ids.get(&host).copied());
        source.elements.insert(
            cx.model.guid(id),
            Object {
                element_id,
                category_id,
                category: category_name(category_id).map(str::to_owned),
                unique_id: None,
                family_id: family,
                family: family.and_then(|id| g.names.get(&id).map(|(name, _)| name.clone())),
                type_id,
                type_name: type_id.and_then(|id| g.names.get(&id).map(|(name, _)| name.clone())),
                level_id,
                host_id,
                group_id: memberships.get(&element_id).copied(),
                instance_parameters,
                notes: Vec::new(),
            },
        );
    }
    cx.model.revit_source = Some(source.into());
}

fn capture_curves(cx: &mut Import, f: &Facts, g: &Gathered, inv: &Inventory, source: &mut RevitSource) {
    let sketch_owners: BTreeMap<u32, u32> =
        crate::floors::sketch_lines(f).into_iter().flat_map(|(id, lines)| lines.into_iter().map(move |line| (line.id, id))).collect();
    for element in inv.elements.iter().filter(|e| e.placed && matches!(e.category, OST_LINES | OST_SKETCH_LINES)) {
        let record = f.current.get(&element.id).filter(|r| r.category == element.category);
        let view_id = record.and_then(|r| r.owner_view);
        let kind = match (element.category, view_id, record) {
            (OST_SKETCH_LINES, _, _) => CurveKind::Sketch,
            (_, Some(_), _) => CurveKind::Detail,
            (_, None, Some(r)) if f.release <= 2023 && Some(r.class_tag) == f.tags.curve => CurveKind::Model,
            _ => CurveKind::Unknown,
        };
        let geometry = record.and_then(|r| {
            g.data.get(&r.id).and_then(|copies| crate::data::newest(copies, |bytes| curve(bytes, &r.bbox))).map(|(geometry, _)| geometry)
        });
        if element.category == OST_LINES {
            if let Some(shape) = &geometry {
                if kind == CurveKind::Model && project_in_plan(cx, f, element.id, shape) {
                    cx.note(
                        "line",
                        element.id,
                        "its source model curve is shown as an editable line in the plan at its elevation in the default style",
                    );
                } else {
                    cx.note("line", element.id, "its source curve and view id, where known, are kept in the project source data");
                }
            } else {
                cx.left_out("line", element.id, "no line or arc matches its source record");
            }
        }
        source.curves.insert(
            element.id,
            CurveRecord {
                kind,
                view_id,
                view_class: view_id.and_then(|id| g.source_classes.get(&id).cloned()),
                plane_id: record.and_then(|r| one_ref(&r.refs, |id| g.source_classes.get(&id).is_some_and(|s| s == "SketchPlane"))),
                owner_id: sketch_owners.get(&element.id).copied(),
                style_id: record.and_then(|r| one_ref(&r.refs, |id| g.source_classes.get(&id).is_some_and(|s| s == "GStyleElem"))),
                geometry,
            },
        );
    }
}

fn line_geometry(line: BoundedLine) -> CurveGeometry {
    CurveGeometry::Line { start: line.start().map(|v| v * FEET_TO_MM), end: line.end().map(|v| v * FEET_TO_MM) }
}

fn arc_geometry(arc: BoundedArc) -> CurveGeometry {
    CurveGeometry::Arc {
        centre: arc.centre.map(|v| v * FEET_TO_MM),
        radius: arc.radius * FEET_TO_MM,
        x_axis: arc.x_axis,
        y_axis: arc.y_axis,
        start_angle: arc.start_angle,
        end_angle: arc.end_angle,
    }
}

fn matches_box(bbox: &[f64; 6], points: impl IntoIterator<Item = [f64; 3]>) -> bool {
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in points {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(p[axis]);
            hi[axis] = hi[axis].max(p[axis]);
        }
    }
    (0..3).all(|axis| (lo[axis] - bbox[axis]).abs() <= BOX_TOLERANCE_FEET && (hi[axis] - bbox[axis + 3]).abs() <= BOX_TOLERANCE_FEET)
}

/// An arc's endpoints and exact extrema in XYZ, with no sampled envelope.
fn arc_matches_box(arc: BoundedArc, bbox: &[f64; 6]) -> bool {
    use std::f64::consts::{PI, TAU};
    let sweep = arc.end_angle - arc.start_angle;
    if !(0.0..=TAU).contains(&sweep) {
        return false;
    }
    let extrema = (0..3)
        .flat_map(|axis| {
            let angle = arc.y_axis[axis].atan2(arc.x_axis[axis]);
            [angle, angle + PI]
        })
        .map(|angle| (angle - arc.start_angle).rem_euclid(TAU))
        .filter(|angle| *angle <= sweep)
        .map(|delta| arc.point(arc.start_angle + delta));
    matches_box(bbox, [arc.point(arc.start_angle), arc.point(arc.end_angle)].into_iter().chain(extrema))
}

fn curve(bytes: &[u8], bbox: &[f64; 6]) -> Option<CurveGeometry> {
    let mut geometry = None;
    for at in memchr::memmem::find_iter(&bytes[..bytes.len().min(WINDOW)], &CURVE_TAG) {
        let line = line_at(bytes, at).filter(|line| matches_box(bbox, [line.start(), line.end()]));
        let arc = arc_values_at(bytes, at).filter(|arc| arc_matches_box(*arc, bbox));
        let candidate = match (line, arc) {
            (Some(line), None) => Some(line_geometry(line)),
            (None, Some(arc)) => Some(arc_geometry(arc)),
            (Some(_), Some(_)) => return None,
            (None, None) => continue,
        };
        if geometry.is_some() && geometry != candidate {
            return None;
        }
        geometry = candidate;
    }
    geometry
}

/// A horizontal model curve is editable in the plan at its exact project elevation. The original
/// XYZ curve remains in the source catalogue; a detail view is never inferred from its geometry.
fn project_in_plan(cx: &mut Import, f: &Facts, source_id: u32, geometry: &CurveGeometry) -> bool {
    let xy = |[x, y, _]: [f64; 3]| bimcraft_core::geom::P2(x, y);
    let (curve, elevation) = match *geometry {
        CurveGeometry::Line { start, end } if (start[2] - end[2]).abs() < 0.001 => (Curve::line(xy(start), xy(end)), start[2]),
        CurveGeometry::Arc { centre, radius, x_axis, y_axis, start_angle, end_angle }
            if x_axis[2].abs() < 1e-9 && y_axis[2].abs() < 1e-9 =>
        {
            let at = |a: f64| {
                let (s, c) = a.sin_cos();
                xy(std::array::from_fn(|i| centre[i] + radius * (c * x_axis[i] + s * y_axis[i])))
            };
            let sweep = end_angle - start_angle;
            let turn = x_axis[0] * y_axis[1] - x_axis[1] * y_axis[0];
            let curve = if (sweep - std::f64::consts::TAU).abs() < 1e-9 {
                Curve::Circle { centre: xy(centre), radius }
            } else {
                Curve::arc(at(start_angle), at(end_angle), sweep.to_degrees() * turn.signum())
            };
            (curve, centre[2])
        }
        _ => return false,
    };
    let mut matching = f.elevations.iter().filter(|(_, z)| (**z * FEET_TO_MM - elevation).abs() < 0.001);
    let Some((&level, _)) = matching.next().filter(|_| matching.next().is_none()) else { return false };
    let Some(&view) = cx.levels.get(&level) else { return false };
    let Some(style) = default_style(&cx.model.line_styles, cx.model.language) else { return false };
    let line =
        DetailLine { view, ceiling: false, curve, style: style.clone(), insulation: None, centre_mark: false, cloud: None, revision: None };
    if line.check("Revit model curve").is_err() {
        return false;
    }
    let id = cx.model.insert(Element::DetailLine(line));
    cx.made(id, source_id, format!("Line {source_id}"));
    true
}

/// Materialize a source group through BIMCraft's normal group command, after all members pass the
/// base model checks. A group whose full set of members is not editable still keeps its source structure.
pub(crate) fn install_groups(cx: &mut Import, facts: &Facts) {
    use serde_json::json;
    use std::sync::Arc;
    let Some(source) = &cx.model.revit_source else { return };
    if !facts.of_category(OST_GROUPS).any(|r| Some(r.class_tag) == facts.tags.group) {
        return;
    }
    let groups = source.groups.clone();
    let live: BTreeMap<u32, Vec<_>> =
        cx.source_ids.iter().filter(|(id, _)| cx.model.elements.contains_key(**id)).fold(BTreeMap::new(), |mut map, (&id, &source)| {
            map.entry(source).or_default().push(id);
            map
        });
    let mut session = Session::new();
    session.model = Arc::new(std::mem::replace(&mut cx.model, Model::new("")));
    let mut links = Vec::new();
    for record in facts.of_category(OST_GROUPS).filter(|r| Some(r.class_tag) == facts.tags.group) {
        let Some(group) = groups.get(&record.id) else {
            cx.left_out("model group", record.id, "it is a model group whose member list could not be verified");
            continue;
        };
        let ids = group
            .members
            .iter()
            .map(|member| match live.get(member).map(Vec::as_slice) {
                Some([id]) => Some(*id),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let result = if let Some(ids) = ids.filter(|ids| !ids.is_empty()) {
            let name = format!("Revit Group {}", record.id);
            session.execute("create_group", &json!({ "name": name, "ids": ids }))
        } else {
            Err("some members have no single editable BIMCraft element".into())
        };
        match result {
            Ok(value) => {
                if let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) {
                    links.push((id, record.id, group.type_id));
                }
            }
            Err(reason) => cx.note("model group", record.id, &format!("its source member list was retained: {reason}")),
        }
    }
    cx.model = Arc::unwrap_or_clone(session.model);
    for (id, element_id, type_id) in links {
        let level_id = facts.current.get(&element_id).and_then(|r| one_ref(&r.refs, |id| facts.elevations.contains_key(&id)));
        cx.made(id, element_id, format!("Model group {element_id}"));
        let guid = cx.model.guid(id);
        if let Some(source) = &mut cx.model.revit_source {
            source.elements.insert(
                guid,
                Object {
                    element_id,
                    category_id: OST_GROUPS,
                    category: Some("Model Groups".into()),
                    unique_id: None,
                    family_id: None,
                    family: None,
                    type_id,
                    type_name: None,
                    level_id,
                    host_id: None,
                    group_id: None,
                    instance_parameters: Vec::new(),
                    notes: Vec::new(),
                },
            );
        }
    }
}

/// A Revit 2013 data object begins with its ElementId, a checksum, its size,
/// and its class tag. Retain the classes that disambiguate source references.
pub(crate) fn legacy_classes(bytes: &[u8], schema: &crate::schema::Schema, declared: &[u32], out: &mut BTreeMap<u32, String>) {
    for class in schema
        .classes
        .iter()
        .filter(|class| matches!(class.name.as_str(), "Family" | "SketchPlane" | "GStyleElem" | "ElementGroupType" | "DBViewLegend"))
    {
        for tag in memchr::memmem::find_iter(bytes, &class.tag.to_le_bytes()) {
            let Some(start) = tag.checked_sub(12) else { continue };
            let Some(id) = u32_at(bytes, start).filter(|&id| crate::records::declared(declared, id)) else { continue };
            let Some(size) = u32_at(bytes, start + 8).map(|n| n as usize) else { continue };
            if (24..=bytes.len() - start).contains(&size) {
                out.entry(id).or_insert_with(|| class.name.clone());
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Storage {
    Number,
    Integer,
    Text,
    Reference,
}

const PARAMETER_SETS: [(&str, Storage); 4] = [
    ("ParamValueSetDouble", Storage::Number),
    ("ParamValueSetInt", Storage::Integer),
    ("ParamValueSetAString", Storage::Text),
    ("ParamValueSetElementId", Storage::Reference),
];

/// Read only lists inside the object whose ID and class match its CellList. This keeps
/// a family symbol's values apart from its instances and avoids neighbouring objects.
pub(crate) fn legacy_parameters(
    bytes: &[u8],
    schema: &crate::schema::Schema,
    tags: &crate::records::Tags,
    objects: &BTreeMap<u32, u16>,
    declared: &[u32],
    partition: u32,
    result: &mut crate::names::Latest<Vec<Parameter>>,
) {
    if objects.is_empty() {
        return;
    }
    let header = tags.data_header();
    let sets: Vec<_> = PARAMETER_SETS.iter().filter_map(|&(name, kind)| Some((schema.tag(name)?, kind))).collect();
    if sets.is_empty() {
        return;
    }
    for hit in memchr::memmem::find_iter(bytes, &header) {
        let Some(id) = u32_at(bytes, hit + header.len()) else { continue };
        let Some(&class) = objects.get(&id) else { continue };
        let lower = hit.saturating_sub(WINDOW);
        let object = memchr::memmem::rfind_iter(&bytes[lower..hit], &id.to_le_bytes()).find_map(|offset| {
            let at = lower + offset;
            let size = u32_at(bytes, at + 8)? as usize;
            if crate::records::u16_at(bytes, at + 12) != Some(class) || !(hit - at + header.len()..=bytes.len() - at).contains(&size) {
                return None;
            }
            bytes.get(at + 14..hit)
        });
        if let Some(object) = object {
            result.offer(id, partition, parameter_lists(object, &sets, declared));
        }
    }
}

fn parameter_lists(bytes: &[u8], sets: &[(u16, Storage)], declared: &[u32]) -> Vec<Parameter> {
    let mut result = BTreeMap::new();
    for &(tag, storage) in sets {
        let [lo, hi] = tag.to_le_bytes();
        let marker = [0xff, 0xff, 0xff, 0xff, lo, hi];
        let mut lists =
            memchr::memmem::find_iter(bytes, &marker).filter_map(|at| parameter_list(bytes, at + marker.len(), storage, declared));
        let Some(list) = lists.next() else { continue };
        if lists.next().is_none() {
            for parameter in list {
                if let std::collections::btree_map::Entry::Vacant(entry) = result.entry(parameter.key) {
                    entry.insert(Some(parameter));
                } else {
                    result.insert(parameter.key, None);
                }
            }
        }
    }
    result.into_values().flatten().collect()
}

fn parameter_list(bytes: &[u8], at: usize, storage: Storage, declared: &[u32]) -> Option<Vec<Parameter>> {
    let size = u32_at(bytes, at).map(|v| v as usize).filter(|&n| n <= 1024)?;
    let mut at = at + 4;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let signed = |p| u32_at(bytes, p).map(|n| i64::from(n as i32));
    for _ in 0..size {
        let key = signed(at + if matches!(storage, Storage::Number) { 8 } else { 0 })?;
        let known =
            (-2_000_000..=-1_000_000).contains(&key) || u32::try_from(key).ok().is_some_and(|id| crate::records::declared(declared, id));
        if !known || !seen.insert(key) {
            return None;
        }
        let (value, next) = match storage {
            Storage::Number => (ParameterValue::Number(crate::records::f64_at(bytes, at).filter(|v| v.is_finite())?), at + 12),
            Storage::Integer => (ParameterValue::Integer(signed(at + 4)?), at + 8),
            Storage::Text => {
                let (text, next) = crate::data::counted(bytes, at + 4, 1024)?;
                (ParameterValue::Text(text), next)
            }
            Storage::Reference => (ParameterValue::ElementId(signed(at + 4)?), at + 8),
        };
        // Units belong to the definition, separate from the storage type. These built-in lengths
        // use Revit's internal feet (Autodesk BuiltInParameter/parameter definition documentation).
        let unit = match (&value, key) {
            (ParameterValue::Number(_), -1_001_105 | -1_001_109 | -1_001_300 | -1_001_301 | -1_004_500) => Some("ft".to_owned()),
            _ => None,
        };
        out.push(Parameter { key, value, unit });
        at = next;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use std::f64::consts::FRAC_PI_2;

    fn boxed_curve(values: &[f64]) -> Vec<u8> {
        CURVE_TAG.into_iter().chain(values.iter().flat_map(|x| x.to_le_bytes())).collect()
    }

    #[test]
    fn source_curves_keep_xyz_and_use_analytic_arc_bounds() {
        let line = boxed_curve(&[0.0, 5.0, 1.0, 3.0, 7.0, 0.6, 0.8, 0.0]);
        let bounds = [1.0, 3.0, 7.0, 4.0, 7.0, 7.0];
        let Some(CurveGeometry::Line { start, end }) = curve(&line, &bounds) else { panic!("no source line") };
        assert_eq!(start, [1.0, 3.0, 7.0].map(|v| v * FEET_TO_MM));
        assert_eq!(end, [4.0, 7.0, 7.0].map(|v| v * FEET_TO_MM));
        assert!(curve(&line, &[1.0, 3.0, 0.0, 4.0, 7.0, 0.0]).is_none());

        let arc = boxed_curve(&[-FRAC_PI_2, FRAC_PI_2, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 4.0, 8.0, 5.0, 12.0]);
        let Some(CurveGeometry::Arc { centre, radius, x_axis, y_axis, start_angle, end_angle }) =
            curve(&arc, &[8.0, 5.0, 8.0, 12.0, 5.0, 16.0])
        else {
            panic!("no source arc");
        };
        assert_eq!(centre, [8.0, 5.0, 12.0].map(|v| v * FEET_TO_MM));
        assert_eq!(radius, 4.0 * FEET_TO_MM);
        assert_eq!(x_axis, [1.0, 0.0, 0.0]);
        assert_eq!(y_axis, [0.0, 0.0, 1.0]);
        assert_eq!((start_angle, end_angle), (-FRAC_PI_2, FRAC_PI_2));
    }

    #[test]
    fn source_group_member_vectors_must_be_unambiguous_and_reciprocal() {
        let bytes = |words: &[u32]| words.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
        let declarations = BTreeSet::from([5, 6, 7]);
        assert_eq!(group_members(&bytes(&[2, 5, 6, 0, 77]), &declarations), Some(vec![5, 6]));
        assert_eq!(group_members(&bytes(&[2, 5, 8, 0, 77]), &declarations), None);
        assert_eq!(group_members(&bytes(&[1, 5, 0, 1, 6, 0, 77]), &declarations), None);
    }

    #[test]
    fn parameter_list_preserves_keys_storage_and_boundaries() {
        let mut bytes = 1u32.to_le_bytes().to_vec();
        bytes.extend(2.5f64.to_le_bytes());
        bytes.extend((-1_001_105i32).to_le_bytes());
        let Some(value) = parameter_list(&bytes, 0, Storage::Number, &[]) else { panic!("no parameter") };
        assert_eq!(value, vec![Parameter { key: -1_001_105, value: ParameterValue::Number(2.5), unit: Some("ft".into()) }]);
        assert!(parameter_list(&bytes[..bytes.len() - 1], 0, Storage::Number, &[]).is_none());
        let ints = [1i32, 132, -1].into_iter().flat_map(i32::to_le_bytes).collect::<Vec<_>>();
        assert_eq!(parameter_list(&ints, 0, Storage::Reference, &[132]).unwrap()[0].value, ParameterValue::ElementId(-1));
        assert!(parameter_list(&ints, 0, Storage::Reference, &[]).is_none());
    }
}
