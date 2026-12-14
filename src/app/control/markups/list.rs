//! Markup listing - filtered, paged items with quantities, validity and totals.
//!
//! Lists everything drawn over the pages: the measurement store (measurements,
//! drawn shapes and text boxes, with the quantities and problems the Quantities
//! panel shows), highlights, and drawings held the older way. Filters run before
//! any reply object is built; the page of items is bounded by count and the
//! shared response budget (`control::text::window`). Totals cover every matching
//! measurement.
//!
//! PATH: src/app/control/markups/list.rs
//! CONSUMED BY: src/app/control/markups.rs (list), src/mcp/region.rs (through the contract)
use super::*;
use crate::app::tools::ToolKey;
use crate::control::markups::{GroupBy, Item, Quantities, Total, DEFAULT_ITEMS, MAX_GROUPS, MAX_ITEMS};
use crate::control::{text, Paging};
use crate::session::{HighlightEntry, MarkupEntry};
use markup_model::store::Measured;
use markup_model::{Geometry, Markup, Totals};

/// The kind name of highlights.
const HIGHLIGHT: &str = "highlight";
/// The kind name of drawings held the older way.
const DRAWING: &str = "drawing";

/// What a list keeps.
pub(super) struct Filter {
    pub(super) page: Option<u32>,
    pub(super) region: Option<api::PdfRect>,
    pub(super) layer: Option<String>,
    pub(super) kinds: Vec<String>,
    pub(super) preset: Option<String>,
    pub(super) label: Option<String>,
}

/// One listed item, borrowed from the session.
#[derive(Clone, Copy)]
enum Entry<'a> {
    Measure(&'a Markup, &'a Measured),
    Highlight(&'a HighlightEntry),
    Drawing(&'a MarkupEntry),
}

impl Entry<'_> {
    fn file_page(&self) -> u32 {
        match self {
            Entry::Measure(m, _) => m.page,
            Entry::Highlight(e) => e.hl.page as u32,
            Entry::Drawing(e) => e.markup.page as u32,
        }
    }

    fn kind(&self) -> String {
        match self {
            Entry::Measure(m, _) => kind_name(m.kind),
            Entry::Highlight(_) => HIGHLIGHT.to_owned(),
            Entry::Drawing(_) => DRAWING.to_owned(),
        }
    }

    /// The tool that draws it, as `list_tools` names tools.
    fn tool(&self) -> Option<String> {
        match self {
            Entry::Measure(m, _) if m.extras.text.as_ref().is_some_and(|t| t.markdown) => Some("text.markdown".into()),
            Entry::Measure(m, _) => ToolKey::of_markup(m).map(|key| key.stored()),
            Entry::Highlight(_) => Some(ToolKey::Highlight.stored()),
            Entry::Drawing(e) => Some(ToolKey::Draw(e.markup.kind).stored()),
        }
    }

    /// The Name column.
    fn name(&self) -> &str {
        match self {
            Entry::Measure(m, _) => &m.meta.name,
            Entry::Highlight(_) => "",
            Entry::Drawing(e) => &e.markup.name,
        }
    }

    /// The Description column: a text box's own words, a highlight's note.
    fn description(&self) -> String {
        match self {
            Entry::Measure(m, _) => description(m),
            Entry::Highlight(e) => e.hl.comment.clone(),
            Entry::Drawing(e) => e.markup.comment.clone(),
        }
    }

    fn layer(&self) -> Option<markup_model::LayerId> {
        match self {
            Entry::Measure(m, _) => Some(m.layer),
            Entry::Highlight(_) | Entry::Drawing(_) => None,
        }
    }

    fn extent(&self) -> Option<PdfBox> {
        match self {
            Entry::Measure(m, _) => extent_box(m),
            Entry::Highlight(e) => e.hl.quads.iter().copied().reduce(around),
            Entry::Drawing(e) => Some(e.markup.bounds).filter(|b| !b.is_empty()),
        }
    }

    /// Page first, then measurements by when they were made, then highlights and
    /// older drawings in the file's order.
    fn order(&self) -> (u32, u8, i64) {
        match self {
            Entry::Measure(m, _) => (m.page, 0, m.meta.created_ms.unwrap_or(0)),
            Entry::Highlight(_) => (self.file_page(), 1, 0),
            Entry::Drawing(_) => (self.file_page(), 2, 0),
        }
    }
}

/// The box round two boxes.
fn around(a: PdfBox, b: PdfBox) -> PdfBox {
    PdfBox { left: a.left.min(b.left), bottom: a.bottom.min(b.bottom), right: a.right.max(b.right), top: a.top.max(b.top) }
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
    fn keeps(&self, entry: &Entry) -> bool {
        let kind = entry.kind();
        let tool = entry.tool();
        let kind_matches = self.kinds.is_empty() || self.kinds.iter().any(|k| *k == kind || Some(k) == tool.as_ref());
        self.file_page.is_none_or(|page| entry.file_page() == page)
            && self.layer.is_none_or(|layer| entry.layer() == Some(layer))
            && kind_matches
            && self.preset.as_ref().is_none_or(|name| entry.name() == name)
            && self.label.as_ref().is_none_or(|text| entry.description().to_lowercase().contains(text))
            && self.region.is_none_or(|area| entry.extent().is_some_and(|b| overlaps(&b, &area)))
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

fn known_kind(name: &str) -> bool { contract::FILTER_KINDS.contains(&name) }

/// Outline (flattened for curves), then cutouts or strokes, in PDF points.
fn vertices(geometry: &Geometry) -> Vec<Vec<[f64; 2]>> {
    let ring = |points: &[markup_model::Pt]| points.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>();
    match geometry {
        Geometry::Line { a, b } => vec![ring(&[*a, *b])],
        Geometry::Ellipse { rect } => vec![ring(&[rect.min, rect.max])],
        Geometry::Polyline { pts } | Geometry::Points { pts } => vec![ring(pts)],
        Geometry::CurvedPath { .. } => vec![ring(&geometry.flattened_path())],
        Geometry::Polygon { pts, holes } => std::iter::once(ring(pts)).chain(holes.iter().map(|h| ring(h))).collect(),
        Geometry::CurvedPolygon { .. } => geometry.flattened_polygon().map_or_else(Vec::new, |(outer, holes)| {
            std::iter::once(ring(&outer)).chain(holes.iter().map(|h| ring(h))).collect()
        }),
        Geometry::Ink { strokes } => strokes.iter().map(|s| ring(s)).collect(),
    }
}

/// A highlight's bands as corner rings, anticlockwise from the bottom left.
fn band_rings(quads: &[PdfBox]) -> Vec<Vec<[f64; 2]>> {
    let corners = |q: &PdfBox| [[q.left, q.bottom], [q.right, q.bottom], [q.right, q.top], [q.left, q.top]].map(|[x, y]| [f64::from(x), f64::from(y)]).to_vec();
    quads.iter().map(corners).collect()
}

/// Quantities and, when there is no trustworthy number, why.
fn measured_values(measured: &Measured) -> (Quantities, Option<String>) {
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
                let mut error = invalid(format!("Unknown kind {kind}; use an item kind such as area or highlight, or a tool kind such as measure.area"));
                error.details = Some(Box::new(serde_json::json!({"path":"request.kinds", "value":kind, "allowed":contract::FILTER_KINDS})));
                return Err(error);
            }
        }
        let doc = self.control_document()?;
        let file_page = sheet.and_then(|sheet| doc.sheet_page(sheet)).map(|page| page as u32);
        let layer = filter.layer.as_deref().map(|name| self.layer_by_name(name)).transpose()?;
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
        let session = &doc.session;
        let everything = session
            .measures()
            .iter()
            .map(|(m, measured)| Entry::Measure(m, measured))
            .chain(session.highlights().iter().map(Entry::Highlight))
            .chain(session.markups().iter().map(Entry::Drawing));
        let mut matching: Vec<Entry> = everything.filter(|entry| filter.keeps(entry)).collect();
        matching.sort_by_key(Entry::order);
        let page_of = |file_page: u32| match filter.sheet {
            Some(sheet) => Some(sheet as u32 + 1),
            None => doc.first_sheet_showing(file_page as usize).map(|sheet| sheet as u32 + 1),
        };
        let item = |at: usize| {
            let entry = matching[at];
            let mut item = Item {
                id: String::new(),
                group_id: None,
                markdown_source: None,
                markdown_theme: None,
                markdown_head: None,
                page: page_of(entry.file_page()),
                kind: entry.kind(),
                tool: entry.tool(),
                name: entry.name().to_owned(),
                label: entry.description(),
                item_code: None,
                author: String::new(),
                layer: entry.layer().map(|layer| layer.to_nm()),
                layer_path: entry.layer().map(|layer| session.layers().path(layer)),
                file_drawn: false,
                bounds: entry.extent().map(text::extent),
                quantities: Quantities::default(),
                problem: None,
                clip_scale: None,
                clip_rotation_degrees: None,
                source_size: None,
                crop: None,
                depth_m: None,
                slope_degrees: None,
                vertices: None,
            };
            match entry {
                Entry::Measure(m, measured) => {
                    (item.quantities, item.problem) = measured_values(measured);
                    if let Some(art) = &m.extras.clip {
                        item.source_size = Some(art.size);
                        item.crop = Some(art.crop);
                        if let Geometry::Polygon { pts, .. } = &m.geometry {
                            if let Some(matrix) = art.placement(pts) {
                                item.clip_scale = Some(matrix[0].hypot(matrix[1]));
                                item.clip_rotation_degrees = super::super::content::rotation::orientation(matrix);
                            }
                        }
                    }
                    item.id = m.id.to_nm();
                    item.group_id = m.group_id.map(|group| group.to_nm());
                    if m.extras.text.as_ref().is_some_and(|t| t.markdown) {
                        let link = markup_model::story::link(m);
                        item.markdown_head = link.map(|l| l.head.clone());
                        if link.is_none_or(|l| l.index == 0) { item.markdown_source = Some(item.label.clone()); }
                        item.markdown_theme = m.extras.text.as_ref().and_then(|t| t.markdown_theme.clone());
                    }
                    item.item_code = m.meta.item_code.clone();
                    item.author = m.meta.author.clone();
                    item.depth_m = m.extras.depth_m;
                    item.slope_degrees = m.extras.slope.map(|s| s.degrees());
                    item.vertices = with_vertices.then(|| vertices(&m.geometry));
                }
                Entry::Highlight(e) => {
                    item.id = e.uid.to_string();
                    item.author = e.hl.author.clone();
                    item.file_drawn = !e.is_new();
                    item.vertices = with_vertices.then(|| band_rings(&e.hl.quads));
                }
                Entry::Drawing(e) => {
                    item.id = e.uid.to_string();
                    item.author = e.markup.author.clone();
                    item.file_drawn = e.markup.key.is_some();
                    let points = e.markup.points.iter().map(|p| [f64::from(p[0]), f64::from(p[1])]).collect();
                    item.vertices = with_vertices.then(|| vec![points]);
                }
            }
            (item, 1)
        };
        let (items, next_offset) = text::window(matching.len(), offset as usize, limit as usize, item)?;
        let measured: Vec<(&Markup, &Measured)> = matching
            .iter()
            .filter_map(|entry| match *entry {
                Entry::Measure(m, measured) if m.kind.is_measurement() => Some((m, measured)),
                _ => None,
            })
            .collect();
        let totals = totals.map(|by| {
            let label = |m: &Markup| match by {
                GroupBy::Preset if m.meta.name.is_empty() => "Unnamed".to_owned(),
                GroupBy::Preset => m.meta.name.clone(),
                GroupBy::Layer => session.layers().path(m.layer),
                GroupBy::Page => page_of(m.page).map_or_else(|| "Not shown".to_owned(), |page| format!("Page {page}")),
                GroupBy::Kind => kind_name(m.kind),
            };
            group_totals(measured.iter().map(|(m, measured)| (label(m), *measured)))
        });
        let total = matching.len();
        let end = next_offset.unwrap_or(total);
        let mut note = next_offset.map(|end| text::continuation("list", "items", offset as usize, end, total, "filters"));
        if totals.as_ref().is_some_and(|groups| groups.len() == MAX_GROUPS) {
            note = Some(format!("{} Totals were cut at {MAX_GROUPS} groups; narrow the filters.", note.unwrap_or_default()).trim().to_owned());
        }
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: end < total, note };
        Ok(Reply::Listed { items, totals, paging, loading: !doc.highlights_done })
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
    groups.into_iter().map(|(group, t)| total(group, t)).collect()
}

pub(super) fn total(group: String, t: Totals) -> Total {
    Total {
        group,
        included: t.included,
        excluded: t.excluded,
        length_m: t.length_m,
        area_m2: t.area_m2,
        perimeter_m: t.perimeter_m,
        volume_m3: t.volume_m3,
        count: t.count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::Pt;

    #[test]
    fn curved_polygon_vertices_list_the_flattened_outline_and_cutout() {
        let geometry = Geometry::polygon_with_controls(
            vec![Pt::new(0.0, 0.0), Pt::new(100.0, 0.0)],
            vec![Some(Pt::new(50.0, 100.0)), None],
            vec![vec![Pt::new(20.0, 10.0), Pt::new(80.0, 10.0)]],
            vec![vec![Some(Pt::new(50.0, 30.0)), None]],
        );
        let rings = vertices(&geometry);
        let (outline, holes) = geometry.flattened_polygon().unwrap();
        let xy = |p: Pt| [p.x, p.y];
        assert_eq!(rings, vec![outline.into_iter().map(xy).collect::<Vec<_>>(), holes[0].iter().copied().map(xy).collect()]);
        assert!(rings.iter().all(|ring| ring.len() > 2 && ring.first() != ring.last()));
    }
}
