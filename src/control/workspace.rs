//! Workspace contract - new documents, fonts, layout, preferences and saved presets.
//!
//! Plain request and reply data for what surrounds a document rather than what
//! is in it: creating a blank PDF, how sheets are laid out, the unit system and
//! author name new work carries, and the user's tools and saved presets (list,
//! schema, save, rename, regroup, delete, take up). None of it edits a document,
//! so no operation needs a document target; preference and preset changes can be
//! wrapped in `once`. Assistant access itself is never read or changed here.
//!
//! PATH: src/control/workspace.rs
//! CONSUMED BY: src/app/control/workspace.rs (execution), src/mcp/workspace.rs and
//! src/mcp/presets.rs (tools), src/control/mod.rs (wire format)
use super::markups::PresetRef;
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Longest author name, in characters, as the status bar takes it.
pub const MAX_AUTHOR: usize = 60;
/// Most pages in a new PDF.
pub const MAX_NEW_PAGES: u16 = 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The unit system and author name new work carries, the sheet layout, and
    /// recently opened files.
    Preferences,
    /// Change the user's preferences, as Settings and the status bar do. Only the
    /// fields given change. Remembered for later sessions.
    SetPreferences {
        /// Units for new measurement scales. Existing scales keep theirs.
        #[serde(default)]
        units: Option<Units>,
        /// The name put on new notes and measurements, up to 60 characters; empty
        /// signs them "me".
        #[serde(default)]
        author: Option<String>,
    },
    /// How sheets are laid out in the window. Only the fields given change.
    SetLayout {
        /// Sheets in a row across rather than one above another.
        #[serde(default)]
        side_by_side: Option<bool>,
        /// Show sheets wider than usual at the usual page width, not actual size.
        #[serde(default)]
        shrink_wide: Option<bool>,
    },
    /// Use the current saved PDF as a template for an untitled copy. Never edits the template. Poll the open operation, then set_fields with reset:true for a fresh project.
    NewFromTemplate { #[serde(default)] validate_only: bool },
    /// Create a blank PDF and open it untitled (save it with `save_as`). Refused
    /// while the open document has unsaved work. Returns an operation to poll.
    NewPdf {
        /// Page width and height in PDF points (1 to 14,400), such as [595.28, 841.89] for A4.
        size: [f32; 2],
        /// Number of pages, 1 to 1,000.
        pages: u16,
    },
    /// The built-in tools with the user's current settings for each, and the
    /// saved presets.
    ListTools,
    /// The JSON schema of a tool file, describing every preset setting.
    ToolSchema,
    /// Installed single-file faces, weights and editable embedding restrictions. Optional family substring and zero-based offset; 100 per page.
    ListFonts { family: Option<String>, #[serde(default)] offset: usize },
    /// Create a preset from a built-in kind, or update one with `replace`. Does not
    /// select it or draw.
    SavePreset(SavePreset),
    /// Rename a preset or move it to another group. Its settings stay.
    RenamePreset {
        preset: PresetRef,
        /// The new name; omit to keep it.
        #[serde(default)]
        name: Option<String>,
        /// The group to file it under; empty for none; omit to keep it.
        #[serde(default)]
        group: Option<String>,
    },
    /// Delete a preset. Markups drawn with it stay. Cannot be undone, so it needs
    /// `confirm: true`.
    DeletePreset {
        preset: PresetRef,
        #[serde(default)]
        confirm: bool,
    },
    /// Put a built-in tool in the user's hand, such as `measure.area`. Draws nothing.
    SelectTool { kind: String },
    /// Put a saved preset in the user's hand. Draws nothing.
    SelectPreset { preset: PresetRef },
}

impl Request {
    /// Preference and preset changes: remembered beyond the session, so they can
    /// be wrapped in `once`. Taking up a tool or changing the layout only changes
    /// the window.
    pub fn mutates(&self) -> bool {
        matches!(self, Request::SetPreferences { .. } | Request::SavePreset(_) | Request::RenamePreset { .. } | Request::DeletePreset { .. })
    }

    /// Nothing here edits a document, so no operation needs its target.
    pub fn requires_target(&self) -> bool {
        false
    }
}

/// Create a named Kinetic tool from a built-in kind; does not select it or draw.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SavePreset {
    pub name: String,
    #[serde(default)]
    pub group: String,
    /// For example draw.rectangle, draw.pen, highlight, or measure.area.
    pub kind: String,
    /// Patch only the desired fields, e.g. {"style":{"stroke":[1,0,0],"fill_opacity":0}}.
    /// Counts accept style.count_marker with size_pt and symbol: {"kind":"plus"}
    /// or {"kind":"svg","svg":"<svg ...>...</svg>"}. Inline SVG and style are
    /// validated and saved together; no selection or placement is performed.
    pub settings: Option<serde_json::Value>,
    /// Required to change an existing preset with this group and name.
    #[serde(default)]
    pub replace: bool,
}

/// No machine-specific file paths cross the control boundary.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Font {
    pub family: String,
    pub postscript: String,
    pub weight: u16,
    pub bold: bool,
    pub italic: bool,
    pub restriction: Option<String>,
    pub selectable: bool,
}

/// Units for new measurement scales.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Units {
    /// mm, m, m², m³, shown to two decimals.
    Metric,
    /// in, ft, ft², ft³, shown to the nearest 1/16.
    Imperial,
}

/// A built-in tool or saved preset and its settings in the tool file schema.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Tool {
    pub name: String,
    pub group: String,
    pub kind: String,
    pub settings: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Preferences {
        units: Units,
        /// How new scales show lengths: `0.01` or `1/16`. A scale's own precision
        /// is set with its units in the Scale panel.
        precision: String,
        /// Empty when new work is signed "me".
        author: String,
        side_by_side: bool,
        /// Off-paper work is available in single-column view only.
        scratchpad: bool,
        shrink_wide: bool,
        /// Most recent first; open one with `open`.
        recent_files: Vec<String>,
    },
    Fonts { faces: Vec<Font>, total: usize, next_offset: Option<usize> },
    Tools { saved: Vec<Tool>, available: Vec<Tool> },
    Schema { schema: serde_json::Value },
    /// The preset as saved, the kind it draws, and whether `markups` can place it.
    SavedPreset { preset: PresetRef, kind: String, placeable: bool },
    Renamed { preset: PresetRef },
    Deleted { preset: PresetRef },
    /// A blank PDF is being opened; poll the operation.
    Creating { pages: u16 },
    TemplateCopy { validate_only: bool },
    Selected,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: serde_json::Value) -> Result<Request, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn requests_are_strict_and_none_needs_a_target() {
        let save = parse(serde_json::json!({"operation": "save_preset", "name": "Slab", "kind": "measure.area", "settings": null})).unwrap();
        assert!(save.mutates() && !save.requires_target());
        let layout = parse(serde_json::json!({"operation": "set_layout", "side_by_side": true})).unwrap();
        assert!(!layout.mutates());
        assert!(parse(serde_json::json!({"operation": "set_preferences", "units": "metric", "assistant": true})).is_err());
        assert!(parse(serde_json::json!({"operation": "delete_preset", "preset": {"name": "Slab"}})).is_ok());
    }
}
