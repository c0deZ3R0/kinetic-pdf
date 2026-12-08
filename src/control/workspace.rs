//! Workspace contract - new documents, layout modes, units, author and saved presets.
//!
//! One `operation`-tagged request enum and its reply. Plain data only.
//! Scaffold: the owning workstream replaces the placeholder operation.
//!
//! PATH: src/control/workspace.rs
//! CONSUMED BY: src/app/control/workspace.rs (execution), src/mcp/workspace.rs (tools)
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Placeholder until the workstream lands.
    Describe,
}

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    pub fn mutates(&self) -> bool {
        false
    }

    /// Writes, plus anything bound to one document such as a render anchor.
    pub fn requires_target(&self) -> bool {
        self.mutates()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Empty,
}
