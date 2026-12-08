//! Evaluate retained numeric Revit family formulas against explicitly supplied parameter values.
use std::collections::{BTreeMap, BTreeSet};

use bimcraft_core::family::{MAX_CHAIN, MAX_FORMULA, eval, names};
use bimcraft_core::model::Model;
use serde_json::{Map, Value, json};

pub fn evaluate(model: &Model, type_id: u32, inputs: &BTreeMap<String, f64>) -> Result<Value, String> {
    let data = model
        .revit_source
        .as_ref()
        .and_then(|source| source.project_semantics.as_ref())
        .ok_or("this project has no Revit family formula export")?;
    let family = data["families"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["types"].as_array().is_some_and(|types| types.iter().any(|ty| ty["id"].as_u64() == Some(u64::from(type_id)))))
        .ok_or_else(|| format!("Revit type {type_id} has no exported family definition"))?;
    let mut formulas = BTreeMap::new();
    for spec in family["formulas"].as_array().into_iter().flatten() {
        let name = spec["name"].as_str().filter(|name| !name.is_empty()).ok_or("a Revit formula has no parameter name")?;
        if formulas.insert(name, spec).is_some() {
            return Err(format!("the Revit family has multiple formulas for `{name}`"));
        }
    }
    let mut evaluation = Evaluation { formulas: &formulas, inputs, active: BTreeSet::new(), numbers: BTreeMap::new() };
    let mut results = Map::new();
    for (&name, spec) in &formulas {
        let mut row = json!({"formula":spec["formula"],"source_spec":spec["spec"],"instance":spec["instance"]});
        if let Ok(unit) = unit(spec) {
            row["unit"] = json!(unit);
        }
        if let Ok(dependencies) = expression(spec).and_then(names) {
            row["parameters"] = json!(dependencies);
        }
        match evaluation.value(name) {
            Ok(value) => row["value"] = json!(value),
            Err(error) => row["error"] = json!(error),
        }
        results.insert(name.into(), row);
    }
    Ok(json!({"family":family["name"],"source_type_id":type_id,"formulas":results}))
}

fn unit(spec: &Value) -> Result<&'static str, String> {
    let spec = spec["spec"].as_str().unwrap_or_default();
    match spec.split_once('-').map(|(id, _)| id) {
        Some("autodesk.spec.aec:length") => Ok("mm"),
        Some("autodesk.spec.aec:angle") => Ok("deg"),
        Some("autodesk.spec.aec:number") => Ok("number"),
        _ => Err(format!("formula result spec `{spec}` is not supported")),
    }
}

fn expression(spec: &Value) -> Result<&str, String> {
    let text = spec["formula"].as_str().ok_or("missing formula expression")?;
    if text.chars().take(MAX_FORMULA + 1).count() > MAX_FORMULA {
        return Err(format!("formula exceeds {MAX_FORMULA} characters"));
    }
    Ok(text)
}

struct Evaluation<'a> {
    formulas: &'a BTreeMap<&'a str, &'a Value>,
    inputs: &'a BTreeMap<String, f64>,
    active: BTreeSet<&'a str>,
    numbers: BTreeMap<&'a str, f64>,
}

impl Evaluation<'_> {
    fn value(&mut self, parameter: &str) -> Result<f64, String> {
        if let Some(&known) = self.numbers.get(parameter) {
            return Ok(known);
        }
        let Some((&name, &spec)) = self.formulas.get_key_value(parameter) else {
            return self.inputs.get(parameter).copied().ok_or_else(|| format!("missing input `{parameter}`"));
        };
        if self.active.len() >= MAX_CHAIN {
            return Err(format!("more than {MAX_CHAIN} formulas in a dependency chain"));
        }
        if !self.active.insert(name) {
            return Err(format!("formula dependency cycle at `{name}`"));
        }
        let result = unit(spec).and_then(|_| expression(spec)).and_then(|text| eval(text, &mut |dependency| self.value(dependency)));
        self.active.remove(name);
        if let Ok(value) = result {
            self.numbers.insert(name, value);
        }
        result
    }
}
