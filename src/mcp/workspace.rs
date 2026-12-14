//! MCP tools for the workspace area: `kinetic_read_workspace` (read-only) and `kinetic_workspace`.
//!
//! Maps `{target, request}` onto `control::Command::Workspace` through
//! `area::Split`; a new PDF's opening is waited for by `Handler::area`. No
//! document logic here, and nothing reaches Assistant access.
//!
//! PATH: src/mcp/workspace.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_workspace",
        "List installed fonts with weights and embedding restrictions (list_fonts), read preferences (unit system, author name, sheet layout, recent files), the built-in tools with the user's current settings and the saved presets, or the preset settings schema. Changes nothing.",
    ),
    write: (
        "kinetic_workspace",
        "Create and open a blank PDF; set side-by-side or shrink-wide layout; set units for new scales or the author name; save, rename, regroup or delete (confirm: true) saved presets; or put a tool or preset in the user's hand. Never edits the open document.",
    ),
    reads: &["preferences", "list_tools", "tool_schema", "list_fonts"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::workspace::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn workspace_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        self.area_tool(&SPLIT, name, args, cancel, |request| control::Command::Workspace { request }).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::area::tests::{operations, refuses_write_on_read_tool};
    use super::*;

    #[test]
    fn the_read_tool_only_reads_and_writes_go_to_the_other_tool() {
        let [read, write]: [Tool; 2] = tools().try_into().ok().unwrap();
        assert_eq!(operations(&read), ["preferences", "list_tools", "tool_schema", "list_fonts"]);
        assert_eq!(operations(&write).len(), 9);
        assert!(operations(&write).contains(&"new_from_template".to_owned()));
        let delete = serde_json::json!({"request": {"operation": "delete_preset", "preset": {"name": "Slab"}, "confirm": true}});
        refuses_write_on_read_tool::<control::workspace::Request>(&SPLIT, delete);
    }
}
