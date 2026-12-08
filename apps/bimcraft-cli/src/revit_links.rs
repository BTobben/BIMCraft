//! Transfer verified Revit link instances to BIMCraft's external model references.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bimcraft_core::engine::Session;
use bimcraft_core::geom::P2;
use bimcraft_core::model::{Element, MAX_COORD};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::revit_drawings::name;
use crate::revit_reference::id;
use crate::revit_sheets::{read, source_object};

pub fn attach(session: &mut Session, path: &str) -> Result<Value, String> {
    let data: Value = serde_json::from_slice(&read(Path::new(path))?).map_err(|why| format!("{path}: {why}"))?;
    apply(session, &data)
}

fn apply(session: &mut Session, data: &Value) -> Result<Value, String> {
    let mut source = session.model.revit_source.as_deref().ok_or("open a project with Revit source data first")?.clone();
    if !matches_revision(source.document.sha256.as_deref(), data["sourceSha256"].as_str()) {
        return Err("the Revit links belong to a different host revision".into());
    }
    let types = data["types"].as_array().ok_or("missing Revit link types")?;
    let by_type: BTreeMap<u32, &Value> = types.iter().filter_map(|ty| Some((id(&ty["id"])?, ty))).collect();
    let instances = data["instances"].as_array().ok_or("missing Revit link instances")?;
    let bindings = data["targetModels"].as_object().ok_or("missing explicit BIMCraft model bindings in targetModels")?;
    let mut existing: BTreeSet<u32> = source
        .elements
        .iter()
        .filter_map(|(guid, o)| matches!(session.model.elements.get(*guid), Some(Element::Link(_))).then_some(o.element_id))
        .collect();
    let mut candidate = Session::new();
    candidate.path = session.path.clone();
    candidate.model = session.model.clone();
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut unbound = BTreeMap::new();
    for instance in instances {
        let Some(instance_id) = id(&instance["id"]) else { return Err("invalid Revit link instance identity".into()) };
        let Some(type_id) = id(&instance["type"]) else { return Err("invalid Revit link type identity".into()) };
        if existing.contains(&instance_id) {
            continue;
        }
        let ty = by_type.get(&type_id).ok_or_else(|| format!("Revit link {instance_id} has unknown type {type_id}"))?;
        let label = name(&ty["name"]).ok_or_else(|| format!("Revit link type {type_id} has no name"))?;
        let Some(binding) = bindings.get(&type_id.to_string()) else {
            unbound.entry((type_id, label)).or_insert_with(BTreeSet::new).insert(instance_id);
            continue;
        };
        let before = candidate.model.clone();
        match place(&mut candidate, instance, ty, binding, &label, instance_id, type_id) {
            Ok((guid, identity, report)) => {
                source.elements.insert(guid, identity);
                existing.insert(instance_id);
                added.push(report);
            }
            Err(error) => {
                candidate.model = before;
                skipped.push(json!({"id":instance_id,"name":label,"reason":error}));
            }
        }
    }
    candidate.model_mut().revit_source = Some(source.into());
    candidate.model.check()?;
    session.model = candidate.model;
    let unbound: Vec<_> =
        unbound.into_iter().map(|((id, name), instances)| json!({"type_id":id,"name":name,"instance_ids":instances})).collect();
    Ok(json!({"revit_links":added,"skipped_revit_links":skipped,"unbound_revit_link_types":unbound}))
}

fn matches_revision(actual: Option<&str>, expected: Option<&str>) -> bool {
    actual.zip(expected).is_some_and(|(a, b)| b.len() == 64 && b.bytes().all(|c| c.is_ascii_hexdigit()) && a.eq_ignore_ascii_case(b))
}

#[derive(Deserialize)]
struct Transform {
    origin: [f64; 3],
    x: [f64; 3],
    y: [f64; 3],
    z: [f64; 3],
}

impl Transform {
    fn upright(&self) -> Result<(P2, f64, f64), String> {
        let [cos, sin, _] = self.x;
        let close = |a: [f64; 3], b: [f64; 3]| a.into_iter().zip(b).all(|(a, b)| (a - b).abs() <= 1e-8);
        if !close(self.x, [cos, sin, 0.0])
            || !close(self.y, [-sin, cos, 0.0])
            || !close(self.z, [0.0, 0.0, 1.0])
            || (cos.hypot(sin) - 1.0).abs() > 1e-8
        {
            return Err("Revit link is scaled, mirrored or tilted".into());
        }
        let [x, y, z] = self.origin;
        if self.origin.iter().any(|value| !value.is_finite() || value.abs() > MAX_COORD) {
            return Err("Revit link origin is outside BIMCraft's coordinate range".into());
        }
        Ok((P2(x, y), sin.atan2(cos).to_degrees(), z))
    }
}

fn place(
    candidate: &mut Session,
    instance: &Value,
    ty: &Value,
    binding: &Value,
    label: &str,
    instance_id: u32,
    type_id: u32,
) -> Result<(bimcraft_core::model::Guid, bimcraft_core::revit_source::Object, Value), String> {
    if ty["nested"] != false {
        return Err("only top-level Revit links have a direct BIMCraft placement".into());
    }
    let path = binding["path"].as_str().ok_or("linked BIMCraft path is missing")?;
    if !Path::new(path).extension().and_then(|v| v.to_str()).is_some_and(|v| v.eq_ignore_ascii_case("bimc")) {
        return Err("the link target must be an imported .bimc model".into());
    }
    let transform: Transform = serde_json::from_value(instance["transform"].clone()).map_err(|_| "invalid Revit link transform")?;
    let (at, angle, raised) = transform.upright()?;
    let mut identity = source_object(instance, instance_id, -2_001_352, "RVT Links")?;
    identity.type_id = Some(type_id);
    identity.type_name = Some(label.into());
    let unique_name = format!("{label} [{instance_id}]");
    let report = candidate.execute("link", &json!({"path":path,"name":unique_name,"at":at,"angle":angle,"reuse_loaded":true}))?;
    let object_id = report["id"].as_u64().ok_or("BIMCraft did not create a link")?;
    let actual = candidate.model.loaded.get(path).and_then(|m| m.revit_source.as_deref()).and_then(|r| r.document.sha256.as_deref());
    if !matches_revision(actual, binding["sourceSha256"].as_str()) {
        return Err("the linked BIMCraft model does not match the bound Revit revision".into());
    }
    let guid = candidate.model.guid(object_id);
    let Some(Element::Link(link)) = candidate.model_mut().elements.get_mut(object_id) else {
        return Err("BIMCraft link became unavailable".into());
    };
    link.raised = raised;
    candidate.model.check()?;
    Ok((
        guid,
        identity,
        json!({"source_id":instance_id,"type_id":type_id,"name":unique_name,"path":path,"at":at,"angle":angle,
        "raised":raised,"elements":report["elements"]}),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn revit_link_rotation_preserves_xy_and_z_and_rejects_mirroring() {
        let mut t = Transform { origin: [111.0, -222.0, 333.0], x: [0.0, 1.0, 0.0], y: [-1.0, 0.0, 0.0], z: [0.0, 0.0, 1.0] };
        assert_eq!(t.upright().unwrap(), (P2(111.0, -222.0), 90.0, 333.0));
        t.y = [1.0, 0.0, 0.0];
        assert!(t.upright().is_err());
    }

    #[test]
    fn revit_link_checks_both_revisions_and_keeps_the_placed_instance_on_retry() {
        use bimcraft_core::revit_source::RevitSource;

        let host_hash = "ab".repeat(32);
        let target_hash = "cd".repeat(32);
        let mut host = Session::new();
        let mut host_source = RevitSource::default();
        host_source.document.sha256 = Some(host_hash.clone());
        host.model_mut().revit_source = Some(host_source.into());
        let mut target = Session::new();
        let mut target_source = RevitSource::default();
        target_source.document.sha256 = Some(target_hash.clone());
        target.model_mut().revit_source = Some(target_source.into());
        let path = std::env::temp_dir().join(format!("bimcraft-revit-link-{}.bimc", std::process::id()));
        target.execute("save", &json!({"path":path})).unwrap();
        let mut data = json!({
            "sourceSha256":"00".repeat(32),
            "types":[{"id":11,"name":"Target.rvt","nested":false},{"id":13,"name":"Unbound.rvt","nested":false}],
            "instances":[{"id":12,"type":11,"uid":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-0000000c",
                "transform":{"origin":[111,222,333],"x":[1,0,0],"y":[0,1,0],"z":[0,0,1]}},
                {"id":15,"type":13},{"id":14,"type":13}],
            "targetModels":{"11":{"path":path,"sourceSha256":"00".repeat(32)}}
        });
        assert!(apply(&mut host, &data).is_err());
        data["sourceSha256"] = json!(host_hash);
        assert_eq!(apply(&mut host, &data).unwrap()["skipped_revit_links"].as_array().unwrap().len(), 1);
        assert!(host.model.rare("link").is_empty());
        assert!(host.model.loaded.is_empty());
        data["targetModels"]["11"]["sourceSha256"] = json!(target_hash);
        let imported = apply(&mut host, &data).unwrap();
        assert_eq!(imported["revit_links"].as_array().unwrap().len(), 1);
        assert_eq!(imported["unbound_revit_link_types"][0]["instance_ids"], json!([14, 15]));
        assert!(apply(&mut host, &data).unwrap()["revit_links"].as_array().unwrap().is_empty());
        let id = host.model.rare("link")[0];
        let Some(Element::Link(link)) = host.model.elements.get(id) else { panic!("missing BIMCraft link") };
        assert_eq!((link.at, link.raised), (P2(111.0, 222.0), 333.0));
        let origin = host.model.revit_source_of(id).unwrap();
        assert_eq!((origin.element_id, origin.type_id), (12, Some(11)));
        let _ = std::fs::remove_file(path);
    }
}
