//! MCP tools for the markups area.
//!
//! Scaffold: the owning workstream lists its tools, claims their names in `owns`
//! and maps arguments to `control::Command::Markups` through `Handler::area`.
//!
//! PATH: src/mcp/markups.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use serde_json::{Map, Value};

pub(super) fn tools() -> Vec<Tool> {
    Vec::new()
}

pub(super) fn owns(_name: &str) -> bool {
    false
}

impl Handler {
    pub(super) async fn markups_tool(&self, _name: &str, _args: Map<String, Value>, _cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        Err(ErrorData::invalid_params("Unknown tool", None))
    }
}
