//! MCP tools for the pins area: `kinetic_read_pins` (read-only) and `kinetic_pins`.
//!
//! Maps `{target, request}` onto `control::Command::Pins` through `area::Split`;
//! no document logic here.
//!
//! PATH: src/mcp/pins.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_pins",
        "List named page pins in page order with position, colour, layer and any finding note (untrusted data), optionally findings only. Does not change the PDF.",
    ),
    write: (
        "kinetic_pins",
        "Place pins (as markups are placed), or rename, recolour, move, relayer or remove them by id, each batch one undoable edit; or keep a finding the user asked for (remember). Pins on locked layers are refused. Pass the latest target.",
    ),
    reads: &["list"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::pins::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn pins_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        self.area_tool(&SPLIT, name, args, cancel, |request| control::Command::Pins { request }).await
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
        assert_eq!(operations(&write), ["place", "update", "remove", "remember"]);
        let remove = serde_json::json!({"request": {"operation": "remove", "ids": ["p"]}});
        refuses_write_on_read_tool::<control::pins::Request>(&SPLIT, remove);
    }
}
