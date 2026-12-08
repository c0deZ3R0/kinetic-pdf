//! MCP tools for the markups area: `kinetic_read_markups` (read-only) and `kinetic_markups`.
//!
//! `kinetic_read_markups` lists markups with quantities and reads the Quantities
//! table; `kinetic_markups` places, edits, reshapes, deletes and selects them,
//! previews and commits single shapes, and exports the table as CSV. Maps
//! `{target, request}` onto `control::Command::Markups` through `area::Split`.
//!
//! PATH: src/mcp/markups.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_markups",
        "Read measurements, drawn shapes and text boxes with quantities (m, m², m³, count, degrees), validity, layer and preset, filtered by page, region, layer, kind, preset or label and paged; optional totals by preset, layer, page or kind. Or read the Quantities table rows. Does not change the PDF. Highlights and imported drawings are in list_annotations.",
    ),
    write: (
        "kinetic_markups",
        "Place many markups or measurements as one undoable edit (validate_only checks without editing), edit or reshape them by id, delete or select them, preview and commit one shape, or export the Quantities table as CSV. Pass the latest target. Never saves the PDF.",
    ),
    reads: &["list", "quantities"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::markups::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn markups_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        self.area_tool(&SPLIT, name, args, cancel, |request| control::Command::Markups { request }).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::area::tests::{operations, refuses_write_on_read_tool};
    use super::*;

    #[test]
    fn each_tool_lists_only_its_own_operations() {
        let [read, write]: [Tool; 2] = tools().try_into().ok().unwrap();
        assert_eq!(read.annotations.as_ref().and_then(|a| a.read_only_hint), Some(true));
        assert_eq!(operations(&read), ["list", "quantities"]);
        let writes = operations(&write);
        assert!(writes.contains(&"place".to_owned()) && writes.contains(&"commit".to_owned()));
        assert!(!writes.contains(&"list".to_owned()));
        assert_eq!(writes.len() + 2, 11, "every operation is on exactly one tool");
        let delete = serde_json::json!({"request": {"operation": "delete", "ids": ["1"]}});
        refuses_write_on_read_tool::<control::markups::Request>(&SPLIT, delete);
    }
}
