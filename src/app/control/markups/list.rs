//! Markup listing - filtered, paged items with quantities, validity and totals.
//!
//! Reads the measurement store (measurements, drawn shapes and text boxes) with
//! the quantities and problems the Quantities panel shows. Filters run before any
//! reply object is built; the page of items is bounded by count and the shared
//! response budget (`control::text::window`). Totals cover every matching item.
//!
//! PATH: src/app/control/markups/list.rs
//! CONSUMED BY: src/app/control/markups.rs (list)
use super::*;
use crate::app::tools::ToolKey;
use crate::control::markups::{GroupBy, Item, Total, DEFAULT_ITEMS, MAX_GROUPS, MAX_ITEMS};
use crate::control::{text, Paging};
use markup_model::store::Measured;
use markup_model::{Geometry, Markup, Totals};

/// What a list keeps.
pub(super) struct Filter {
    pub(super) page: Option<u32>,
    pub(super) region: Option<api::PdfRect>,
    pub(super) layer: Option<String>,
    pub(super) kinds: Vec<String>,
    pub(super) preset: Option<String>,
    pub(super) label: Option<String>,
}

/// A filter checked against the document: pages, layers and kinds resolved.
struct Resolved {
    sheet: Option<usize>,
    file_page: Option<u32>,
    region: Option<PdfBox>,
    layer: Option<markup_model::LayerId>,
    kinds: Vec<String>,
    preset: Option<String>,
    label: Option<String>,
}

impl Resolved {
    fn keeps(&self, m: &Markup) -> bool {
        let tool = ToolKey::of_markup(m).map(|key| key.stored());
        let kind = kind_name(m.kind);
        let kind_matches = self.kinds.is_empty() || self.kinds.iter().any(|k| *k == kind || Some(k) == tool.as_ref());
        let label = description(m).to_lowercase();
        self.file_page.is_none_or(|page| m.page == page)
            && self.layer.is_none_or(|layer| m.layer == layer)
            && kind_matches
            && self.preset.as_ref().is_none_or(|name| m.meta.name == *name)
            && self.label.as_ref().is_none_or(|text| label.contains(text))
            && self.region.is_none_or(|area| extent_box(m).is_some_and(|b| overlaps(&b, &area)))
    }
}

/// The description column: a text box's own words, otherwise its label.
fn description(m: &Markup) -> String {
    match (&m.extras.text, m.kind) {
        (Some(text), markup_model::MarkupKind::Text) => text.text(),
        _ => m.meta.label.clone(),
    }
}

/// The box round an item's geometry, in PDF points.
pub(super) fn extent_box(m: &Markup) -> Option<PdfBox> {
    let b = m.geometry.bounds()?;
    Some(PdfBox { left: b.min.x as f32, bottom: b.min.y as f32, right: b.max.x as f32, top: b.max.y as f32 })
}

fn overlaps(b: &PdfBox, r: &PdfBox) -> bool {
    b.left <= r.right && b.right >= r.left && b.bottom <= r.top && b.top >= r.bottom
}

/// Whether `name` is a tool kind (`measure.area`) or an item kind (`area`). Item
/// kinds are the model's variant names, lowercased, so parsing the capitalised
/// name checks against every kind there is.
fn known_kind(name: &str) -> bool {
    if ToolKey::from_stored(name).is_some() {
        return true;
    }
    let mut chars = name.chars();
    let capitalised: String = chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default();
    serde_json::from_value::<markup_model::MarkupKind>(serde_json::Value::String(capitalised)).is_ok()
}

/// Outline, then cutouts or strokes, in PDF points.
fn vertices(geometry: &Geometry) -> Vec<Vec<[f64; 2]>> {
    let ring = |points: &[markup_model::Pt]| points.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>();
    match geometry {
        Geometry::Line { a, b } => vec![ring(&[*a, *b])],
        Geometry::Ellipse { rect } => vec![ring(&[rect.min, rect.max])],
        Geometry::Polyline { pts } | Geometry::Points { pts } => vec![ring(pts)],
        Geometry::Polygon { pts, holes } => std::iter::once(ring(pts)).chain(holes.iter().map(|h| ring(h))).collect(),
        Geometry::Ink { strokes } => strokes.iter().map(|s| ring(s)).collect(),
    }
}

/// Quantities and, when there is no trustworthy number, why.
fn measured_values(measured: &Measured) -> (crate::control::markups::Quantities, Option<String>) {
    match &measured.result {
        Ok(q) => (quantities_of(q), None),
        Err(problem) => (Default::default(), Some(problem.to_string())),
    }
}

impl App {
    fn resolve_filter(&self, filter: Filter) -> Result<Resolved, Error> {
        if filter.region.is_some() && filter.page.is_none() {
            return Err(invalid("A region filter needs a page"));
        }
        let region = filter.region.map(checked_rect).transpose()?;
        let sheet = filter.page.map(|page| self.control_page(page)).transpose()?;
        for kind in &filter.kinds {
            if !known_kind(kind) {
                return Err(invalid(format!("Unknown kind {kind}; use an item kind such as area or a tool kind such as measure.area")));
            }
        }
        let doc = self.control_document()?;
        let file_page = sheet.and_then(|sheet| doc.sheet_page(sheet)).map(|page| page as u32);
        let layer = match &filter.layer {
            Some(name) => Some(self.control_layer(name).or_else(|_| {
                doc.session.layers().by_path(name).ok_or_else(|| Error::new(ErrorCode::NotFound, "No layer has that id or path; list_layers gives them"))
            })?),
            None => None,
        };
        Ok(Resolved {
            sheet,
            file_page,
            region,
            layer,
            kinds: filter.kinds,
            preset: filter.preset,
            label: filter.label.map(|text| text.to_lowercase()),
        })
    }

    pub(super) fn list_markups(&mut self, filter: Filter, with_vertices: bool, totals: Option<GroupBy>, offset: u32, limit: Option<u32>) -> Result<Reply, Error> {
        let limit = limit.unwrap_or(DEFAULT_ITEMS);
        if limit == 0 || limit > MAX_ITEMS {
            return Err(invalid(format!("limit must be between 1 and {MAX_ITEMS}")));
        }
        self.control_measurements_ready()?;
        let filter = self.resolve_filter(filter)?;
        let doc = self.control_document()?;
        let mut matching: Vec<(&Markup, &Measured)> = doc.session.measures().iter().filter(|(m, _)| filter.keeps(m)).collect();
        matching.sort_by_key(|(m, _)| (m.page, m.meta.created_ms.unwrap_or(0), m.id));
        let page_of = |m: &Markup| match filter.sheet {
            Some(sheet) => Some(sheet as u32 + 1),
            None => doc.first_sheet_showing(m.page as usize).map(|sheet| sheet as u32 + 1),
        };
        let item = |at: usize| {
            let (m, measured) = matching[at];
            let (quantities, problem) = measured_values(measured);
            let item = Item {
                id: m.id.to_nm(),
                page: page_of(m),
                kind: kind_name(m.kind),
                tool: ToolKey::of_markup(m).map(|key| key.stored()),
                name: m.meta.name.clone(),
                label: description(m),
                item_code: m.meta.item_code.clone(),
                author: m.meta.author.clone(),
                layer: m.layer.to_nm(),
                layer_path: doc.session.layers().path(m.layer),
                bounds: extent_box(m).map(text::extent),
                quantities,
                problem,
                depth_m: m.extras.depth_m,
                slope_degrees: m.extras.slope.map(|s| s.degrees()),
                vertices: with_vertices.then(|| vertices(&m.geometry)),
            };
            (item, 1)
        };
        let (items, next_offset) = text::window(matching.len(), offset as usize, limit as usize, item)?;
        let totals = totals.map(|by| {
            let label = |m: &Markup| match by {
                GroupBy::Preset if m.meta.name.is_empty() => "Unnamed".to_owned(),
                GroupBy::Preset => m.meta.name.clone(),
                GroupBy::Layer => doc.session.layers().path(m.layer),
                GroupBy::Page => page_of(m).map_or_else(|| "Not shown".to_owned(), |page| format!("Page {page}")),
                GroupBy::Kind => kind_name(m.kind),
            };
            group_totals(matching.iter().filter(|(m, _)| m.kind.is_measurement()).map(|(m, measured)| (label(m), *measured)))
        });
        let total = matching.len();
        let end = next_offset.unwrap_or(total);
        let mut note = next_offset.map(|end| text::continuation("list", "items", offset as usize, end, total, "filters"));
        if totals.as_ref().is_some_and(|groups| groups.len() == MAX_GROUPS) {
            note = Some(format!("{} Totals were cut at {MAX_GROUPS} groups; narrow the filters.", note.unwrap_or_default()).trim().to_owned());
        }
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: end < total, note };
        Ok(Reply::Listed { items, totals, paging })
    }
}

/// Sums by group, in the order groups first appear, at most `MAX_GROUPS`.
fn group_totals<'a>(rows: impl Iterator<Item = (String, &'a Measured)>) -> Vec<Total> {
    let mut groups: Vec<(String, Totals)> = Vec::new();
    for (group, measured) in rows {
        let at = match groups.iter().position(|(name, _)| *name == group) {
            Some(at) => at,
            None if groups.len() < MAX_GROUPS => {
                groups.push((group, Totals::default()));
                groups.len() - 1
            }
            None => continue,
        };
        groups[at].1.add(&measured.result);
    }
    groups
        .into_iter()
        .map(|(group, t)| Total {
            group,
            included: t.included,
            excluded: t.excluded,
            length_m: t.length_m,
            area_m2: t.area_m2,
            perimeter_m: t.perimeter_m,
            volume_m3: t.volume_m3,
            count: t.count,
        })
        .collect()
}
