//! Markup contract for measurement, document automation, Markdown reports and live drawing views.
//!
//! Plain request and reply data for one area: live property reads and selective copies,
//! and everything drawn over a page (measurements,
//! shapes, text boxes, highlights and drawings held the older way). Listing with quantities and totals,
//! bulk placement and replacement (one undo step, with `validate_only`), bulk edits and geometry
//! changes, deletion, selection and copying for the user, the Quantities table and its CSV
//! export, and a single-shape preview, commit and discard. Areas can be placed
//! straight from vector outlines and counts from repeated symbol matches. Coordinates are PDF
//! points in unrotated user space, except measured text bounds local to the box.
//! Every list and batch is bounded by the limits below. No app state lives here.
//!
//! PATH: src/control/markups.rs
//! CONSUMED BY: src/app/control/markups.rs (execution), src/mcp/markups.rs and
//! src/mcp/presets.rs (tools), src/control/mod.rs (wire format)
use super::{Paging, PdfRect};
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Filter aliases: `kind` reports item names; tool names filter by how an
/// item was drawn. Both discovery and validation use this table.
pub const FILTER_KINDS: &[&str] = &["length", "polylength", "area", "perimeter", "count", "angle", "radius", "diameter", "volume", "text", "cloud", "highlight", "pen", "box", "ellipse", "polygon", "line", "arrow", "clip", "drawing", "pin", "measure.length", "measure.polylength", "measure.area", "measure.count", "measure.angle", "measure.radius", "measure.diameter", "text.box", "text.markdown", "text.callout", "draw.pen", "draw.rectangle", "draw.ellipse", "draw.polygon", "draw.line", "draw.arrow"];

#[cfg(feature = "mcp")]
fn kinds_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type":"array", "items":{"type":"string", "enum":FILTER_KINDS}})
}

/// Stable markup row ids or a snapshot of the current markup selection at dispatch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum Ids { Explicit(Vec<String>), Selected(Selection) }

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Selection { CurrentSelection }

impl From<Vec<String>> for Ids { fn from(ids: Vec<String>) -> Self { Self::Explicit(ids) } }

/// Items per `list` page when no limit is given.
pub const DEFAULT_ITEMS: u32 = 100;
/// Largest `limit` for `list` and `quantities`.
pub const MAX_ITEMS: u32 = 500;
/// Most items in one `place`, `edit` or `reshape` batch.
pub const MAX_BATCH: usize = 200;
/// Most vertices across one `place` or `reshape` batch.
pub const MAX_VERTICES: usize = 20_000;
/// Most ids in one `delete` or `select`.
pub const MAX_IDS: usize = 500;
/// Most groups in a totals breakdown.
pub const MAX_GROUPS: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// List what is drawn over the pages: measurements, shapes and text boxes with
    /// their quantities, highlights, and drawings held the older way, in pages of
    /// `limit` items (default 100, max 500, and a 64 KiB response budget). Pins are
    /// listed by the pins area.
    List {
        /// One-based displayed page; omit for every page.
        #[serde(default)]
        page: Option<u32>,
        /// Requires `page`: only items whose extent overlaps this rectangle.
        #[serde(default)]
        region: Option<PdfRect>,
        /// Layer id or path, as the layers area's `list` gives them.
        #[serde(default)]
        layer: Option<String>,
        /// Item kinds such as `area`, `count`, `box`, `highlight` or `drawing` (held
        /// the older way), or tool kinds such as `measure.area` or `draw.rectangle`.
        /// Each row's `kind` is the item name; tool names are filter aliases. Any one matches; empty means all.
        #[serde(default)]
        #[cfg_attr(feature = "mcp", schemars(schema_with = "kinds_schema"))]
        kinds: Vec<String>,
        /// Exact preset name (the Name column a saved preset writes).
        #[serde(default)]
        preset: Option<String>,
        /// Case-insensitive text the description (label) contains.
        #[serde(default)]
        label: Option<String>,
        /// Include each item's vertices. Off by default to keep replies small.
        #[serde(default)]
        vertices: bool,
        /// Also total every matching item (not just this page of results) by group.
        #[serde(default)]
        totals: Option<GroupBy>,
        /// Zero-based item offset; use `next_offset` from the previous reply.
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Inspect any Markdown frame: ordered IDs, source owner first, and unresolved overflow.
    MarkdownFlow { id: String },
    /// Named document fields, bound text frame IDs and master name to ordered member IDs.
    DocumentAutomation,
    /// Inspect local drawing frame names, source IDs, linked views and missing references. Wait for ready before placing or saving.
    DrawingFrames,
    /// Name or rename the area inside an existing rectangle. Old names remain aliases. Embed it in Markdown on its own line as ![[#frame=Name]].
    DefineFrame { id: String, name: String, #[serde(default)] validate_only: bool },
    /// Convert a separate destination rectangle to a linked view of a named drawing. Use reshape to move, scale or rotate the view.
    PlaceFrame { id: String, name: String, #[serde(default)] validate_only: bool },
    /// Detach a linked view as a static snapshot or remove a source definition.
    DetachFrame { id: String, #[serde(default)] validate_only: bool },
    /// Bind optional additional standalone text/Markdown frame IDs and update all bound frames atomically. Use {{key}}, {{page}} and {{pages}} in source. reset clears prior values before applying the patch.
    SetFields {
        #[serde(default)] ids: Vec<String>,
        #[serde(default)] values: std::collections::BTreeMap<String, String>,
        #[serde(default)] reset: bool,
        #[serde(default)] validate_only: bool,
    },
    /// Publish a named master from one editable markup ID to additional one-based sheets and refresh existing members. Keep physical size and nearest-edge margins. detach:true detaches only the given member.
    ApplyMaster { id: String, #[serde(default)] name: String, #[serde(default)] sheets: Vec<u32>, #[serde(default)] detach: bool, #[serde(default)] validate_only: bool },
    /// Link in explicit reading order. Include the head first and all existing members, followed by empty text.markdown frames on the same or later sheets. Insert <!-- pagebreak --> on a line by itself for a new sheet.
    LinkMarkdown { ids: Vec<String>, #[serde(default)] validate_only: bool },
    /// Insert an editable Markdown report into the current document after a one-based sheet (zero prepends; omitted appends). Optional page size and uniform margin in points, named theme or inline css. Validate before editing. Saving is separate.
    MarkdownReport {
        source: String, after: Option<usize>, size: Option<[f32;2]>, margin: Option<f32>, theme: Option<String>, css: Option<String>,
        #[serde(default)] validate_only: bool,
    },
    /// Detach the entire chain. Keep its full source on the first frame, leaving empty continuation boxes.
    UnlinkMarkdown { id: String, #[serde(default)] validate_only: bool },
    /// Append one continuation sheet after the last frame, or enough sheets to fit with automatic:true. Default size matches the last sheet; margin defaults to 48pt. Validate first to see the page count.
    ContinueMarkdown { id: String, margin: Option<f32>, size: Option<[f32; 2]>, #[serde(default)] automatic: bool, #[serde(default)] validate_only: bool },
    /// Built-in and user Markdown stylesheets and the default for new documents.
    ListThemes,
    /// Apply a named Markdown theme, or supply inline css. Choose ids/current_selection OR document:true for all frames including future frames. One undo step.
    ApplyTheme { name: String, css: Option<String>, ids: Option<Ids>, #[serde(default)] document: bool, #[serde(default)] validate_only: bool },
    /// Explicitly save a named Markdown theme in the user profile, not the PDF. Set replace to overwrite. Supports body, p, h1–h6, li, blockquote, code, th, td; font-family, font-size (pt), font-weight, font-style, line-height, margin-bottom (pt), color (#RRGGBB).
    SaveTheme { name: String, css: String, #[serde(default)] replace: bool, #[serde(default)] make_default: bool, #[serde(default)] validate_only: bool },
    /// Measure a proposed text.markdown, text.box or text.callout placement without editing. Bounds are [left,top,right,bottom] in points from the box's top left, y down, before clipping.
    MeasureText { item: Placement },
    /// Read live edit-shaped properties for 1–16 ids, or the current selection if ids is omitted.
    /// Optional fields are edit paths, e.g. settings.style.fill, settings.style.fill_opacity,
    /// settings.text.align, depth_m, slope_degrees. Unknown paths are refused; known
    /// but inapplicable paths are reported as absent on each item.
    Properties { ids: Option<Ids>, #[serde(default)] fields: Vec<String>,
        /// True returns only id, values and mixed/absent paths; omit repeated capability lists.
        #[serde(default)] compact: bool },
    /// Apply only the named live properties from one source to 1–200 other ids as one undo step.
    /// Width alone needs matching units; to change units, name width_unit too and use a destination that accepts it.
    CopyProperties { source: String, ids: Ids, fields: Vec<String>, #[serde(default)] validate_only: bool },
    /// Place up to 200 items (20,000 vertices in all) as one undoable edit. Every
    /// item is checked first; if any fails, nothing is placed and the error lists
    /// each failure. With `validate_only`, report per-item results and change nothing.
    Place {
        items: Vec<Placement>,
        #[serde(default)]
        validate_only: bool,
    },
    /// Replace up to 500 existing ids with a placement batch as one undo step.
    /// Returns the totals of the removed items and of the new items, also on a valid dry run.
    Replace { ids: Ids, items: Vec<Placement>, #[serde(default)] validate_only: bool },
    /// Change up to 200 items by id as one undoable edit. All or nothing, as `place`.
    Edit {
        items: Vec<Edit>,
        #[serde(default)]
        validate_only: bool,
    },
    /// Change the geometry of up to 200 items by id as one undoable edit, with the
    /// same validity rules as placement. All or nothing, as `place`.
    Reshape {
        items: Vec<Reshape>,
        #[serde(default)]
        validate_only: bool,
    },
    /// Align on a one-based displayed sheet. Groups move as units. Use selection, page, or key (key_id must belong to the selection). Distribution requires three objects and no key.
    Align { ids: Ids, page: u32, mode: Alignment, #[serde(default)] reference: AlignReference, key_id: Option<String>, #[serde(default)] validate_only: bool },
    /// Group editable same-page markups as one undoable edit. Includes all members of touched groups.
    Group { ids: Ids },
    /// Dissolve each touched group, keeping members editable, in place and in order.
    Ungroup { ids: Ids },
    /// Delete up to 500 items by id, any kind `list` gives, as one undoable edit.
    Delete { ids: Ids },
    /// Pick out up to 500 items for the user, as clicking them would; not a document
    /// edit. Items on hidden or locked layers are skipped. `reveal` scrolls to the first.
    Select {
        ids: Ids,
        #[serde(default)]
        reveal: bool,
    },
    /// Copy up to 500 items on one page to the clipboard, as Ctrl+C does, to put
    /// down with `kinetic_content` `paste` on any page or at a point. Measurements,
    /// shapes and drawings this session made can be copied; highlights and drawings
    /// the file holds cannot. Not a document edit.
    Copy { ids: Ids },
    /// The Quantities table's rows as the panel shows them (grouped and ordered as
    /// the user has it), in pages of `limit` rows (default 100, max 500).
    Quantities {
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Write the Quantities table as CSV to an absolute `.csv` path. Refuses to
    /// replace an existing file unless `overwrite` is true. Does not change the PDF.
    ExportCsv {
        path: String,
        #[serde(default)]
        overwrite: bool,
    },
    /// Check one placement and show it to the user as a guide, without editing.
    /// Replaces any earlier preview. Commit it with its id and the same target.
    Preview { item: Placement },
    /// Apply the current preview as one undoable edit.
    Commit { preview: String },
    /// Drop the current preview.
    Discard,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Alignment { Left, CenterX, Right, Top, CenterY, Bottom, DistributeHorizontal, DistributeVertical }

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AlignReference { #[default] Selection, Page, Key }

impl Request {
    /// Document writes: they need the latest target and may be wrapped in `once`.
    /// A `validate_only` batch changes nothing, so it is not a write.
    pub fn mutates(&self) -> bool {
        match self {
            Request::DrawingFrames | Request::DocumentAutomation | Request::ListThemes | Request::MarkdownFlow { .. } => false,
            Request::DefineFrame { validate_only, .. } | Request::PlaceFrame { validate_only, .. } | Request::DetachFrame { validate_only, .. } |
            Request::SetFields { validate_only, .. } | Request::ApplyMaster { validate_only, .. } |
            Request::LinkMarkdown { validate_only, .. } | Request::MarkdownReport { validate_only, .. } | Request::UnlinkMarkdown { validate_only, .. } | Request::ContinueMarkdown { validate_only, .. } |
            Request::SaveTheme { validate_only, .. } | Request::ApplyTheme { validate_only, .. } |
            Request::Align { validate_only, .. } | Request::CopyProperties { validate_only, .. } | Request::Place { validate_only, .. } | Request::Replace { validate_only, .. } | Request::Edit { validate_only, .. } | Request::Reshape { validate_only, .. } => !validate_only,
            Request::Group { .. } | Request::Ungroup { .. } | Request::Delete { .. } | Request::Commit { .. } | Request::ExportCsv { .. } => true,
            Request::MeasureText { .. } | Request::Properties { .. } | Request::List { .. } | Request::Select { .. } | Request::Copy { .. } | Request::Quantities { .. } | Request::Preview { .. } | Request::Discard => false,
        }
    }

    /// Whether answering needs a page's vector shapes, which are read in the
    /// background the first time: the app answers `busy` until then.
    pub fn reads_vectors(&self) -> bool {
        match self {
            Request::Place { items, .. } | Request::Replace { items, .. } => items.iter().any(|item| matches!(item.anchor, Anchor::VectorShapes { .. } | Anchor::VectorMatches { .. })),
            _ => false,
        }
    }

    /// Writes and render-pixel anchors need a target.
    pub fn requires_target(&self) -> bool {
        let render_anchor = |item: &Placement| matches!(item.anchor, Anchor::RenderPixels { .. });
        match self {
            Request::Preview { item } | Request::MeasureText { item } => render_anchor(item),
            Request::Place { items, .. } | Request::Replace { items, .. } => self.mutates() || items.iter().any(render_anchor),
            _ => self.mutates(),
        }
    }
}

/// Live item values use the edit payload's field names, nesting and units.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LiveProperties {
    pub id: String,
    /// Requested single values only. JSON null is a value, not an absent path.
    pub values: serde_json::Value,
    /// All readable paths for this item, including mixed fields.
    pub supported_fields: Vec<String>,
    /// Legacy item-level appearance editability, before document-wide guards.
    /// Use writable_fields to check individual paths.
    pub writable: bool,
    /// All paths this item can take as an edit/copy destination. Document-wide
    /// edit guards still apply; a mixed path may accept one explicit value.
    #[serde(default)]
    pub writable_fields: Vec<String>,
    /// Reshape change tags supported by this item's current geometry and layer.
    #[serde(default)]
    pub geometry_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixed_fields: Vec<String>,
    /// Paths explicitly requested that are not readable on this item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent_fields: Vec<String>,
}

/// Compact live-property response, retaining the difference between null, absent and mixed.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PropertyValues {
    pub id: String,
    pub values: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixed_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent_fields: Vec<String>,
}

/// A saved preset, by the group and name `list_tools` or `save_preset` gives.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PresetRef {
    pub name: String,
    #[serde(default)]
    pub group: String,
}

/// Where a placement goes on its page.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "space", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    /// Unrotated PDF points, bottom-left origin, inside the visible page.
    PdfPoints { points: Vec<[f32; 2]> },
    /// Explicit PDF-space points anywhere around the owning sheet, including across gaps or below the last sheet. Off-page work stays in the file but does not print. Show with workspace set_layout side_by_side:false.
    ScratchpadPoints { points: Vec<[f32; 2]> },
    /// Fractions 0 to 1 of the page as displayed: top-left origin, rotation and
    /// crop box applied.
    PageFractions { points: Vec<[f32; 2]> },
    /// Absolute top-left pixel coordinates on an earlier `render_page` image of
    /// this same displayed sheet. Needs the current document target.
    RenderPixels { render_id: String, points: Vec<[f64; 2]> },
    /// Exact, case-sensitive quote in the page's selectable text; one-based
    /// occurrence. Highlights only.
    Text { quote: String, occurrence: u32 },
    /// Highlight bands in PDF points, such as search `quads` or text line and word
    /// `bounds` from the reads, each inside the visible page. Highlights only.
    Quads { quads: Vec<PdfRect> },
    /// The outlines of filled or closed shapes that `kinetic_read_vectors` listed on
    /// this page (1 to 64 ids), traced exactly as its `outlines` gives them, so no
    /// coordinates pass through the caller. Area measurements only; `place` only
    /// (not `preview`). Each polygon becomes one area with its holes as cutouts.
    VectorShapes {
        ids: Vec<String>,
        /// As for `outlines`: take away fills painted on top, limit that by colour,
        /// or merge every id into one outline.
        #[serde(default)]
        options: super::vectors::OutlineOptions,
        /// Append a one-based polygon number to the description of each resulting area.
        #[serde(default)]
        numbered: bool,
    },
    /// Count the centres found by vectors `matches` without sending points back.
    /// Omit percent for all sizes or use one reported percent variant. Place/replace only.
    VectorMatches { example: super::vectors::Example, #[serde(default)] options: super::vectors::MatchOptions, percent: Option<u32> },
}

impl Anchor {
    /// Points the anchor supplies, for batch vertex limits. A text quote has none,
    /// and vector shapes are counted once traced.
    pub fn vertex_count(&self) -> usize {
        match self {
            Anchor::PdfPoints { points } | Anchor::ScratchpadPoints { points } | Anchor::PageFractions { points } => points.len(),
            Anchor::RenderPixels { points, .. } => points.len(),
            Anchor::Text { .. } => 0,
            Anchor::Quads { quads } => quads.len() * 2,
            Anchor::VectorShapes { .. } | Anchor::VectorMatches { .. } => 0,
        }
    }
}

/// One thing to place: a built-in tool kind or a saved preset, on a page.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// Override the Name column for the new item (not the text body or description).
    pub name: Option<String>,
    /// Partial preset settings applied before the explicit name and colour overrides. For text.markdown, settings.markdown_theme accepts {name, css?}; omit css to use a saved or built-in style.
    pub settings: Option<serde_json::Value>,
    /// Built-in tool kind from workspace `list_tools`, such as `measure.area`, `draw.rectangle`,
    /// `text.box`, `highlight` or `pin`; use `text.markdown` with Markdown source in `label` and two opposite corners for an editable Markdown frame. Other kinds: keeps current style, layer and measurement settings,
    /// but starts with blank name, description, status and item code.
    /// Supply `kind`, `preset`, or both when they agree.
    #[serde(default)]
    pub kind: Option<String>,
    /// Saved preset whose settings (style, name, description, layer) are used.
    #[serde(default)]
    pub preset: Option<PresetRef>,
    /// One-based displayed sheet.
    pub page: u32,
    /// Rectangle, ellipse: opposite corners. Line, arrow, length, radius (centre
    /// first), diameter: two ends. Area: outline vertices (3 or more, not crossing).
    /// Angle: arm, vertex, arm. Count: each mark. Pen, polylength: the path. Text box:
    /// opposite corners; callout: corners then arrow tip. Pin: one point.
    /// Highlight: a text quote, quads, or two box corners.
    pub anchor: Anchor,
    /// Text for a text box (required); the name of a pin; a highlight's note;
    /// otherwise the item's description. Empty keeps the preset's description.
    #[serde(default)]
    pub label: String,
    /// RGB from 0 to 1 instead of the tool's or preset's colour (its stroke).
    #[serde(default)]
    pub colour: Option<[f32; 3]>,
}

/// Changes to one item. Omitted fields are left as they are. A preset is applied
/// first, then `settings`, then the other fields.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Edit {
    /// Id from `list`. Highlights and drawings held the older way take `label`
    /// (their note) and `author`, and for drawings this session made, `name`,
    /// `settings` and `preset`; a highlight's `settings` may change only `style.stroke`.
    pub id: String,
    /// Apply this saved preset's style, name, description, item code and depth.
    #[serde(default)]
    pub preset: Option<PresetRef>,
    /// Patch the item's settings in the `save_preset` settings schema, for example
    /// {"style":{"stroke":[0,0,1],"width":2}} or {"text":{"format":{"size":14}}}. Only
    /// the fields given change; validated as presets are. Use `depth_m`, `slope_degrees`
    /// and `layer` for those, not this.
    #[serde(default)]
    pub settings: Option<serde_json::Value>,
    /// Replace an existing Markdown box's source, without altering its frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_source: Option<String>,
    /// Description column, the text a takeoff is priced by.
    #[serde(default)]
    pub label: Option<String>,
    /// Name column.
    #[serde(default)]
    pub name: Option<String>,
    /// Author column: whose the item is.
    #[serde(default)]
    pub author: Option<String>,
    /// Bill-of-quantities item code; empty clears it.
    #[serde(default)]
    pub item_code: Option<String>,
    /// Move to this layer (id or path). Both layers must be visible and unlocked.
    #[serde(default)]
    pub layer: Option<String>,
    /// Areas and volumes: depth in metres, which makes an area a volume; 0 clears
    /// it, making it an area again.
    #[serde(default)]
    pub depth_m: Option<f64>,
    /// Lengths and areas: the slope the surface lies on, in degrees from 0 to 89;
    /// 0 clears it.
    #[serde(default)]
    pub slope_degrees: Option<f64>,
}

/// A geometry change to one item.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Reshape {
    /// Id from `list`. A drawing held the older way that this session made can be
    /// moved or given new points; highlights cannot.
    pub id: String,
    /// One-based displayed sheet showing the item; anchors are read on it.
    pub page: u32,
    pub change: GeometryChange,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GeometryChange {
    /// New points, as a placement of the item's own kind takes them. An area
    /// keeps its cutouts, which must still lie inside it.
    Replace { anchor: Anchor },
    /// Move the whole item by this offset in PDF points. It must stay on the page.
    Move { by: [f32; 2] },
    /// Clip only: set absolute uniform paper scale, holding this destination PDF point fixed.
    SetScale { scale: f64, about: [f64; 2] },
    /// Clip only: set the art x-axis to this absolute counterclockwise angle from
    /// destination PDF +x, keeping the destination PDF point `about` fixed.
    SetRotation { degrees: f64, about: [f64; 2] },
    /// Ungrouped clip only: set the visible source rectangle [left, bottom,
    /// right, top] in source points. Must lie within source_size; the original
    /// source stays in the clip so a later reshape can reveal it again.
    SetCrop { crop: [f64; 4] },
    /// Areas and volumes: cut this outline (3 or more points) out of the area.
    AddCutout { anchor: Anchor },
    /// Areas and volumes: remove cutout `number` (one-based, as listed).
    RemoveCutout { number: u32 },
    /// Counts: add these marks.
    AddMarks { anchor: Anchor },
}

/// What totals are grouped by.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    Preset,
    Layer,
    Page,
    Kind,
}

/// What a measurement measures, in metres, square metres, cubic metres and
/// degrees. Only the fields its kind gives are present.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Quantities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perimeter_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_m3: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diameter_m: Option<f64>,
    /// The page has no scale, so lengths, areas and volumes are not known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncalibrated: bool,
}

impl Quantities {
    /// Nothing measured: highlights, older drawings and shapes that only draw.
    pub fn is_empty(&self) -> bool {
        *self == Quantities::default()
    }
}

/// One listed item.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Item {
    /// `KPDF-…` for measurements, shapes and text boxes; a number for highlights
    /// and drawings held the older way.
    pub id: String,
    /// Structural group shared by members on the same page, not a markup target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Original, unrendered text for editable Markdown boxes only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_source: Option<String>,
    /// Source owner for linked Markdown frames. Read markdown_flow for order and overflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_head: Option<String>,
    /// Embedded CSS snapshot. Absence on a Markdown frame means the Kinetic default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_theme: Option<Box<markup_model::text::MarkdownTheme>>,
    /// First displayed sheet showing it; absent when no sheet does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// What it is: `area`, `count`, `rectangle`, `text`, ...
    pub kind: String,
    /// The tool that draws it, such as `measure.area`, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Name column: the preset name for items placed with a preset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Description column (a text box's own words for text).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_code: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    /// Layer id and path; absent for highlights and older drawings, which have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_path: Option<String>,
    /// The file already draws it (highlights and older drawings): its look, place
    /// and shape stay; its note and author can change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub file_drawn: bool,
    /// Extent of its geometry, rounded outward; a location, not a highlight quad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<PdfRect>,
    /// Absent for items that measure nothing.
    #[serde(default, skip_serializing_if = "Quantities::is_empty")]
    pub quantities: Quantities,
    /// Why it has no trustworthy quantity, as the Quantities panel says it (for
    /// example a self-crossing outline). Absent when it measures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Placed clip points per source point along the art x-axis (unchanged by cropping).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_scale: Option<f64>,
    /// Absolute counterclockwise orientation of clip-art +x in destination PDF space, in [0, 360).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_rotation_degrees: Option<f64>,
    /// Full source dimensions in points, including anything hidden by the crop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_size: Option<[f64; 2]>,
    /// Current visible source rectangle in source points, [left, bottom, right, top].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slope_degrees: Option<f64>,
    /// Outline first, then each cutout (areas) or each ink stroke; only on request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertices: Option<Vec<Vec<[f64; 2]>>>,
}

/// Sums over one group. Uncalibrated or invalid items are counted in `excluded`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Total {
    pub group: String,
    pub included: usize,
    pub excluded: usize,
    pub length_m: f64,
    pub area_m2: f64,
    pub perimeter_m: f64,
    pub volume_m3: f64,
    pub count: u64,
}

/// Quantities of the replaced or proposed measurements. Plan area in PDF square
/// points remains comparable even without a page scale.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReplacementTotal {
    pub plan_area_pt2: f64,
    #[serde(flatten)]
    pub measured: Total,
}

/// One row of the Quantities table.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Row {
    /// The heading the row is filed under; empty when the table is not grouped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    pub id: String,
    pub kind: String,
    /// One-based displayed page; absent when no sheet shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    /// The Measured column as shown, or why there is no number.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub measured: String,
    pub quantities: Quantities,
}

/// Whether one batch item would apply. `error` says what to fix.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Check {
    /// Zero-based position in the request.
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// For a valid item placed from vector shapes: what it would make.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traced: Option<Traced>,
}

/// The areas one `vector_shapes` item makes or would make.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Traced {
    /// Zero-based position in the request.
    pub index: usize,
    /// The new areas' ids, one per polygon; empty when only checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    pub polygons: usize,
    /// Source shape ids per output polygon, in the same order as ids.
    #[serde(default)]
    pub sources: Vec<Vec<String>>,
    /// Square PDF points, as `kinetic_read_vectors` `outlines` reports them.
    pub area_pt2: f64,
    /// Square metres as Kinetic measures them with the page's scale; absent
    /// where the page has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
}

/// A checked placement shown to the user as a guide.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Preview {
    pub id: String,
    pub page: u32,
    pub kind: String,
    /// Effective name (blank when unnamed).
    #[serde(default)]
    pub name: String,
    /// Resolved points, PDF points.
    pub points: Vec<[f32; 2]>,
    /// Resolved highlight bands, PDF points.
    pub quads: Vec<PdfRect>,
    /// The effective tool settings the commit will use.
    pub settings: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    MarkdownFlow { ids: Vec<String>, overflow: bool, new_pages: usize, validate_only: bool },
    DrawingFrames { ready: bool, names: std::collections::BTreeMap<String, String>, views: std::collections::BTreeMap<String,String>, missing: Vec<String> },
    DocumentAutomation { values: std::collections::BTreeMap<String, String>, bound: Vec<String>, masters: std::collections::BTreeMap<String, Vec<String>> },
    MarkdownReport { ids: Vec<String>, sheets: Vec<usize>, warnings: Vec<String>, validate_only: bool },
    Themes { themes: std::collections::BTreeMap<String, String>, default: String },
    ThemeSaved { name: String, make_default: bool },
    TextMeasured {
        bounds: [f32; 4], line_count: usize, scale: f32,
        overflow: bool, overflow_x: bool, overflow_y: bool,
        family: String, postscript: String, weight: u16, substituted: bool,
        restriction: Option<String>, missing_glyphs: usize,
    },
    Properties { items: Vec<LiveProperties> },
    PropertyValues { items: Vec<PropertyValues> },
    Listed {
        items: Vec<Item>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        totals: Option<Vec<Total>>,
        paging: Paging,
        /// True while the file's highlights and drawings are still being read; list
        /// again for all of them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        loading: bool,
    },
    /// New ids in request order. An item placed from vector shapes adds one id
    /// per polygon; `traced` says which ids each such item made.
    Placed {
        ids: Vec<String>,
        /// Effective Name column per id (pin name for a pin, blank for highlights).
        #[serde(default)]
        names: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        traced: Vec<Traced>,
    },
    Replaced { removed: Vec<String>, ids: Vec<String>, names: Vec<String>, traced: Vec<Traced>, old: ReplacementTotal, new: ReplacementTotal, validate_only: bool },
    Edited { ids: Vec<String> },
    Reshaped { ids: Vec<String> },
    Grouped { ids: Vec<String> },
    Ungrouped { ids: Vec<String> },
    Deleted { ids: Vec<String> },
    /// The ids picked out, after skipping any on hidden or locked layers.
    Selected { ids: Vec<String> },
    /// The ids now on the clipboard.
    Copied { ids: Vec<String> },
    /// The batch was only checked. `valid` is true when every item passes.
    Validated { valid: bool, items: Vec<Check> },
    Quantities { rows: Vec<Row>, paging: Paging },
    Exported { path: String, rows: usize },
    Previewed { preview: Preview },
    Discarded,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: serde_json::Value) -> Result<Request, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn writes_need_a_target_and_checks_and_reads_do_not() {
        let place = |validate_only| Request::Place { items: Vec::new(), validate_only };
        assert!(place(false).mutates() && place(false).requires_target());
        assert!(!place(true).mutates() && !place(true).requires_target());
        assert!(Request::Delete { ids: Vec::new().into() }.mutates());
        assert!(!Request::Discard.mutates());
        let pixels = Placement {
            name: None, settings: None,
            kind: Some("pin".into()),
            preset: None,
            page: 1,
            anchor: Anchor::RenderPixels { render_id: "r".into(), points: vec![[1.0, 1.0]] },
            label: String::new(),
            colour: None,
        };
        let preview = Request::Preview { item: pixels.clone() };
        assert!(!preview.mutates() && preview.requires_target());
        assert!(Request::Place { items: vec![pixels], validate_only: true }.requires_target());
    }

    #[test]
    fn requests_are_strict_and_defaults_are_small() {
        let list = parse(serde_json::json!({"operation": "list"})).unwrap();
        assert!(matches!(list, Request::List { page: None, vertices: false, offset: 0, limit: None, .. }));
        assert!(parse(serde_json::json!({"operation": "list", "pgae": 1})).is_err());
        let edit = serde_json::json!({"operation": "edit", "items": [{"id": "KPDF-1", "lable": "x"}]});
        assert!(parse(edit).is_err());
        let reshape = serde_json::json!({"operation": "reshape", "items": [{"id": "KPDF-1", "page": 1, "change": {"type": "move", "by": [1, 2]}}]});
        assert!(matches!(parse(reshape).unwrap(), Request::Reshape { validate_only: false, .. }));
    }

    #[test]
    fn replies_leave_out_what_an_item_does_not_have() {
        let reply = Reply::Placed { ids: vec!["KPDF-1".into()], names: vec![String::new()], traced: Vec::new() };
        assert_eq!(serde_json::to_value(reply).unwrap(), serde_json::json!({"result": "placed", "ids": ["KPDF-1"], "names": [""]}));
        let quantities = Quantities { area_m2: Some(2.0), ..Quantities::default() };
        assert_eq!(serde_json::to_value(quantities).unwrap(), serde_json::json!({"area_m2": 2.0}));
    }
}
