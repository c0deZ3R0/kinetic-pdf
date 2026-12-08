//! Vector contract - the fills and strokes a page's own drawing paints, for
//! tracing and takeoff without exporting the PDF.
//!
//! Plain request and reply data: listing shapes with colours and quantities, a
//! summary by colour, repeated symbols by example, and cleaned outlines for chosen shapes, optionally less
//! the fills painted over them or unioned (`OutlineOptions`). Read only. Shapes
//! are the page's own content as painted -- not text, images or annotations --
//! in painting order. Coordinates are PDF points in unrotated user space,
//! bottom-left origin, crop offsets included. Every list is bounded by the
//! limits below. No app state lives here.
//!
//! PATH: src/control/vectors.rs
//! CONSUMED BY: src/app/control/vectors.rs (execution), src/mcp/vectors.rs (tool),
//! src/control/mod.rs (wire format)
use super::{Paging, PdfRect};
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Shapes per `list` page when no limit is given.
pub const DEFAULT_SHAPES: u32 = 100;
/// Largest `limit` for `list`.
pub const MAX_SHAPES: u32 = 500;
/// Colour groups per `summary` page when no limit is given, and the largest limit.
pub const DEFAULT_GROUPS: u32 = 50;
pub const MAX_GROUPS: u32 = 200;
/// Most ids in one `outlines` request.
pub const MAX_IDS: usize = 64;
/// Points per `outlines` reply when no budget is given, and the largest budget.
pub const DEFAULT_POINTS: u32 = 5_000;
pub const MAX_POINTS: u32 = 50_000;
/// Most rectangles in `exclude`.
pub const MAX_EXCLUDED: usize = 16;
/// Ids of a group's shapes given in a summary.
pub const GROUP_SAMPLE: usize = 5;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The shapes a page's drawing paints, in painting order (a later shape is
    /// drawn over an earlier one), in pages of `limit` shapes (default 100, max
    /// 500). Ids are valid for this page of this file revision only.
    List {
        /// One-based displayed page.
        page: u32,
        #[serde(default)]
        filter: Filter,
        /// Return only these shape fields. Omit for the full shape.
        #[serde(default)]
        fields: Option<Vec<ShapeField>>,
        /// Zero-based shape offset; use `next_offset` from the previous reply.
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Find repeated symbols, reporting centres in pages (default 100, maximum 500)
    /// and counts for all matching size variants, not just the example's size.
    Matches {
        page: u32,
        example: Example,
        #[serde(default)]
        options: MatchOptions,
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// The page's shapes grouped by paint (fill or stroke), colour and opacity:
    /// how many, their total area or length, where they are, and a few ids. Groups
    /// come largest first, in pages of `limit` (default 50, max 200). Use it to
    /// find "the pink fill" in one call, then list or outline that colour.
    Summary {
        /// One-based displayed page.
        page: u32,
        #[serde(default)]
        filter: Filter,
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Simple, non-crossing outlines for up to 64 shapes by id: each polygon an
    /// outer ring (anticlockwise) and its holes (clockwise), valid as an area
    /// markup's outline and cutouts. Repeated points, moves that go nowhere and
    /// hairline self-crossings are cleaned, and the area before and after is given
    /// so you can see what cleaning removed. With `options`, fills painted on top
    /// can be taken away and the shapes merged into one outline; otherwise shapes
    /// whose separate rings overlap are reported, not merged. Replies stop at
    /// `max_points` points (default 5,000, max 50,000); continue from `next_offset`.
    Outlines {
        /// One-based displayed page the ids were listed on.
        page: u32,
        ids: Vec<String>,
        #[serde(default)]
        options: OutlineOptions,
        /// Index into `ids` to start from. Not with `union`, which takes every id at once.
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        max_points: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShapeField { Id, Order, Fill, Stroke, Bounds, AreaPt2, AreaM2, LengthPt, LengthM, Rings, Clipped, OffPage }

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(untagged, deny_unknown_fields)]
pub enum Example {
    /// One or two example shapes on this page, from the same revision.
    Ids { ids: Vec<String> },
    /// A box fully containing the symbol's paths (1–8), but no other paths.
    Region { region: PdfRect },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MatchOptions {
    /// Largest difference in position, in PDF points (default 0.25; maximum 5).
    pub tolerance_pt: Option<f64>,
    /// Also look for reflected copies, in addition to the four right-angle rotations.
    #[serde(default)]
    pub mirror: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Variant {
    /// Size relative to the template (rounded to the nearest percent).
    pub percent: u32,
    /// Actual scale range inside this percent bin, so even sub-percent differences remain visible.
    pub min_scale: f64,
    pub max_scale: f64,
    pub count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Symbol {
    pub centre: [f32; 2],
    pub scale: f64,
    pub percent: u32,
}

impl Request {
    /// Every operation only reads.
    pub fn mutates(&self) -> bool {
        false
    }
}

/// Which shapes a `list` or `summary` covers. Every condition given must hold.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// Only shapes whose bounds overlap this rectangle.
    #[serde(default)]
    pub region: Option<PdfRect>,
    /// Leave out shapes lying wholly inside any of these rectangles (up to 16),
    /// such as a legend's swatches drawn in the same colours as the plan.
    #[serde(default)]
    pub exclude: Vec<PdfRect>,
    #[serde(default)]
    pub paint: PaintFilter,
    /// Only shapes in this colour: the fill colour, or the stroke colour for a
    /// shape that is only stroked (or with `paint: strokes`).
    #[serde(default)]
    pub colour: Option<ColourFilter>,
    /// Only fills painting at least this many square points.
    #[serde(default)]
    pub min_area_pt2: Option<f64>,
    /// Inclusive bounds width range in PDF points (min and max independently optional).
    #[serde(default)]
    pub width_pt: Range,
    /// Inclusive bounds height range in PDF points.
    #[serde(default)]
    pub height_pt: Range,
    /// Inclusive stroke length range in PDF points; excludes unstroked paths when set.
    #[serde(default)]
    pub length_pt: Range,
    /// Include shapes wholly outside the visible page (crop box). Off by default.
    #[serde(default)]
    pub off_page: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PaintFilter {
    /// Filled shapes and stroked shapes.
    #[default]
    All,
    /// Filled shapes, whether also stroked or not.
    Fills,
    /// Stroked shapes, whether also filled or not.
    Strokes,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ColourFilter {
    /// `#rrggbb`, as replies give colours.
    pub hex: String,
    /// Largest difference allowed in each of red, green and blue, 0 to 255.
    /// Default 8.
    #[serde(default)]
    pub tolerance: Option<u8>,
    /// Only this opacity, 0 to 1, within 0.02. The same colour at different
    /// opacities often means different things.
    #[serde(default)]
    pub opacity: Option<f32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Fill {
    /// `#rrggbb`; absent for a pattern or a colour that couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    pub opacity: f32,
    pub rule: FillRule,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Stroke {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    pub opacity: f32,
    pub width_pt: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Shape {
    pub id: String,
    /// Painting order: higher is drawn over lower.
    pub order: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Stroke>,
    pub bounds: PdfRect,
    /// Area its fill paints by its fill rule, in square points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_pt2: Option<f64>,
    /// The same in square metres, where the page has a scale at the shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    /// Length its stroke runs, in points, and in metres where scaled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_m: Option<f64>,
    /// Subpaths (rings) as drawn, before cleaning.
    pub rings: usize,
    /// A clip hides part of it: what shows is less than its outline.
    #[serde(default, skip_serializing_if = "is_false")]
    pub clipped: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub off_page: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Paint {
    Fill,
    Stroke,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ColourGroup {
    pub paint: Paint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    pub opacity: f32,
    pub count: usize,
    /// Fills: total painted area. Strokes: total length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_pt2: Option<f64>,
    /// Present only when every shape in the group is on a scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_m: Option<f64>,
    /// Around every shape in the group.
    pub bounds: PdfRect,
    /// The first few shapes, in painting order.
    pub sample_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Polygon {
    pub outer: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
}

/// What cleaning changed.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Repairs {
    pub duplicate_points: usize,
    pub spikes: usize,
    pub degenerate_rings: usize,
    pub crossings_split: usize,
    pub redundant_rings: usize,
    /// Polygons under 0.1 pt² dropped, and their area in all.
    pub slivers: usize,
    pub sliver_area_pt2: f64,
    /// Hole corners moved 1/1024 pt into their hole where two rings met at a point.
    pub points_parted: usize,
}

/// Most colours `subtract_colours` takes.
pub const MAX_SUBTRACT_COLOURS: usize = 8;
/// Fills painted on top that one outline may have taken away, at most.
pub const MAX_SUBTRACTED: usize = 2_000;
/// Points one combined outline takes in at most, its shapes and what is taken away together.
pub const MAX_COMBINED_POINTS: usize = 200_000;
/// Ids of subtracted shapes given with an outline.
pub const SUBTRACTED_SAMPLE: usize = 50;

/// How outlines go beyond cleaning. The default only cleans each shape.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OutlineOptions {
    /// Take away fills painted later than each shape (drawn over it), where they
    /// overlap: what actually shows, such as a footpath less the driveways drawn
    /// on it. At most 2,000 such fills per outline and 200,000 points in all.
    #[serde(default)]
    pub subtract_above: bool,
    /// Also take away fills in `subtract_colours` painted earlier (beneath). Use
    /// it where a translucent shape was drawn over another item measured on its
    /// own, such as concrete drawn over driveways. Needs `subtract_colours`:
    /// what lies beneath includes the page's background.
    #[serde(default)]
    pub subtract_below: bool,
    /// Take away only fills in these colours (up to 8). Empty takes away any fill
    /// painted above; `subtract_below` needs at least one.
    #[serde(default)]
    pub subtract_colours: Vec<ColourFilter>,
    /// Merge every id into one outline: touching or overlapping shapes become one
    /// polygon. Also resolves a shape whose own rings overlap.
    #[serde(default)]
    pub union: bool,
}

impl OutlineOptions {
    /// Whether shapes are combined rather than only cleaned.
    pub fn combines(&self) -> bool {
        self.subtract_above || self.subtract_below || self.union
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Outline {
    /// The shapes outlined: one, or every id given with `union`.
    pub ids: Vec<String>,
    /// The area painted as drawn, by the fill rule (fills only), summed over `ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub painted_area_pt2: Option<f64>,
    /// When combining: the area of the shapes merged, before anything was taken away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_pt2: Option<f64>,
    /// When combining: the area fills painted on top took away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtracted_pt2: Option<f64>,
    /// The fills painted on top whose bounds overlap these shapes' and were taken
    /// away where they cover them: the first 50, in painting order, and how many.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtracted_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtracted_count: Option<usize>,
    /// The area of `polygons`: after cleaning, and after subtraction if asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_pt2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub polygons: Vec<Polygon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repairs: Option<Repairs>,
    /// Why no outline could be made; the other fields are then absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Facts about the page read, given with every reply.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PageFacts {
    pub page: u32,
    /// The visible page (crop box within media box).
    pub page_bounds: PdfRect,
    /// The page had more than 200,000 paths or 4,000,000 points; only the first are read.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Drawing content that wasn't followed and may hide or alter shapes, with counts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_read: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Matches { facts: PageFacts, paging: Paging, variants: Vec<Variant>, matches: Vec<Symbol> },
    Projected { facts: PageFacts, paging: Paging, shapes: Vec<serde_json::Value> },
    Shapes { facts: PageFacts, paging: Paging, shapes: Vec<Shape> },
    Summary { facts: PageFacts, paging: Paging, groups: Vec<ColourGroup> },
    Outlines { facts: PageFacts, outlines: Vec<Outline>, #[serde(default, skip_serializing_if = "Option::is_none")] next_offset: Option<usize> },
}

fn is_false(value: &bool) -> bool {
    !*value
}
