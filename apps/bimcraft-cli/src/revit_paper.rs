//! Native title block templates and reusable detail items assembled from measured Revit paper graphics.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bimcraft_core::curves::Curve;
use bimcraft_core::fills::{FilledRegion, FilledRegionType, SOLID_FILL};
use bimcraft_core::geom::P2;
use bimcraft_core::groups::{self, DetailGroup, GroupType, Member};
use bimcraft_core::ids::Guid;
use bimcraft_core::lines::{DetailLine, LineStyle, default_style};
use bimcraft_core::model::{Element, Id, Model, paper};
use bimcraft_core::pen::Pen;
use bimcraft_core::sketch::SketchLine;
use bimcraft_core::titleblock::{Field, Fill, Logo, Stroke, Text, TitleBlock};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::revit_drawings::name;
use crate::revit_reference::id;
use crate::revit_sheets::picture;

#[derive(Deserialize)]
struct Line {
    points: Vec<P2>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    color: Option<[u8; 3]>,
}

fn items<T: DeserializeOwned>(v: &Value, key: &str) -> Result<Vec<T>, String> {
    if v[key].is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(v[key].clone()).map_err(|why| format!("Revit paper {key}: {why}"))
}

fn source_xy(v: &Value) -> Option<P2> {
    let a = v.as_array()?;
    Some(P2(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

pub fn title(model: &mut Model, sheet: Guid, source: &Value, origin: P2, folder: &Path) -> Result<bool, String> {
    let graphics = &source["paperGraphics"];
    if !graphics.is_object() {
        return Ok(false);
    }
    let sh = model.sheet(sheet).ok_or("missing Revit sheet")?;
    let size = paper(&sh.size).ok_or("invalid Revit paper size")?;
    let margins = model.standard().sheet_margins(&sh.size);
    let width = size.0.min(bimcraft_core::titleblock::MAX_SIZE);
    let anchor = origin + P2(size.0 - margins.right - width, margins.bottom);
    let mut template = TitleBlock {
        width,
        height: size.1.min(bimcraft_core::titleblock::MAX_SIZE),
        template_border: true,
        lines: Vec::new(),
        fills: Vec::new(),
        texts: Vec::new(),
        fields: Vec::new(),
        logos: Vec::new(),
        ..TitleBlock::default()
    };
    for line in items::<Line>(graphics, "lines")? {
        template.lines.push(Stroke {
            points: line.points.into_iter().map(|p| p - anchor).collect(),
            closed: line.closed,
            pen: Pen::nearest(line.width),
            color: line.color,
        });
    }
    for mut fill in items::<Fill>(graphics, "fills")? {
        for p in fill.rings.iter_mut().flatten() {
            *p = *p - anchor;
        }
        template.fills.push(fill);
    }
    let mut fields = BTreeMap::new();
    let labels = source["labelValues"].as_object();
    for mut text in items::<Text>(graphics, "texts")? {
        text.at = text.at - anchor;
        if text.text == sh.number {
            text.text = "{SHEET_NUMBER}".into();
        } else if text.text.eq_ignore_ascii_case(&sh.name) {
            text.text = "{SHEET_NAME}".into();
        } else if let Some((label, value)) = labels.into_iter().flatten().find_map(|(label, value)| {
            let value = value.as_str()?;
            (value.chars().count() > 1 && value.eq_ignore_ascii_case(&text.text)).then_some((label, value))
        }) {
            let n = template.fields.len() + 1;
            let key = template.fields.iter().find(|f| f.label == *label).map(|f| f.key.clone()).unwrap_or_else(|| {
                let key = format!("REVIT_{n}");
                template.fields.push(Field { key: key.clone(), label: label.clone(), scope: Default::default(), default: String::new() });
                key
            });
            fields.insert(key.clone(), value.to_owned());
            text.text = format!("{{{key}}}");
        }
        template.texts.push(text);
    }
    let sh_id = id(&source["id"]).ok_or("invalid Revit sheet id")?;
    for (index, logo) in items::<Value>(graphics, "logos")?.into_iter().enumerate() {
        let [lo, hi]: [P2; 2] = serde_json::from_value(logo["bounds"].clone()).map_err(|_| "invalid Revit logo outline")?;
        if let Some(key) = picture(model, &logo["file"], &format!("{sh_id}-logo-{index}"), folder)? {
            template.logos.push(Logo { image: key, at: lo - anchor, width: hi.0 - lo.0, height: hi.1 - lo.1 });
        }
    }
    let family = source["titleBlocks"].as_array().and_then(|b| b.last()).and_then(|b| name(&b["type"]["name"]));
    let title = format!("Revit {} [{sh_id}]", family.as_deref().unwrap_or("Paper"));
    template.check(&title)?;
    let Some(Element::Sheet(sh)) = model.elements.get_mut(sheet) else { return Err("missing Revit sheet".into()) };
    sh.title_block = title.clone();
    sh.fields.extend(fields);
    sh.pictures.retain(|p| !imported_picture(&p.picture));
    model.title_blocks.insert(title, template);
    Ok(true)
}

pub fn imported_picture(key: &str) -> bool {
    key.starts_with("revit-sheet-reference-") || (key.starts_with("revit-sheet-") && key.ends_with("-with-native-views"))
}

/// Retire the flattened references replaced by this import. A picture reused by another object stays in the library.
pub fn retire_previews(model: &mut Model, pages: impl Iterator<Item = Guid>) {
    let mut retired = BTreeSet::new();
    for id in pages {
        if let Some(Element::Sheet(sheet)) = model.elements.get_mut(id) {
            sheet.pictures.retain(|p| {
                if imported_picture(&p.picture) && !p.picture.contains("-logo-") {
                    retired.insert(p.picture.clone());
                    false
                } else {
                    true
                }
            });
        }
    }
    if !retired.is_empty() {
        let uses = model.library_uses();
        for picture in retired {
            if !uses.contains_key(&(bimcraft_core::library::Kind::Picture, picture.clone())) {
                model.images.remove(&picture);
            }
        }
    }
}

pub fn detail_item(model: &mut Model, symbol: &Value, sheet: Guid, origin: P2) -> Result<Option<Id>, String> {
    let mut strokes = items::<Line>(&symbol["graphics"], "lines")?;
    for path in items::<Vec<Value>>(symbol, "paths")? {
        if let Some(points) = path.iter().map(source_xy).collect::<Option<Vec<P2>>>() {
            strokes.push(Line { points, closed: false, width: 0.0, color: None });
        }
    }
    let fills = items::<Fill>(&symbol["graphics"], "fills")?;
    if strokes.is_empty() && fills.is_empty() {
        return Ok(None);
    }
    let at = symbol["bounds"][0]
        .as_array()
        .and_then(|_| source_xy(&symbol["bounds"][0]))
        .or_else(|| strokes.first().and_then(|s| s.points.first().copied()))
        .or_else(|| fills.first().and_then(|f| f.rings.first()).and_then(|r| r.first().copied()))
        .ok_or("Revit detail item has no origin")?;
    let local = |p: P2| {
        let p = p - at;
        P2((p.0 * 100.0).round() / 100.0, (p.1 * 100.0).round() / 100.0)
    };
    let style = default_style(&model.line_styles, model.language).ok_or("the project has no default line style")?.clone();
    let mut elements = Vec::new();
    for line in strokes {
        let line_style = if let Some(color) = line.color {
            let pen = Pen::nearest(line.width);
            let key = format!("Revit pen {} #{:02x}{:02x}{:02x}", pen.0, color[0], color[1], color[2]);
            model.line_styles.entry(key.clone()).or_insert(LineStyle { pen, color, pattern: None });
            key
        } else {
            style.clone()
        };
        let mut points: Vec<_> = line.points.into_iter().map(local).collect();
        points.dedup();
        let curve = Curve::Poly { points, arcs: Vec::new(), closed: line.closed };
        if DetailLine::check_curve(&curve, "Revit detail item").is_ok() {
            elements.push(Element::DetailLine(DetailLine {
                view: Guid::default(),
                ceiling: false,
                curve,
                style: line_style,
                insulation: None,
                centre_mark: false,
                cloud: None,
                revision: None,
            }));
        }
    }
    for fill in fills {
        let mut sketch = Vec::new();
        for ring in fill.rings {
            let mut ring: Vec<_> = ring.into_iter().map(local).collect();
            ring.dedup();
            if ring.first() == ring.last() {
                ring.pop();
            }
            if ring.len() >= 3 && bimcraft_core::geom::area(&ring).abs() >= 0.01 {
                for (a, b) in bimcraft_core::geom::ring_edges(&ring) {
                    sketch.push(SketchLine::new(a, b));
                }
            }
        }
        if sketch.is_empty() || bimcraft_core::fills::region_profile(&sketch).is_err() {
            continue;
        }
        let color = fill.color.unwrap_or([0, 0, 0]);
        let type_name = format!("Revit ink #{:02x}{:02x}{:02x}", color[0], color[1], color[2]);
        let solid = model.language.word(SOLID_FILL).to_string();
        model.region_types.entry(type_name.clone()).or_insert(FilledRegionType {
            foreground: Some(solid),
            foreground_color: color,
            ..Default::default()
        });
        elements.push(Element::FilledRegion(FilledRegion {
            view: Guid::default(),
            ceiling: false,
            type_name,
            line_style: None,
            sketch,
            pattern_origin: P2(0.0, 0.0),
            pattern_angle: 0.0,
        }));
    }
    if elements.is_empty() {
        return Ok(None);
    }
    let label = name(&symbol["type"]["name"]).or_else(|| name(&symbol["name"])).unwrap_or_else(|| "Annotation".into());
    let source_type = id(&symbol["type"]["id"]).or_else(|| id(&symbol["id"])).unwrap_or(0);
    let base = format!("Revit {label} [{source_type}]");
    let type_name = (1..)
        .find_map(|n| {
            let key = if n == 1 { base.clone() } else { format!("{base} ({n})") };
            match model.detail_groups.get(&key) {
                Some(found) if !found.members.iter().map(|m| &m.element).eq(&elements) => None,
                Some(_) => Some(key),
                None => {
                    let members = elements.iter().cloned().map(|element| Member { id: 0, guid: Guid::default(), element }).collect();
                    model.detail_groups.insert(key.clone(), GroupType { members, levels: Vec::new() });
                    Some(key)
                }
            }
        })
        .ok_or("could not name Revit detail item type")?;
    Ok(Some(model.insert(Element::DetailGroup(DetailGroup {
        view: sheet,
        type_name,
        at: at - origin,
        angle: 0.0,
        mirrored: false,
        members: Vec::new(),
    }))))
}

pub fn regenerate(model: &mut Model, groups: &[Id]) -> Result<(), String> {
    model.sync_library();
    for group in groups {
        groups::regenerate(model, *group)?;
    }
    Ok(())
}
