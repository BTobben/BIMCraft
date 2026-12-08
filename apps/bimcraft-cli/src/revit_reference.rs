//! Attach data read by Revit itself to the original snapshot kept by BIMCraft.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::Arc;

use bimcraft_core::engine::Session;
use bimcraft_core::ids::Guid;
use bimcraft_core::revit_source::{ApiReference, CurveRecord, RevitSource};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_EXPORT: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct Export {
    document: Value,
    elements: BTreeMap<u32, Value>,
    types: BTreeMap<u32, Value>,
}

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let source = session.model.revit_source.as_deref().ok_or("open a project with Revit source data first")?;
    let error = |e| format!("{path}: {e}");
    let file = std::fs::File::open(path).map_err(error)?;
    let mut bytes = Vec::new();
    file.take(MAX_EXPORT + 1).read_to_end(&mut bytes).map_err(error)?;
    if bytes.len() as u64 > MAX_EXPORT {
        return Err(format!("{path}: the Revit reference is larger than 64 MiB"));
    }
    let export = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).map_err(|e| format!("{path}: {e}"))?;
    let (source, report) = merge(source, export).map_err(|e| format!("{path}: {e}"))?;
    Arc::make_mut(&mut session.model).revit_source = Some(source.into());
    Ok(report)
}

pub(super) fn id(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0)
}

pub(super) fn unique_id(value: &Value, element_id: u32) -> Option<&str> {
    let raw = value.as_str()?;
    let (episode, key) = raw.rsplit_once('-')?;
    (episode.len() == 36
        && Guid::parse(episode).is_some_and(|g| !g.is_nil())
        && key.len() == 8
        && u32::from_str_radix(key, 16).ok() == Some(element_id))
    .then_some(raw)
}

fn merge(source: &RevitSource, export: Export) -> Result<(RevitSource, Value), String> {
    let actual = export.document["sourceSha256"].as_str().ok_or("the Revit reference has no source SHA-256")?;
    let expected = source.document.sha256.as_deref().ok_or("this project has no source SHA-256")?;
    if actual.len() != 64 || !actual.bytes().all(|b| b.is_ascii_hexdigit()) || !actual.eq_ignore_ascii_case(expected) {
        return Err("the Revit reference belongs to a different source revision".into());
    }
    if export.document["upgradedFromRelease"].as_u64() != Some(u64::from(source.document.release)) {
        return Err("the reference's original Revit release does not match the project".into());
    }

    let wanted: BTreeSet<_> = source
        .elements
        .values()
        .map(|object| object.element_id)
        .chain(source.curves.keys().copied())
        .chain(source.groups.keys().copied())
        .collect();
    let mut uids = BTreeSet::new();
    let mut linked = BTreeMap::new();
    let mut type_ids = BTreeSet::new();
    for (element_id, record) in export.elements {
        if !wanted.contains(&element_id) {
            continue;
        }
        let uid = unique_id(&record["uniqueId"], element_id)
            .filter(|_| id(&record["elementId"]) == Some(element_id))
            .ok_or_else(|| format!("Revit reference element {element_id} has an inconsistent ID or UniqueId"))?;
        if !uids.insert(uid.to_ascii_lowercase()) {
            return Err(format!("duplicate UniqueId for Revit reference element {element_id}"));
        }
        if let Some(t) = id(&record["typeId"]) {
            type_ids.insert(t);
        }
        linked.insert(element_id, record);
    }
    if linked.is_empty() {
        return Err("the Revit reference has no elements in this project".into());
    }
    let mut types = BTreeMap::new();
    for (type_id, record) in export.types {
        if !type_ids.contains(&type_id) {
            continue;
        }
        if id(&record["type"]["id"]) != Some(type_id) {
            return Err(format!("Revit reference type {type_id} has an inconsistent ID"));
        }
        types.insert(type_id, record);
    }

    let mut updated = source.clone();
    let mut unique_ids_added = 0;
    for object in updated.elements.values_mut() {
        let Some(reference) = linked.get(&object.element_id) else { continue };
        let Some(uid) = reference["uniqueId"].as_str() else { continue };
        if let Some(prior) = &object.unique_id {
            if !prior.eq_ignore_ascii_case(uid) {
                return Err(format!("Revit element {} has a different UniqueId in the project", object.element_id));
            }
        } else {
            object.unique_id = Some(uid.to_owned());
            unique_ids_added += 1;
        }
    }

    let mut curve_styles_added = 0;
    for (&element_id, curve) in &mut updated.curves {
        if curve.style_id.is_none()
            && let Some(record) = linked.get(&element_id)
            && let Some(style) = corroborated_style(curve, &record["curve"])
        {
            curve.style_id = Some(style);
            curve_styles_added += 1;
        }
    }
    let report = json!({
        "reference_elements": linked.len(), "reference_types": types.len(),
        "unique_ids_added": unique_ids_added, "curve_styles_added": curve_styles_added,
        "source_records_without_reference": wanted.len() - linked.len(),
    });
    updated.api_reference = Some(ApiReference { document: export.document, elements: linked, types });
    Ok((updated, report))
}

fn corroborated_style(curve: &CurveRecord, reference: &Value) -> Option<u32> {
    crate::revit_drawings::verified_geometry(curve, reference)?;
    id(&reference["style"]["id"])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use bimcraft_core::revit_source::{CurveGeometry, CurveKind, Document};

    fn sample() -> (RevitSource, Value) {
        let hash = "a".repeat(64);
        let source = RevitSource {
            document: Document { name: "test".into(), release: 2013, sha256: Some(hash.clone()), guid: None },
            curves: [(
                20,
                CurveRecord {
                    kind: CurveKind::Detail,
                    view_id: Some(5),
                    view_class: None,
                    plane_id: Some(6),
                    owner_id: None,
                    style_id: None,
                    geometry: Some(CurveGeometry::Line { start: [0.0, 0.0, 0.0], end: [30.0, 0.0, 0.0] }),
                },
            )]
            .into_iter()
            .collect(),
            ..RevitSource::default()
        };
        let export = json!({
            "document": {"sourceSha256": hash, "upgradedFromRelease": 2013},
            "elements": {"20":{
                "elementId": 20, "uniqueId":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-00000014",
                "typeId":7, "parameters":[{"id":-1001301,"storage":"Double","unit":"millimetres","raw":2}],
                "curve":{"ownerView":{"id":5}, "sketchPlane":{"id":6}, "style":{"id":8},
                         "geometry":{"kind":"Line", "startMm":[30,0,0],"endMm":[0,0,0]}}
            }},
            "types":{"7":{"type":{"id":7},"parameters":[{"id":-1001300,"storage":"Double","unit":"millimetres","raw":3}]}}
        });
        (source, export)
    }

    #[test]
    fn matches_a_reference_and_persists_units_and_style_on_reopen() {
        let (source, export) = sample();
        let (updated, report) = merge(&source, serde_json::from_value(export.clone()).unwrap()).unwrap();
        assert_eq!(report["curve_styles_added"], 1);
        assert_eq!(updated.curves[&20].style_id, Some(8));
        assert_eq!(updated.curves[&20].geometry, source.curves[&20].geometry);
        let old_model = bimcraft_core::model::Model::new("reference test");
        let mut model = old_model;
        model.revit_source = Some(updated.clone().into());
        let again = bimcraft_core::model::Model::from_json(&serde_json::to_string(&model).unwrap()).unwrap();
        let api = again.revit_source.as_deref().unwrap().api_reference.as_ref().unwrap();
        assert_eq!(api.elements[&20]["parameters"][0]["unit"], "millimetres");
        assert_eq!(api.types[&7]["parameters"][0]["raw"], 3);
        let (again, _) = merge(&updated, serde_json::from_value(export).unwrap()).unwrap();
        assert_eq!(again, updated);
    }

    #[test]
    fn rejects_wrong_revisions_and_reused_ids_and_does_not_guess_styles() {
        let (source, export) = sample();
        let mut bad = export.clone();
        bad["document"]["sourceSha256"] = json!("b".repeat(64));
        assert!(merge(&source, serde_json::from_value(bad).unwrap()).is_err());
        let mut bad = export.clone();
        bad["elements"]["20"]["uniqueId"] = json!("ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-00000015");
        assert!(merge(&source, serde_json::from_value(bad).unwrap()).is_err());
        let mut bad = export;
        bad["elements"]["20"]["curve"]["geometry"]["startMm"][0] = json!(31.0);
        let (updated, _) = merge(&source, serde_json::from_value(bad).unwrap()).unwrap();
        assert!(updated.curves[&20].style_id.is_none());
        assert_eq!(updated.curves[&20].geometry, source.curves[&20].geometry);
    }
}
