//! Markup contract - bulk read, create, edit and delete of markups and measurements.
//!
//! One `operation`-tagged request enum and its reply. Coordinates are PDF points in
//! unrotated user space, bottom-left origin, as everywhere in the control contract.
//! Scaffold: the owning workstream replaces the placeholder operation.
//!
//! PATH: src/control/markups.rs
//! CONSUMED BY: src/app/control/markups.rs (execution), src/mcp/markups.rs (tools)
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
