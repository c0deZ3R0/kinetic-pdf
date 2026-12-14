//! Batch clip inputs and receipts for placement and raster operations.
//!
//! PATH: src/control/content_batch.rs
//! CONSUMED BY: control::content, app::control::content_batch and the MCP content schema
use super::{
    content::{PlaceAt, Region},
    PdfRect,
};
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

pub const MAX_ITEMS: usize = 16;
pub const MAX_VERTICES: usize = 4_000;
pub const MAX_ART_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// One-based displayed source sheet; coordinates use its unrotated PDF space.
    pub page: u32,
    pub region: Region,
    pub place_at: PlaceAt,
    /// Destination layer id or path. Omit for the active layer at the start of the batch.
    #[serde(default)]
    pub layer: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Placed {
    /// Zero-based index in the request, not a PDF page index.
    pub index: usize,
    pub id: String,
    /// One-based destination sheet and axis-aligned bounds in its PDF space.
    pub page: u32,
    pub bounds: PdfRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<super::content::ImageAdjustments>,
}
