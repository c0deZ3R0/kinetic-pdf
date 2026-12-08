//! Pin contract - list, place, rename, move and remove pins.
//!
//! One `operation`-tagged request enum and its reply. Plain data only.
//! Scaffold: the owning workstream replaces the placeholder operation.
//!
//! PATH: src/control/pins.rs
//! CONSUMED BY: src/app/control/pins.rs (execution), src/mcp/pins.rs (tools)
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Placeholder until the workstream lands.
    List { page: Option<u32> },
}

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    pub fn mutates(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Empty,
}
