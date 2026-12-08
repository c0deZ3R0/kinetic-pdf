//! Sheet contract - list, label, turn, move, duplicate, insert, delete displayed pages.
//!
//! Plain request and reply data for the sheets area. A sheet is a displayed page,
//! named by its one-based position; several sheets can show one page of the file.
//! Order, turns, duplicates and blanks change a list, not the file, until the user
//! saves; they have their own undo history (`undo`, `redo`), separate from markup
//! edits. Page labels belong to the page of the file and undo with markup edits.
//!
//! PATH: src/control/sheets.rs
//! CONSUMED BY: src/app/control/sheets.rs (execution), src/mcp/sheets.rs (tools),
//! src/control/mod.rs (wire format)
use super::Paging;
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Sheets per `list` reply when no limit is given.
pub const DEFAULT_SHEETS: u32 = 200;
/// Largest `limit` for `list`.
pub const MAX_SHEETS: u32 = 1000;
/// Most sheets one change names.
pub const MAX_PICKED: usize = 10_000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// List sheets in displayed order, in pages of `limit` (default 200, max 1000).
    List {
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Set or clear the label of the page a sheet shows (what a drawing set calls
    /// the sheet, such as `A-101`). At most 1024 bytes; null clears it.
    SetLabel { page: u32, label: Option<String> },
    /// Turn sheets by quarter turns: 1 clockwise, -1 anticlockwise, 2 half a turn.
    Rotate { pages: Vec<u32>, quarters: i8 },
    /// Move sheets, keeping their order, so they start in the gap before sheet
    /// `to` as numbered now (`to` = sheets + 1 puts them at the end).
    Move { pages: Vec<u32>, to: u32 },
    /// Put a copy of each sheet straight after the last of them.
    Duplicate { pages: Vec<u32> },
    /// Insert a blank sheet at one-based position `at` (sheets + 1 appends), `size`
    /// in PDF points across and down (1 to 14400 each).
    InsertBlank { at: u32, size: [f32; 2] },
    /// Take sheets out. The page stays in the file until saved; at least one sheet
    /// must remain. Needs `confirm: true`.
    Delete {
        pages: Vec<u32>,
        #[serde(default)]
        confirm: bool,
    },
    /// Undo the last sheet change (not markup edits).
    Undo,
    /// Redo the last undone sheet change.
    Redo,
}

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    pub fn mutates(&self) -> bool {
        !matches!(self, Request::List { .. })
    }
}

/// One listed sheet.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Sheet {
    /// One-based displayed position.
    pub page: u32,
    /// One-based page of the file it shows; absent for a blank inserted since opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Width and height as displayed, in PDF points.
    pub size: [f32; 2],
    /// Quarter turns clockwise added to the file's own rotation (0 to 3).
    pub turns: u8,
    /// Total clockwise quarter turns as displayed, once the page geometry is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_quarters: Option<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Listed { sheets: Vec<Sheet>, paging: Paging },
    /// The order changed. `pages` are the sheets the change left picked out (the
    /// moved, turned, copied or inserted ones), by their new positions; `sheets`
    /// is how many there are now.
    Arranged { pages: Vec<u32>, sheets: usize },
    Labelled { page: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_change_is_a_write_and_requests_are_strict() {
        let parse = |value| serde_json::from_value::<Request>(value);
        assert!(!parse(serde_json::json!({"operation": "list"})).unwrap().mutates());
        assert!(parse(serde_json::json!({"operation": "undo"})).unwrap().mutates());
        assert!(parse(serde_json::json!({"operation": "rotate", "pages": [1], "quarters": 1, "page": 2})).is_err());
        let delete = parse(serde_json::json!({"operation": "delete", "pages": [2]})).unwrap();
        assert!(matches!(delete, Request::Delete { confirm: false, .. }));
    }
}
