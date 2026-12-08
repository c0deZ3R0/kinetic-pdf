//! Vector reads - lists, symbol matches, colour summaries and outlines (cleaned, or unioned
//! and less the fills painted over them) of the shapes a page's drawing
//! paints, run on the UI thread from the revision's cache.
//!
//! The vectors themselves are read off the UI thread (`crate::vectors`); a page
//! not read yet answers `busy` and is read meanwhile. Reads refuse a page with an
//! unsaved erasure, as renders do, since the file's content still holds what was
//! erased. Quantities in metres use the scale the page has at each shape. Every
//! reply is paged or bounded by the limits in `crate::control::vectors`.
//!
//! PATH: src/app/control/vectors.rs
//! CONSUMED BY: src/app/control.rs dispatch; `vector_outlines` (a stable
//! signature) for placing areas from shape ids in markup placement
mod symbols;
pub(super) use symbols::MATCH_WORK;
use super::*;
use crate::control::{text, vectors as contract};
use crate::vectors::{self as engine, IdError, Lookup, PageVectors, Shape, ShapeOutline};
use contract::{ColourFilter, Filter, OutlineOptions, Paint, PaintFilter};
use markup_model::outline::CleanError;
use gpu_lines::Rule;
use markup_model::geom::{Pt, Rect};
use markup_model::ScaleRef;
use std::collections::BTreeMap;

/// Colour differences allowed per channel when a filter gives none.
const DEFAULT_TOLERANCE: u8 = 8;
/// How far an opacity may be from the one asked for.
const OPACITY_TOLERANCE: f32 = 0.02;

/// A page's vectors with what's needed to name and measure them.
struct Sheet {
    page: u32,
    /// The file page, for ids and scales; `None` for an inserted blank sheet.
    file_page: Option<usize>,
    file: u64,
    vectors: Arc<PageVectors>,
}

/// A filter checked and in page units.
struct Selection {
    region: Option<Rect>,
    exclude: Vec<Rect>,
    paint: PaintFilter,
    colour: Option<Colour>,
    min_area: Option<f64>,
    width: contract::Range,
    height: contract::Range,
    length: contract::Range,
    off_page: bool,
}

/// A colour filter checked: red, green and blue from 0 to 255.
struct Colour {
    target: [u8; 3],
    tolerance: u8,
    opacity: Option<f32>,
}

impl Colour {
    fn matches(&self, colour: Option<[f32; 3]>, alpha: f32) -> bool {
        let opacity_matches = self.opacity.is_none_or(|opacity| (alpha - opacity).abs() <= OPACITY_TOLERANCE);
        engine::colour_matches(colour, self.target, self.tolerance) && opacity_matches
    }
}

impl contract::Range {
    fn checked(self, name: &str) -> std::result::Result<Self, Error> {
        if [self.min, self.max].into_iter().flatten().any(|x| !x.is_finite() || x < 0.0) || self.min.zip(self.max).is_some_and(|(a,b)| a > b) {
            return Err(invalid(format!("{name} needs nonnegative finite endpoints and min <= max")));
        }
        Ok(self)
    }

    fn contains(self, x: f64) -> bool {
        self.min.is_none_or(|min| x >= min) && self.max.is_none_or(|max| x <= max)
    }
}

impl Selection {
    fn new(filter: Filter) -> std::result::Result<Selection, Error> {
        if filter.exclude.len() > contract::MAX_EXCLUDED {
            return Err(invalid(format!("exclude takes at most {} rectangles", contract::MAX_EXCLUDED)));
        }
        let region = filter.region.map(page_rect).transpose()?;
        let exclude = filter.exclude.into_iter().map(page_rect).collect::<std::result::Result<_, _>>()?;
        let colour = filter.colour.map(checked_colour).transpose()?;
        if filter.min_area_pt2.is_some_and(|area| !area.is_finite() || area < 0.0) {
            return Err(invalid("min_area_pt2 must be a finite number of square points, 0 or more"));
        }
        Ok(Selection {
            region, exclude, paint: filter.paint, colour, min_area: filter.min_area_pt2, off_page: filter.off_page,
            width: filter.width_pt.checked("width_pt")?, height: filter.height_pt.checked("height_pt")?, length: filter.length_pt.checked("length_pt")?,
        })
    }

    /// The paints of `shape` this selection looks at: its fill, its stroke or both.
    fn paints(&self, shape: &Shape) -> Vec<Paint> {
        let fill = shape.path.fill.is_some() && self.paint != PaintFilter::Strokes;
        let stroke = shape.path.stroke.is_some() && self.paint != PaintFilter::Fills;
        let mut paints = Vec::with_capacity(2);
        if fill {
            paints.push(Paint::Fill);
        }
        if stroke {
            paints.push(Paint::Stroke);
        }
        paints
    }

    /// Whether `paint` of `shape` is in the colour asked for, if any.
    fn colour_matches(&self, shape: &Shape, paint: Paint) -> bool {
        let Some(wanted) = &self.colour else { return true };
        let (colour, alpha) = paint_of(shape, paint);
        wanted.matches(colour, alpha)
    }

    /// Whether `shape` is wanted on a page whose visible area is `visible`.
    fn selects(&self, shape: &Shape, visible: &Rect) -> bool {
        if !self.off_page && shape.off_page(visible) {
            return false;
        }
        if self.region.is_some_and(|region| !region.intersects(&shape.bounds)) {
            return false;
        }
        if self.exclude.iter().any(|rect| rect.contains_rect(&shape.bounds)) {
            return false;
        }
        if !self.width.contains(shape.bounds.width()) || !self.height.contains(shape.bounds.height()) {
            return false;
        }
        if (self.length.min.is_some() || self.length.max.is_some()) && shape.stroke_length(1.0, 1.0).is_none_or(|len| !self.length.contains(len)) {
            return false;
        }
        if let Some(least) = self.min_area {
            if shape.painted_area().is_none_or(|area| area < least) {
                return false;
            }
        }
        self.paints(shape).into_iter().any(|paint| self.colour_matches(shape, paint))
    }
}

fn page_rect(rect: api::PdfRect) -> std::result::Result<Rect, Error> {
    let checked = checked_rect(rect)?;
    let corner = |x: f32, y: f32| Pt::new(x.into(), y.into());
    Ok(Rect::from_corners(corner(checked.left, checked.bottom), corner(checked.right, checked.top)))
}

fn checked_colour(colour: ColourFilter) -> std::result::Result<Colour, Error> {
    let target = engine::parse_hex(&colour.hex).ok_or_else(|| invalid("colour.hex must be #rrggbb, as replies give colours"))?;
    if colour.opacity.is_some_and(|opacity| !(0.0..=1.0).contains(&opacity)) {
        return Err(invalid("colour.opacity must be between 0 and 1"));
    }
    Ok(Colour { target, tolerance: colour.tolerance.unwrap_or(DEFAULT_TOLERANCE), opacity: colour.opacity })
}

/// The colour and opacity `shape` is painted with in `paint`.
fn paint_of(shape: &Shape, paint: Paint) -> (Option<[f32; 3]>, f32) {
    match (paint, &shape.path.fill, &shape.path.stroke) {
        (Paint::Fill, Some(fill), _) => (fill.colour, fill.alpha),
        (Paint::Stroke, _, Some(stroke)) => (stroke.colour, stroke.alpha),
        _ => (None, 0.0),
    }
}

fn pdf_rect(rect: &Rect) -> api::PdfRect {
    let b = PdfBox { left: rect.min.x as f32, bottom: rect.min.y as f32, right: rect.max.x as f32, top: rect.max.y as f32 };
    text::extent(b)
}

fn checked_limit(limit: Option<u32>, default: u32, most: u32) -> std::result::Result<usize, Error> {
    let limit = limit.unwrap_or(default);
    if limit == 0 || limit > most {
        return Err(invalid(format!("limit must be between 1 and {most}")));
    }
    Ok(limit as usize)
}

fn paging(command: &str, offset: usize, shown: usize, total: usize) -> api::Paging {
    let end = offset + shown;
    let next = (end < total).then_some(end);
    api::Paging {
        total,
        offset,
        next_offset: next,
        truncated: next.is_some(),
        note: next.map(|end| text::continuation(command, "items", offset, end, total, "page and filter")),
    }
}

fn shape_id(sheet: &Sheet, order: usize) -> String {
    engine::shape_id(sheet.file, sheet.file_page.unwrap_or(usize::MAX), order)
}

fn page_facts(sheet: &Sheet) -> contract::PageFacts {
    let vectors = &sheet.vectors;
    contract::PageFacts { page: sheet.page, page_bounds: pdf_rect(&vectors.visible), truncated: vectors.truncated, not_read: vectors.not_read.clone() }
}

/// The outlines of shapes `ids` on `sheet`, in the order given: cleaned, or
/// combined as `options` say.
fn outlines_on(sheet: &Sheet, ids: &[String], options: &OutlineOptions) -> std::result::Result<Vec<ShapeOutline>, Error> {
    let colours = subtract_colours(options)?;
    let orders = shape_orders(sheet, ids)?;
    if !options.combines() {
        return Ok(engine::outlines(&sheet.vectors, &orders, None));
    }
    let subtracts = |shape: &Shape| {
        let (colour, alpha) = paint_of(shape, Paint::Fill);
        colours.is_empty() || colours.iter().any(|wanted| wanted.matches(colour, alpha))
    };
    let combine = engine::Combine {
        union: options.union,
        subtract_above: options.subtract_above,
        subtract_below: options.subtract_below,
        subtracts: &subtracts,
    };
    Ok(engine::outlines(&sheet.vectors, &orders, Some(&combine)))
}

/// The colours `options` limits subtraction to, checked.
fn subtract_colours(options: &OutlineOptions) -> std::result::Result<Vec<Colour>, Error> {
    if options.subtract_colours.len() > contract::MAX_SUBTRACT_COLOURS {
        return Err(invalid(format!("subtract_colours takes at most {} colours", contract::MAX_SUBTRACT_COLOURS)));
    }
    let subtracting = options.subtract_above || options.subtract_below;
    if !options.subtract_colours.is_empty() && !subtracting {
        return Err(invalid("subtract_colours limits subtract_above or subtract_below; set one of them too"));
    }
    if options.subtract_below && options.subtract_colours.is_empty() {
        return Err(invalid("subtract_below needs subtract_colours: what lies beneath includes the page's background"));
    }
    options.subtract_colours.iter().cloned().map(checked_colour).collect()
}

/// Why an outline failed, and what to do about it.
pub(super) fn outline_error(why: CleanError, combining: bool) -> String {
    match why {
        CleanError::TooManyPoints if combining => format!(
            "More than {} fills painted on top or {} points to combine; limit subtract_colours or outline fewer shapes at once",
            contract::MAX_SUBTRACTED,
            contract::MAX_COMBINED_POINTS
        ),
        CleanError::OverlappingRings => format!("{}; ask again with union", why.message()),
        _ => why.message().to_owned(),
    }
}

/// The painting order of each shape `ids` names on `sheet`.
fn shape_orders(sheet: &Sheet, ids: &[String]) -> std::result::Result<Vec<usize>, Error> {
    let Some(file_page) = sheet.file_page else {
        return Err(Error::new(ErrorCode::NotFound, "An inserted blank sheet has no vector shapes"));
    };
    let mut orders = Vec::with_capacity(ids.len());
    for id in ids {
        let order = match engine::parse_shape_id(id, sheet.file, file_page) {
            Ok(order) => order,
            Err(IdError::Malformed) => return Err(invalid(format!("{id} is not a vector shape id; use ids from vectors list or summary"))),
            Err(IdError::Elsewhere) => {
                return Err(Error::new(ErrorCode::StaleDocument, format!("{id} was read from another page or file revision; list this page's vectors again")));
            }
        };
        if sheet.vectors.shape(order).is_none() {
            return Err(Error::new(ErrorCode::NotFound, format!("No shape {id} on this page; list its vectors again")));
        }
        if orders.contains(&order) {
            return Err(invalid(format!("Shape {id} is listed twice; name each source once")));
        }
        orders.push(order);
    }
    Ok(orders)
}

/// A group's key: paint, colour and opacity to the hundredth.
type GroupKey = (Paint, Option<String>, u8);

/// A colour group being totalled.
struct Group {
    count: usize,
    /// Square points for fills, points for strokes.
    amount: f64,
    /// The same in metres; `None` once any shape in it has no scale.
    scaled: Option<f64>,
    bounds: Rect,
    sample: Vec<usize>,
}

impl Group {
    fn new(bounds: Rect) -> Group {
        Group { count: 0, amount: 0.0, scaled: Some(0.0), bounds, sample: Vec::new() }
    }

    /// Counts `shape`'s `paint` in, measured at `scale` metres per point.
    fn add(&mut self, shape: &Shape, paint: Paint, scale: Option<(f64, f64)>) {
        let (amount, scaled) = match paint {
            Paint::Fill => {
                let area = shape.painted_area();
                (area.unwrap_or(0.0), area.zip(scale).map(|(area, (sx, sy))| area * sx * sy))
            }
            Paint::Stroke => (shape.stroke_length(1.0, 1.0).unwrap_or(0.0), scale.and_then(|(sx, sy)| shape.stroke_length(sx, sy))),
        };
        self.count += 1;
        self.amount += amount;
        self.scaled = self.scaled.zip(scaled).map(|(total, more)| total + more);
        self.bounds = self.bounds.union(shape.bounds);
        if self.sample.len() < contract::GROUP_SAMPLE {
            self.sample.push(shape.order);
        }
    }
}

impl App {
    pub(super) fn control_vectors(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        let reply = match request {
            contract::Request::List { page, filter, fields, offset, limit } => self.list_vectors(page, filter, fields, offset, limit)?,
            contract::Request::Matches { page, example, options, offset, limit } => self.list_matches(page, &example, &options, offset, limit)?,
            contract::Request::Summary { page, filter, offset, limit } => self.summarise_vectors(page, filter, offset, limit)?,
            contract::Request::Outlines { page, ids, options, offset, max_points } => self.outline_vectors(page, ids, &options, offset, max_points)?,
        };
        Ok(api::Data::Vectors(reply))
    }

    /// The vectors of displayed page `page` (from 1), with the guards every
    /// vector read shares. `busy` while the page is read.
    fn vector_sheet(&mut self, page: u32) -> std::result::Result<Sheet, Error> {
        self.control_idle()?;
        let position = self.control_page(page)?;
        // Quantities in metres need the scales.
        self.control_measurements_ready()?;
        let doc = self.control_document()?;
        let file = doc.snapshot.file();
        let Some(file_page) = doc.sheet_file_page(position) else {
            let geometry = doc.sheet_geometry(position).map_or([0.0; 4], |g| [g.bounds.left, g.bounds.bottom, g.bounds.right, g.bounds.top]);
            let empty = PageVectors::from_paths(gpu_lines::PagePaths { visible: geometry, ..Default::default() });
            return Ok(Sheet { page, file_page: None, file, vectors: Arc::new(empty) });
        };
        if doc.session.has_render_erasure(file_page) {
            return Err(Error::new(ErrorCode::Unavailable, "This page has an unsaved erasure, which its vectors would still show. Save the document, then read its vectors again"));
        }
        match doc.snapshot.page_vectors(file_page) {
            Lookup::Ready(vectors) => Ok(Sheet { page, file_page: Some(file_page), file, vectors }),
            Lookup::Reading => Err(Error::new(ErrorCode::Busy, "Reading this page's vectors; retry the same request in a moment")),
            Lookup::Failed(why) => Err(Error::new(ErrorCode::Failed, format!("Could not read this page's vectors: {why}"))),
        }
    }

    /// Metres per point across and up at `at` on `sheet`, where it has a scale.
    fn vector_scale(&self, sheet: &Sheet, at: Pt) -> Option<(f64, f64)> {
        let file_page = sheet.file_page?;
        let scales = self.doc.as_ref()?.session.scales();
        let (scale, _) = scales.resolve(file_page as u32, Some(at), ScaleRef::Page)?;
        Some((scale.metres_per_point_x, scale.metres_per_point_y))
    }

    fn list_vectors(&mut self, page: u32, filter: Filter, fields: Option<Vec<contract::ShapeField>>, offset: u32, limit: Option<u32>) -> std::result::Result<contract::Reply, Error> {
        let limit = checked_limit(limit, contract::DEFAULT_SHAPES, contract::MAX_SHAPES)?;
        if fields.as_ref().is_some_and(|fields| fields.is_empty() || fields.len() > 12) {
            return Err(invalid("Give 1–12 shape fields or omit fields for full shapes"));
        }
        let selection = Selection::new(filter)?;
        let sheet = self.vector_sheet(page)?;
        let visible = sheet.vectors.visible;
        let matching: Vec<&Shape> = sheet.vectors.shapes.iter().filter(|shape| selection.selects(shape, &visible)).collect();
        let offset = (offset as usize).min(matching.len());
        let shown: Vec<contract::Shape> = matching.iter().skip(offset).take(limit).map(|shape| self.describe(&sheet, shape, fields.as_deref())).collect();
        let paging = paging("vectors list", offset, shown.len(), matching.len());
        if let Some(fields) = fields {
            let keys: Vec<_> = fields.into_iter().map(|field| serde_json::to_value(field).expect("field name")).collect();
            let shapes = shown.into_iter().map(|shape| {
                let mut value = serde_json::to_value(shape).expect("vector shape");
                value.as_object_mut().expect("shape object").retain(|key, _| keys.iter().any(|field| field.as_str() == Some(key)));
                value
            }).collect();
            return Ok(contract::Reply::Projected { facts: page_facts(&sheet), paging, shapes });
        }
        Ok(contract::Reply::Shapes { facts: page_facts(&sheet), paging, shapes: shown })
    }

    fn describe(&self, sheet: &Sheet, shape: &Shape, fields: Option<&[contract::ShapeField]>) -> contract::Shape {
        use contract::ShapeField::*;
        // An id/bounds lookup shouldn't have to walk every vertex to measure a stroke.
        let wants = |field| fields.is_none_or(|fields| fields.contains(&field));
        let scale = if wants(AreaM2) || wants(LengthM) { self.vector_scale(sheet, shape.bounds.center()) } else { None };
        let area = shape.painted_area();
        let fill = shape.path.fill.as_ref().map(|fill| contract::Fill {
            colour: fill.colour.map(engine::hex),
            opacity: fill.alpha,
            rule: if fill.rule == Rule::EvenOdd { contract::FillRule::EvenOdd } else { contract::FillRule::NonZero },
        });
        let stroke = shape.path.stroke.as_ref().map(|stroke| contract::Stroke {
            colour: stroke.colour.map(engine::hex),
            opacity: stroke.alpha,
            width_pt: stroke.width,
        });
        contract::Shape {
            id: shape_id(sheet, shape.order),
            order: shape.order,
            fill,
            stroke,
            bounds: pdf_rect(&shape.bounds),
            area_pt2: area,
            area_m2: area.zip(scale).map(|(area, (sx, sy))| area * sx * sy),
            length_pt: if wants(LengthPt) { shape.stroke_length(1.0, 1.0) } else { None },
            length_m: if wants(LengthM) { scale.and_then(|(sx, sy)| shape.stroke_length(sx, sy)) } else { None },
            rings: shape.path.subpaths.len(),
            clipped: shape.clipped(),
            off_page: shape.off_page(&sheet.vectors.visible),
        }
    }

    fn summarise_vectors(&mut self, page: u32, filter: Filter, offset: u32, limit: Option<u32>) -> std::result::Result<contract::Reply, Error> {
        let limit = checked_limit(limit, contract::DEFAULT_GROUPS, contract::MAX_GROUPS)?;
        let selection = Selection::new(filter)?;
        let sheet = self.vector_sheet(page)?;
        let visible = sheet.vectors.visible;
        let mut groups: BTreeMap<GroupKey, Group> = BTreeMap::new();
        for shape in sheet.vectors.shapes.iter().filter(|shape| selection.selects(shape, &visible)) {
            let scale = self.vector_scale(&sheet, shape.bounds.center());
            let paints = selection.paints(shape).into_iter().filter(|&paint| selection.colour_matches(shape, paint));
            for paint in paints {
                let (colour, alpha) = paint_of(shape, paint);
                let key = (paint, colour.map(engine::hex), (alpha.clamp(0.0, 1.0) * 100.0).round() as u8);
                let group = groups.entry(key).or_insert_with(|| Group::new(shape.bounds));
                group.add(shape, paint, scale);
            }
        }
        let mut ordered: Vec<(GroupKey, Group)> = groups.into_iter().collect();
        // Fills first, then strokes; each largest first.
        ordered.sort_by(|(a, x), (b, y)| a.0.cmp(&b.0).then(y.amount.total_cmp(&x.amount)));
        let total = ordered.len();
        let offset = (offset as usize).min(total);
        let shown: Vec<contract::ColourGroup> = ordered.into_iter().skip(offset).take(limit).map(|(key, group)| self.colour_group(&sheet, key, group)).collect();
        let paging = paging("vectors summary", offset, shown.len(), total);
        Ok(contract::Reply::Summary { facts: page_facts(&sheet), paging, groups: shown })
    }

    fn colour_group(&self, sheet: &Sheet, (paint, colour, opacity): GroupKey, group: Group) -> contract::ColourGroup {
        let fill = paint == Paint::Fill;
        contract::ColourGroup {
            paint,
            colour,
            opacity: f32::from(opacity) / 100.0,
            count: group.count,
            area_pt2: fill.then_some(group.amount),
            area_m2: group.scaled.filter(|_| fill),
            length_pt: (!fill).then_some(group.amount),
            length_m: group.scaled.filter(|_| !fill),
            bounds: pdf_rect(&group.bounds),
            sample_ids: group.sample.into_iter().map(|order| shape_id(sheet, order)).collect(),
        }
    }

    /// The cleaned outlines of the shapes `ids` names on displayed page `page`,
    /// in the order given: the one implementation behind `outlines` and placing
    /// areas from shape ids. Ids from another page or revision are refused.
    pub(super) fn vector_outlines(&mut self, page: u32, ids: &[String], options: &OutlineOptions) -> std::result::Result<Vec<ShapeOutline>, Error> {
        let sheet = self.vector_sheet(page)?;
        outlines_on(&sheet, ids, options)
    }

    fn outline_vectors(&mut self, page: u32, ids: Vec<String>, options: &OutlineOptions, offset: u32, max_points: Option<u32>) -> std::result::Result<contract::Reply, Error> {
        if ids.is_empty() || ids.len() > contract::MAX_IDS {
            return Err(invalid(format!("Give 1 to {} shape ids", contract::MAX_IDS)));
        }
        if options.union && offset > 0 {
            return Err(invalid("union outlines every id at once; leave offset at 0"));
        }
        let budget = checked_limit(max_points, contract::DEFAULT_POINTS, contract::MAX_POINTS)?;
        let offset = (offset as usize).min(ids.len());
        let found = self.vector_outlines(page, &ids[offset..], options)?;
        // Read in hand now: the same revision, without waiting.
        let sheet = self.vector_sheet(page)?;
        let mut outlines = Vec::new();
        let mut points = 0;
        let mut consumed = offset;
        let mut next_offset = None;
        for outline in found {
            let size = outline.cleaned.as_ref().map_or(0, |c| c.polygons.iter().map(|p| p.points()).sum());
            if points + size > budget && !outlines.is_empty() {
                next_offset = Some(consumed);
                break;
            }
            points += size;
            consumed += outline.orders.len();
            outlines.push(self.outline_reply(&sheet, outline, options.combines(), budget));
        }
        Ok(contract::Reply::Outlines { facts: page_facts(&sheet), outlines, next_offset })
    }

    fn outline_reply(&self, sheet: &Sheet, outline: ShapeOutline, combining: bool, budget: usize) -> contract::Outline {
        let mut reply = contract::Outline {
            ids: outline.orders.iter().map(|&order| shape_id(sheet, order)).collect(),
            painted_area_pt2: outline.painted_area,
            before_pt2: None,
            subtracted_pt2: None,
            subtracted_ids: Vec::new(),
            subtracted_count: None,
            area_pt2: None,
            area_m2: None,
            polygons: Vec::new(),
            repairs: None,
            error: None,
        };
        let cleaned = match outline.cleaned {
            Ok(cleaned) => cleaned,
            Err(why) => {
                reply.error = Some(outline_error(why, combining));
                return reply;
            }
        };
        let size: usize = cleaned.polygons.iter().map(|p| p.points()).sum();
        if size > budget {
            reply.error = Some(format!("The outline has {size} points, more than max_points; ask again with max_points up to {}", contract::MAX_POINTS));
            return reply;
        }
        if let Some(subtraction) = outline.subtraction {
            reply.before_pt2 = Some(subtraction.before);
            reply.subtracted_pt2 = Some(subtraction.subtracted);
            reply.subtracted_count = Some(subtraction.by.len());
            reply.subtracted_ids = subtraction.by.iter().take(contract::SUBTRACTED_SAMPLE).map(|&order| shape_id(sheet, order)).collect();
        }
        // A union across viewports is measured at its first shape's scale.
        let first = sheet.vectors.shape(outline.orders[0]).expect("outlines are of shapes the page has");
        let scale = self.vector_scale(sheet, first.bounds.center());
        let corners = |ring: &Vec<Pt>| ring.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>();
        reply.area_pt2 = Some(cleaned.area);
        reply.area_m2 = scale.map(|(sx, sy)| cleaned.area * sx * sy);
        reply.polygons = cleaned.polygons.iter().map(|p| contract::Polygon { outer: corners(&p.outer), holes: p.holes.iter().map(corners).collect() }).collect();
        let r = cleaned.repairs;
        reply.repairs = Some(contract::Repairs {
            duplicate_points: r.duplicate_points,
            spikes: r.spikes,
            degenerate_rings: r.degenerate_rings,
            crossings_split: r.crossings_split,
            redundant_rings: r.redundant_rings,
            slivers: r.slivers,
            sliver_area_pt2: r.sliver_area,
            points_parted: r.points_parted,
        });
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::domain::Erasure;
    use contract::Request as V;
    use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
    use markup_model::{Scale, ScaleId, Viewport, ViewportId};

    /// A plan on a page turned a quarter and cropped away from the origin: a
    /// red pavement fill at 70% under a blue driveway, the same red at 50%
    /// elsewhere, a legend swatch in the plan's red, a kerb line, an even-odd
    /// ring with a hole, a fill outside the crop box, and more of the plan's
    /// red touching the pavement's right edge.
    const PLAN: &str = "/Seventy gs 1 0 0 rg 100 100 200 100 re f \
        /Half gs 400 600 20 20 re f \
        /Seventy gs 500 700 20 10 re f \
        /Opaque gs 0 0 1 rg 150 120 30 40 re f \
        0 g 2 w 100 300 m 300 300 l S \
        0 1 0 rg 100 400 50 50 re 110 410 10 10 re f* \
        1 0 0 rg 10 10 5 5 re f \
        /Seventy gs 300 100 50 100 re f";

    fn plan_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let alpha = |a: f32| Object::Dictionary(dictionary! { "ca" => Object::Real(a) });
        let resources = dictionary! { "ExtGState" => dictionary! { "Seventy" => alpha(0.7), "Half" => alpha(0.5), "Opaque" => alpha(1.0) } };
        let content = doc.add_object(Stream::new(dictionary! {}, PLAN.as_bytes().to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Resources" => resources, "Rotate" => 90,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "CropBox" => vec![50.into(), 60.into(), 590.into(), 790.into()],
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1 }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn app_with_the_plan() -> App {
        let (mut app, _) = app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.snapshot = crate::document::Snapshot::new(plan_pdf());
        doc.measurements = MeasureRead::Ready;
        app
    }

    /// Runs `request`, waiting while the page is read.
    fn read(app: &mut App, request: V) -> std::result::Result<contract::Reply, Error> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            match app.execute_control(api::Request { command: api::Command::Vectors { request: request.clone() }, target: None }) {
                Err(e) if e.code == ErrorCode::Busy && std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => return Err(e),
                Ok(response) => {
                    let Some(api::Data::Vectors(reply)) = response.data else { panic!("no vectors reply") };
                    return Ok(reply);
                }
            }
        }
    }

    fn list(app: &mut App, filter: Filter) -> (api::Paging, Vec<contract::Shape>) {
        match read(app, V::List { fields: None, page: 1, filter, offset: 0, limit: None }).unwrap() {
            contract::Reply::Shapes { paging, shapes, .. } => (paging, shapes),
            other => panic!("{other:?}"),
        }
    }

    fn summary(app: &mut App, filter: Filter) -> Vec<contract::ColourGroup> {
        match read(app, V::Summary { page: 1, filter, offset: 0, limit: None }).unwrap() {
            contract::Reply::Summary { groups, .. } => groups,
            other => panic!("{other:?}"),
        }
    }

    fn outlines(app: &mut App, ids: Vec<String>, max_points: Option<u32>) -> std::result::Result<(Vec<contract::Outline>, Option<usize>), Error> {
        match read(app, V::Outlines { page: 1, ids, options: OutlineOptions::default(), offset: 0, max_points })? {
            contract::Reply::Outlines { outlines, next_offset, .. } => Ok((outlines, next_offset)),
            other => panic!("{other:?}"),
        }
    }

    fn rect(left: f32, bottom: f32, right: f32, top: f32) -> api::PdfRect {
        api::PdfRect { left, bottom, right, top }
    }

    fn red(opacity: Option<f32>) -> Option<ColourFilter> {
        Some(ColourFilter { hex: "#ff0000".into(), tolerance: None, opacity })
    }

    #[test]
    fn size_and_stroke_length_ranges_project_only_the_requested_fields() {
        let mut app = app_with_the_plan();
        let request = serde_json::json!({"operation":"list","page":1,"fields":["id","length_pt"],"filter":{"width_pt":{"min":200,"max":200},"height_pt":{"max":0},"length_pt":{"min":199,"max":201}}});
        let contract::Reply::Projected { shapes, .. } = read(&mut app,serde_json::from_value(request.clone()).unwrap()).unwrap() else { panic!() };
        assert_eq!(shapes.len(),1);
        assert_eq!(shapes[0].as_object().unwrap().len(),2);
        assert_eq!(shapes[0]["length_pt"],200.0);
        assert!(shapes[0]["id"].is_string());
        let mut bad = request;
        bad["filter"]["width_pt"]["max"] = 1.into();
        assert_eq!(read(&mut app,serde_json::from_value(bad).unwrap()).unwrap_err().code,ErrorCode::InvalidParameters);
    }

    #[test]
    fn list_gives_ids_colours_and_quantities_in_user_space_on_the_visible_page() {
        let mut app = app_with_the_plan();
        let before = app.control_state().document;
        let (paging, shapes) = list(&mut app, Filter::default());
        assert_eq!((paging.total, paging.truncated), (7, false), "the fill outside the crop box is left out");
        let plan = &shapes[0];
        let fill = plan.fill.as_ref().unwrap();
        assert_eq!((fill.colour.as_deref(), fill.opacity, fill.rule), (Some("#ff0000"), 0.7, contract::FillRule::NonZero));
        assert_eq!((plan.bounds.left, plan.bounds.bottom, plan.bounds.right, plan.bounds.top), (100.0, 100.0, 300.0, 200.0), "user space, not turned");
        assert_eq!((plan.area_pt2, plan.area_m2, plan.order, plan.rings), (Some(20_000.0), None, 0, 1));
        let kerb = shapes.iter().find(|s| s.stroke.is_some()).unwrap();
        assert_eq!((kerb.length_pt, kerb.stroke.as_ref().unwrap().width_pt, kerb.area_pt2), (Some(200.0), 2.0, None));
        assert_eq!(shapes[1].id, engine::shape_id(app.doc.as_ref().unwrap().snapshot.file(), 0, 1));
        let (_, all) = list(&mut app, Filter { off_page: true, ..Filter::default() });
        assert!(all.iter().any(|s| s.order == 6 && s.off_page));
        assert_eq!(app.control_state().document, before, "reading changes nothing");
    }

    #[test]
    fn filters_pick_by_colour_opacity_region_size_paint_and_exclusion() {
        let mut app = app_with_the_plan();
        let orders = |app: &mut App, filter| list(app, filter).1.iter().map(|s| s.order).collect::<Vec<_>>();
        assert_eq!(orders(&mut app, Filter { colour: red(None), ..Filter::default() }), [0, 1, 2, 7]);
        assert_eq!(orders(&mut app, Filter { colour: red(Some(0.5)), ..Filter::default() }), [1]);
        let legend = vec![rect(490.0, 690.0, 530.0, 720.0)];
        assert_eq!(orders(&mut app, Filter { colour: red(Some(0.7)), exclude: legend, ..Filter::default() }), [0, 7]);
        assert_eq!(orders(&mut app, Filter { region: Some(rect(140.0, 110.0, 160.0, 130.0)), ..Filter::default() }), [0, 3]);
        assert_eq!(orders(&mut app, Filter { min_area_pt2: Some(1000.0), ..Filter::default() }), [0, 3, 5, 7]);
        assert_eq!(orders(&mut app, Filter { paint: PaintFilter::Strokes, ..Filter::default() }), [4]);
        let bad = Filter { colour: Some(ColourFilter { hex: "red".into(), tolerance: None, opacity: None }), ..Filter::default() };
        assert_eq!(read(&mut app, V::List { fields: None, page: 1, filter: bad, offset: 0, limit: None }).unwrap_err().code, ErrorCode::InvalidParameters);
        let (paging, shapes) = match read(&mut app, V::List { fields: None, page: 1, filter: Filter::default(), offset: 2, limit: Some(2) }).unwrap() {
            contract::Reply::Shapes { paging, shapes, .. } => (paging, shapes),
            other => panic!("{other:?}"),
        };
        assert_eq!((shapes.len(), paging.next_offset), (2, Some(4)));
        assert_eq!(read(&mut app, V::List { fields: None, page: 1, filter: Filter::default(), offset: 0, limit: Some(501) }).unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn summary_groups_by_paint_colour_and_opacity_with_metres_where_scaled() {
        let mut app = app_with_the_plan();
        let groups = summary(&mut app, Filter::default());
        let red_70 = groups.iter().find(|g| g.colour.as_deref() == Some("#ff0000") && g.opacity == 0.7).unwrap();
        assert_eq!((red_70.paint, red_70.count, red_70.area_pt2, red_70.area_m2), (Paint::Fill, 3, Some(25_200.0), None));
        assert_eq!(red_70.sample_ids.len(), 3);
        assert!(groups.iter().any(|g| g.colour.as_deref() == Some("#ff0000") && g.opacity == 0.5));
        assert_eq!(groups.last().unwrap().paint, Paint::Stroke, "fills first, then strokes");
        assert_eq!(groups[0].area_pt2, Some(25_200.0), "largest first");

        // A 1:100 scale on the page: a point is 100/72 inches.
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut scales = session.scales().clone();
        let id = ScaleId::new();
        scales.set_scale(Scale::from_ratio(id, 100.0).unwrap());
        let bbox = markup_model::Rect::from_corners(Pt::new(0.0, 0.0), Pt::new(600.0, 800.0));
        scales.set_viewport(Viewport { id: ViewportId::new(), page: 0, name: String::new(), scale: id, whole_page: true, bbox });
        session.apply(Command::SetScales(scales));
        let legend = vec![rect(490.0, 690.0, 530.0, 720.0)];
        let groups = summary(&mut app, Filter { colour: red(Some(0.7)), exclude: legend, ..Filter::default() });
        let [plan] = &groups[..] else { panic!("{groups:?}") };
        let metres_per_point = 0.0254 / 72.0 * 100.0;
        assert!((plan.area_m2.unwrap() - 25_000.0 * metres_per_point * metres_per_point).abs() < 1e-6);
    }

    #[test]
    fn outlines_are_clean_polygons_with_areas_before_and_after() {
        let mut app = app_with_the_plan();
        let (_, shapes) = list(&mut app, Filter::default());
        let ids: Vec<String> = [0, 5, 4].iter().map(|&i| shapes[i].id.clone()).collect();
        let (found, next) = outlines(&mut app, ids.clone(), None).unwrap();
        assert_eq!(next, None);
        assert_eq!((found[0].painted_area_pt2, found[0].area_pt2, found[0].polygons.len()), (Some(20_000.0), Some(20_000.0), 1));
        assert_eq!(found[0].polygons[0].outer.len(), 4);
        let ring = &found[1];
        assert_eq!((ring.area_pt2, ring.polygons[0].holes.len()), (Some(2_400.0), 1), "even-odd: the hole is cut out");
        assert!(found[2].error.as_deref().unwrap().contains("isn't closed"), "a kerb line bounds no area");
        let direct = app.vector_outlines(1, &ids[..1], &OutlineOptions::default()).unwrap();
        assert_eq!(direct[0].cleaned.as_ref().unwrap().area, 20_000.0, "the function markups will call");
        let (first, next) = outlines(&mut app, ids.clone(), Some(5)).unwrap();
        assert_eq!((first.len(), next), (1, Some(1)), "stops at the point budget");
        let (too_big, _) = outlines(&mut app, vec![ids[1].clone()], Some(5)).unwrap();
        assert!(too_big[0].error.as_deref().unwrap().contains("max_points"));
    }

    fn combined(app: &mut App, ids: Vec<String>, options: OutlineOptions) -> std::result::Result<Vec<contract::Outline>, Error> {
        match read(app, V::Outlines { page: 1, ids, options, offset: 0, max_points: None })? {
            contract::Reply::Outlines { outlines, .. } => Ok(outlines),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn outlines_subtract_fills_painted_on_top_and_union_touching_ones() {
        let mut app = app_with_the_plan();
        let (_, shapes) = list(&mut app, Filter::default());
        let id = |order: usize| shapes.iter().find(|s| s.order == order).unwrap().id.clone();
        let subtract = OutlineOptions { subtract_above: true, ..OutlineOptions::default() };
        let found = combined(&mut app, vec![id(0)], subtract.clone()).unwrap();
        let pavement = &found[0];
        assert_eq!((pavement.before_pt2, pavement.subtracted_pt2, pavement.area_pt2), (Some(20_000.0), Some(1_200.0), Some(18_800.0)));
        assert_eq!((pavement.subtracted_ids.clone(), pavement.subtracted_count), (vec![id(3)], Some(1)), "the driveway; the touching red only meets an edge");
        assert_eq!(pavement.polygons[0].holes.len(), 1, "the driveway is inside it: a hole");
        // Limited to the plan's own red at 70%: the blue driveway stays.
        let reds = OutlineOptions { subtract_colours: vec![ColourFilter { hex: "#ff0000".into(), tolerance: None, opacity: Some(0.7) }], ..subtract.clone() };
        assert_eq!(combined(&mut app, vec![id(0)], reds).unwrap()[0].area_pt2, Some(20_000.0));
        // The same red at 70% touching it merges into one outline.
        let union = OutlineOptions { union: true, ..OutlineOptions::default() };
        let merged = combined(&mut app, vec![id(0), id(7)], union).unwrap();
        let [one] = &merged[..] else { panic!("{merged:?}") };
        assert_eq!((one.ids.clone(), one.polygons.len(), one.area_pt2), (vec![id(0), id(7)], 1, Some(25_000.0)));
        assert_eq!(one.polygons[0].outer.len(), 4, "one rectangle, the shared edge gone");
        let both = OutlineOptions { union: true, subtract_above: true, ..OutlineOptions::default() };
        assert_eq!(combined(&mut app, vec![id(0), id(7)], both).unwrap()[0].area_pt2, Some(23_800.0));
        let markups_call = app.vector_outlines(1, &[id(0)], &subtract).unwrap();
        assert_eq!(markups_call[0].cleaned.as_ref().unwrap().area, 18_800.0, "the function markups will call");
    }

    #[test]
    fn combining_options_are_checked() {
        let mut app = app_with_the_plan();
        let (_, shapes) = list(&mut app, Filter::default());
        let ids = vec![shapes[0].id.clone(), shapes[1].id.clone()];
        let colour = ColourFilter { hex: "#ff0000".into(), tolerance: None, opacity: None };
        let without_subtract = OutlineOptions { subtract_colours: vec![colour.clone()], ..OutlineOptions::default() };
        assert_eq!(combined(&mut app, ids.clone(), without_subtract).unwrap_err().code, ErrorCode::InvalidParameters);
        let below_anything = OutlineOptions { subtract_below: true, ..OutlineOptions::default() };
        assert_eq!(combined(&mut app, ids.clone(), below_anything).unwrap_err().code, ErrorCode::InvalidParameters);
        let too_many = OutlineOptions { subtract_above: true, subtract_colours: vec![colour; 9], ..OutlineOptions::default() };
        assert_eq!(combined(&mut app, ids.clone(), too_many).unwrap_err().code, ErrorCode::InvalidParameters);
        let union = OutlineOptions { union: true, ..OutlineOptions::default() };
        let paged = read(&mut app, V::Outlines { page: 1, ids, options: union, offset: 1, max_points: None });
        assert_eq!(paged.unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn ids_from_elsewhere_or_unknown_are_refused() {
        let mut app = app_with_the_plan();
        let file = app.doc.as_ref().unwrap().snapshot.file();
        let refused = |app: &mut App, id: String| outlines(app, vec![id], None).unwrap_err().code;
        assert_eq!(refused(&mut app, engine::shape_id(file, 1, 0)), ErrorCode::StaleDocument, "another page");
        assert_eq!(refused(&mut app, engine::shape_id(file ^ 1, 0, 0)), ErrorCode::StaleDocument, "another revision");
        assert_eq!(refused(&mut app, engine::shape_id(file, 0, 99)), ErrorCode::NotFound);
        assert_eq!(refused(&mut app, "pavement".into()), ErrorCode::InvalidParameters);
        assert_eq!(outlines(&mut app, Vec::new(), None).unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn guards_busy_reading_erasures_blank_sheets_and_missing_pages() {
        let mut app = app_with_the_plan();
        let first = app.execute_control(api::Request { command: api::Command::Vectors { request: V::Summary { page: 1, filter: Filter::default(), offset: 0, limit: None } }, target: None });
        assert_eq!(first.unwrap_err().code, ErrorCode::Busy, "the first read starts the page off the UI thread");
        assert_eq!(read(&mut app, V::List { fields: None, page: 9, filter: Filter::default(), offset: 0, limit: None }).unwrap_err().code, ErrorCode::InvalidParameters);
        assert_eq!(read(&mut app, V::List { fields: None, page: 2, filter: Filter::default(), offset: 0, limit: None }).unwrap_err().code, ErrorCode::Failed, "the snapshot has one page");
        app.doc.as_mut().unwrap().measurements = MeasureRead::Reading;
        let loading = app.execute_control(api::Request { command: api::Command::Vectors { request: V::List { fields: None, page: 1, filter: Filter::default(), offset: 0, limit: None } }, target: None });
        assert_eq!(loading.unwrap_err().code, ErrorCode::Busy, "scales are needed for metres");
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        let erasure = Erasure { page: 0, layer: None, region: vec![[90.0, 90.0], [140.0, 90.0], [140.0, 140.0]] };
        app.doc.as_mut().unwrap().session.apply(Command::Erase(erasure));
        assert_eq!(read(&mut app, V::List { fields: None, page: 1, filter: Filter::default(), offset: 0, limit: None }).unwrap_err().code, ErrorCode::Unavailable);
        app.sheets_mut(|a| {
            a.insert_blank(3, [300.0, 400.0]);
        });
        let blank = read(&mut app, V::List { fields: None, page: 4, filter: Filter::default(), offset: 0, limit: None }).unwrap();
        assert!(matches!(blank, contract::Reply::Shapes { ref shapes, .. } if shapes.is_empty()), "{blank:?}");
    }

    /// What each vector read costs on a private sample, through the control API
    /// as a client calls it. `KINETIC_VECTORS_SAMPLE` names the PDF (only read);
    /// the page is `page` in the JSON file `KINETIC_VECTORS_EXPECTATIONS` names
    /// (see `tests/vectors_takeoff.rs`). Times outlines for the largest fill group
    /// by area and the one with the most shapes.
    /// `cargo test --locked --lib control::vectors::tests::timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn timing_on_a_sample() {
        let (Ok(path), Ok(expectations)) = (std::env::var("KINETIC_VECTORS_SAMPLE"), std::env::var("KINETIC_VECTORS_EXPECTATIONS")) else {
            return println!("KINETIC_VECTORS_SAMPLE and KINETIC_VECTORS_EXPECTATIONS not set");
        };
        let expectations: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(expectations).unwrap()).unwrap();
        let page = expectations["page"].as_u64().expect("a one-based page") as u32;
        let mut app = app_with_the_plan();
        app.doc.as_mut().unwrap().snapshot = crate::document::Snapshot::new(std::fs::read(path).unwrap());
        let timed = |app: &mut App, name: &str, request: V| {
            let started = std::time::Instant::now();
            let reply = read(app, request).unwrap();
            println!("{name}: {:?}", started.elapsed());
            reply
        };
        let list_all = |limit| V::List { fields: None, page, filter: Filter::default(), offset: 0, limit: Some(limit) };
        timed(&mut app, "first read (extraction) and a list of 100", list_all(100));
        let contract::Reply::Summary { groups, .. } = timed(&mut app, "summary", V::Summary { page, filter: Filter::default(), offset: 0, limit: Some(200) }) else { panic!() };
        timed(&mut app, "list of 500", list_all(500));
        let fills: Vec<&contract::ColourGroup> = groups.iter().filter(|g| g.paint == Paint::Fill).collect();
        println!("{} groups, {} fill groups", groups.len(), fills.len());
        let largest = fills[0];
        let most_shapes = fills.iter().max_by_key(|g| g.count).unwrap();
        for group in [largest, *most_shapes] {
            let colour = Some(ColourFilter { hex: group.colour.clone().unwrap(), tolerance: Some(2), opacity: Some(group.opacity) });
            let filter = Filter { colour, paint: PaintFilter::Fills, ..Filter::default() };
            let contract::Reply::Shapes { shapes, .. } = read(&mut app, V::List { fields: None, page, filter, offset: 0, limit: Some(64) }).unwrap() else { panic!() };
            let ids: Vec<String> = shapes.iter().map(|s| s.id.clone()).collect();
            for union in [false, true] {
                let options = OutlineOptions { subtract_above: true, union, ..OutlineOptions::default() };
                let request = V::Outlines { page, ids: ids.clone(), options, offset: 0, max_points: Some(contract::MAX_POINTS) };
                let name = format!("outlines of {} {} fills, subtract_above, union {union}", ids.len(), group.colour.as_deref().unwrap());
                let contract::Reply::Outlines { outlines, next_offset, .. } = timed(&mut app, &name, request) else { panic!() };
                let errors: Vec<&str> = outlines.iter().filter_map(|o| o.error.as_deref()).collect();
                println!("  {} outlines, next {next_offset:?}, {} errors {:?}", outlines.len(), errors.len(), errors.first());
            }
        }
    }
}
