//! MCP tools for the sheets area: `kinetic_read_sheets` (read-only) and `kinetic_sheets`.
//!
//! Maps `{target, request}` onto `control::Command::Sheets` through `area::Split`;
//! no document logic here.
//!
//! PATH: src/mcp/sheets.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_sheets",
        "List displayed sheets in order with the file page each shows, its label, size and turns. Does not change the PDF.",
    ),
    write: (
        "kinetic_sheets",
        "Label, turn, move, duplicate, insert blank or delete (confirm: true) displayed sheets, or undo and redo sheet changes. Sheets are one-based displayed positions. Nothing is written until the user saves. Pass the latest target.",
    ),
    reads: &["list"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::sheets::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn sheets_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        self.area_tool(&SPLIT, name, args, cancel, |request| control::Command::Sheets { request }).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::area::tests::{operations, refuses_write_on_read_tool};
    use super::*;

    #[test]
    fn the_read_tool_only_lists_and_writes_go_to_the_other_tool() {
        let [read, write]: [Tool; 2] = tools().try_into().ok().unwrap();
        assert_eq!(operations(&read), ["list"]);
        assert_eq!(operations(&write).len(), 8);
        let undo = serde_json::json!({"request": {"operation": "undo"}});
        refuses_write_on_read_tool::<control::sheets::Request>(&SPLIT, undo);
    }
}
