//! MCP tools for the layers area: `kinetic_read_layers` (read-only) and `kinetic_layers`.
//!
//! Maps `{target, request}` onto `control::Command::Layers` through `area::Split`;
//! no document logic here.
//!
//! PATH: src/mcp/layers.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_layers",
        "List markup layers front first with id, path, visibility, lock, colour, the active layer and how many markups and pins each holds. Does not change the PDF.",
    ),
    write: (
        "kinetic_layers",
        "Create, rename, show or hide, lock, recolour, select, move (in front of, behind or into another layer) or delete (confirm: true) a markup layer, each one undoable edit. Move markups between layers with kinetic_markups edit. Pass the latest target.",
    ),
    reads: &["list"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::layers::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn layers_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        self.area_tool(&SPLIT, name, args, cancel, |request| control::Command::Layers { request }).await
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
        assert_eq!(operations(&write).len(), 5);
        let delete = serde_json::json!({"request": {"operation": "delete", "layer": "A", "confirm": true}});
        refuses_write_on_read_tool::<control::layers::Request>(&SPLIT, delete);
    }
}
