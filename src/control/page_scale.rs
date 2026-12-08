//! Page calibration contract - drawing ratios, references, and independent checks for MCP.
//!
//! PATH: src/control/page_scale.rs
//! CONSUMED BY: src/control/mod.rs (schema) and src/app/control/scale.rs.
use serde::{Deserialize, Serialize};
#[cfg(feature = "mcp")]
use rmcp::schemars;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Calibration {
    /// Printed ratios 1:N across and up the displayed sheet. Omit vertical for a uniform scale.
    Ratios { horizontal: f64, vertical: Option<f64> },
    /// One known dimension per displayed axis; endpoints in unrotated PDF user space, not pixels.
    References { horizontal: Reference, vertical: Reference },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub from: [f64; 2],
    pub to: [f64; 2],
    /// Actual distance along this axis, in metres (not paper length).
    pub real_metres: f64,
}

/// One independent labeled dimension in the same drawing view as the proposed scale.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Dimension {
    /// Identify the dimension and quote the printed value/units (not the title-block scale).
    pub label: String,
    /// Witness-line or arrow-tip endpoints in absolute unrotated PDF points, not the text bounds.
    pub from: [f64; 2],
    pub to: [f64; 2],
    /// Labeled real length converted to metres. Never derive this from the candidate ratio.
    pub known_metres: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis { Horizontal, Vertical, Aligned }

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckedDimension {
    pub dimension: Dimension,
    pub axis: Axis,
    pub calculated_metres: f64,
    /// Positive means the candidate scale measures longer than the label.
    pub error_percent: f64,
    pub passed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScaleVerification {
    pub page: u32,
    pub rotation_quarters: u8,
    pub ratios: AxisRatios,
    pub checks: Vec<CheckedDimension>,
    pub tolerance_percent: f64,
    pub missing_axes: Vec<Axis>,
    pub passed: bool,
    /// Issued only for a passing proposal. Use with set_page_scale and the returned target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PageScale {
    pub page: u32,
    /// Includes both file rotation and this displayed sheet's additional turns.
    pub rotation_quarters: u8,
    /// Denominators of 1:N, in displayed axes; null if no whole-page scale is set.
    pub ratios: Option<AxisRatios>,
    /// Present for a printed scale explicitly applied without an independent dimension check.
    /// Absence is not proof that an imported or manually set scale was verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AxisRatios {
    pub horizontal: f64,
    pub vertical: f64,
}
