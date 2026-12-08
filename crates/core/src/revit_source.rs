//! Original Revit data kept alongside the editable BIMCraft elements. The BIMCraft GUID is the join key.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::Guid;
use crate::model::{Id, Model};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevitSource {
    pub document: Document,
    pub elements: BTreeMap<Guid, Object>,
    /// Source curves whose geometry and context are independent of BIMCraft's drawing representation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub curves: BTreeMap<u32, CurveRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<u32, Group>,
    /// Type parameters are stored once, under their source type's ElementId.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub type_parameters: BTreeMap<u32, Vec<Parameter>>,
    /// Values and definitions obtained from a Revit API export for this exact source revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_reference: Option<ApiReference>,
    /// Native sheets presenting editable vectors from source Revit legends, by Revit view ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub legend_sheets: BTreeMap<u32, LegendSheet>,
    /// Scheduling definitions, remaining views and original family formulas from the Revit project API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_semantics: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegendSheet {
    pub sheet: Guid,
    /// Lower-left corner of the native sheet in the source sketch plane's XY coordinates, in millimetres.
    pub origin_mm: [f64; 2],
    /// Revit's measured image and sheet placement metadata. Original bitmap data is stored once in the model's pictures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<serde_json::Value>,
}

/// API records retain the Revit definition, raw value and display unit together, including fields added by Revit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiReference {
    pub document: serde_json::Value,
    pub elements: BTreeMap<u32, serde_json::Value>,
    pub types: BTreeMap<u32, serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub name: String,
    pub release: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guid: Option<Guid>,
    /// The exact imported revision, also the fallback document identity when a document GUID is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Object {
    pub element_id: u32,
    pub category_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_parameters: Vec<Parameter>,
    /// Import notes about this object, including every geometry substitute the importer reported.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub key: i64,
    pub value: ParameterValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "datatype", content = "value")]
pub enum ParameterValue {
    Text(String),
    Integer(i64),
    Number(f64),
    ElementId(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurveKind {
    Model,
    Detail,
    Sketch,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurveRecord {
    pub kind: CurveKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<CurveGeometry>,
}

/// Project-space points and radii in millimetres, arc parameters in radians.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum CurveGeometry {
    Line { start: [f64; 3], end: [f64; 3] },
    Arc { centre: [f64; 3], radius: f64, x_axis: [f64; 3], y_axis: [f64; 3], start_angle: f64, end_angle: f64 },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_id: Option<u32>,
    pub members: Vec<u32>,
}

impl Model {
    /// Formula definitions for the source family type associated with an imported object.
    pub fn revit_formulas(&self, object: &Object) -> Option<&[serde_json::Value]> {
        let id = object.type_id?;
        let families = self.revit_source.as_ref()?.project_semantics.as_ref()?["families"].as_array()?;
        let family = families.iter().find(|f| f["types"].as_array().is_some_and(|types| types.iter().any(|ty| ty["id"] == id)))?;
        family["formulas"].as_array().map(Vec::as_slice)
    }

    /// An imported paper-space legend is a reusable view of its own.
    pub fn is_revit_legend(&self, id: impl crate::model::Key) -> bool {
        let Some(guid) = self.elements.guid(id) else { return false };
        self.sheet(guid).is_some()
            && self.revit_source.as_ref().is_some_and(|source| {
                source.legend_sheets.values().any(|page| {
                    page.sheet == guid
                        && page
                            .layout
                            .as_ref()
                            .is_some_and(|layout| layout["reference"]["scale"].is_number() && layout["reference"]["notes"].is_array())
                })
            })
    }

    /// The original Revit record for a live element, including after a BIMCraft edit.
    pub fn revit_source_of(&self, id: Id) -> Option<&Object> {
        let guid = self.elements.guid(id)?;
        self.revit_source.as_ref()?.elements.get(&guid)
    }
}
