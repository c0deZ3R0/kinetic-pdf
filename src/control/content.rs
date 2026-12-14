//! Page content contract - erase, cut and clip regions of a page, and put
//! what was cut or clipped down again, or import, adjust and mask raster clips.
//!
//! These do what the Erase, Cut and Clip area tools do. Erasing and cutting
//! take the page's own drawing out of a region as an ordinary undoable edit,
//! shown at once and written into the page when the file is saved; markups
//! over it stay. Cut and clip put the piece on the clipboard, as the tools do,
//! and can put it straight down as a clip markup. Coordinates are PDF points
//! in unrotated user space, bottom-left origin, crop offsets included. Plain
//! data only.
//!
//! PATH: src/control/content.rs
//! CONSUMED BY: src/app/control/content.rs (execution), src/mcp/content.rs (tool),
//! src/control/mod.rs (wire format)
use super::{Operation, PdfRect};
#[cfg(feature = "mcp")]
use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Most corners an outline may have.
pub const MAX_OUTLINE_POINTS: usize = 1_000;

/// Encoded MCP request body limit, including the JSON envelope.
pub const MAX_IMAGE_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Partial raster changes. Omitted fields retain current values unless reset is true.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ImageAdjustments {
    /// Start from the original, clearing colours, opacity and mask before applying changes.
    pub reset: bool,
    /// 0..1, default 1.
    pub opacity: Option<f32>,
    /// -1..1, default 0.
    pub brightness: Option<f32>,
    /// 0..2, default 1.
    pub contrast: Option<f32>,
    /// 0..2, default 1.
    pub saturation: Option<f32>,
    /// RGB bytes. Set strength to apply the tint.
    pub tint: Option<[u8; 3]>,
    /// Tint strength 0..1, default 0.
    pub strength: Option<f32>,
    /// Closed polygon: 3–64 [x,y] points in 0..1 from the top left of the uncropped source, y down. [] removes it. Not redaction.
    pub mask: Option<Vec<[f32; 2]>>,
}

/// Image contents after transport decoding. The app checks the declared
/// format against the bytes before starting the importer.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImagePayload {
    Png { bytes: Vec<u8> },
    Jpeg { bytes: Vec<u8> },
    Svg { bytes: Vec<u8> },
    #[cfg(feature = "mcp")]
    Upload { upload_id: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Erase the page's own drawing inside `region`: text, linework, fills and
    /// images there are covered with paper now and removed from the page when
    /// the file is saved. Markups, measurements and highlights over it stay.
    /// One undoable edit. Until the file is saved, renders and vector reads of
    /// this page are refused, since the file still holds what was erased.
    Erase { page: u32, region: Region },
    /// Cut: copy the page's own drawing inside `region` (not the markups over
    /// it) to the clipboard, as a clip to paste, then erase it there, as Erase
    /// does. With `place_at`, the piece is also put down as a clip markup:
    /// moving part of the drawing in one call. The copy is lifted in the
    /// background; `status` says when it's done.
    Cut {
        page: u32,
        region: Region,
        #[cfg_attr(feature = "mcp", schemars(schema_with = "optional_clipboard_position"))]
        #[serde(default)]
        place_at: Option<PlaceAt>,
    },
    /// Clip: copy `region` with everything drawn over it (highlights, markups,
    /// measurements) to the clipboard, to paste as a clip markup. The page is
    /// not changed unless `place_at` puts the clip down. With `image`, also
    /// renders the region with unsaved markups, as `render_page` does, and
    /// returns that render's operation: its PNG comes from `poll_operation`.
    Clip {
        page: u32,
        region: Region,
        #[serde(default)]
        place_at: Option<PlaceAt>,
        #[serde(default)]
        image: bool,
    },
    /// Put what's on the clipboard down as new markups, as Ctrl+V does: a
    /// clip or cut piece, or markups copied in any window of the app. One
    /// undoable edit.
    Paste {
        #[cfg_attr(feature = "mcp", schemars(schema_with = "clipboard_position"))]
        place_at: PlaceAt,
    },
    /// Stage up to 1 MiB of decoded bytes. First chunk: omit upload_id and use offset 0.
    /// Continue with the returned upload_id and next_offset. Repeat total_bytes (max 32 MiB).
    #[cfg(feature = "mcp")]
    UploadImage {
        upload_id: Option<String>, offset: usize, total_bytes: usize,
        #[serde(rename = "data_base64", with = "chunk_base64")]
        #[schemars(with = "String")]
        bytes: Vec<u8>,
    },
    /// Release unconsumed bytes without editing the PDF.
    #[cfg(feature = "mcp")]
    CancelUpload { upload_id: String },
    /// Import an image off the UI thread and place it as one editable clip.
    /// Poll the operation for the placed markup id. No clipboard or temp file.
    InsertImage {
        /// One-based displayed sheet.
        page: u32,
        image: ImagePayload,
        /// Centre in unrotated PDF points (bottom-left origin).
        at: [f32; 2],
        /// Displayed image width in points. Omit for natural size, shrunk to fit.
        #[serde(default)]
        width: Option<f64>,
        /// Absolute counterclockwise angle of image +x in unrotated PDF space.
        /// Omit for an image upright on the displayed sheet.
        #[serde(default)]
        rotation: Option<f64>,
    },
    /// Swap the source of one editable clip, keeping its visible frame, layer,
    /// rotation and order. Poll the operation for the clip id. No clipboard.
    ReplaceImage { id: String, image: ImagePayload },
    /// Read current raster effects and mask without editing. Poll the operation for items[0].effects.
    InspectImage { id: String },
    /// Rebuild from the original PNG, JPEG or clipboard raster, preserving placement and crop. Poll for the resulting effects. validate_only returns proposed effects without editing.
    AdjustImage { id: String, changes: ImageAdjustments, #[serde(default)] validate_only: bool },
    /// Capture up to 16 regions and place them as editable clips in one undo step. No clipboard or save. Poll the returned operation for ordered placement receipts.
    PlaceBatch { items: Vec<super::content_batch::Item> },
    /// Cancel a still-pending batch using its operation id. A completed batch cannot be cancelled; use Undo.
    CancelBatch { id: u64 },
    /// Whether cut or clip `lift` has finished, and what came of it.
    Status { lift: u64 },
}

/// Decode before control dispatch, including when a chunk arrives in a sequence.
#[cfg(feature = "mcp")]
mod chunk_base64 {
    use base64::prelude::*;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(d)?;
        if encoded.len() > super::MAX_CHUNK_BYTES.div_ceil(3) * 4 {
            return Err(D::Error::custom("Image chunk exceeds 1 MiB"));
        }
        let bytes = BASE64_STANDARD.decode(encoded).map_err(D::Error::custom)?;
        if !(1..=super::MAX_CHUNK_BYTES).contains(&bytes.len()) {
            return Err(D::Error::custom("Expected 1 byte to 1 MiB per image chunk"));
        }
        Ok(bytes)
    }

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64_STANDARD.encode(bytes))
    }
}

#[cfg(feature = "mcp")]
pub const MAX_CHUNK_BYTES: usize = 1024 * 1024;

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    pub fn mutates(&self) -> bool {
        match self {
            Request::InspectImage { .. } => false,
            Request::AdjustImage { validate_only, .. } => !validate_only,
            Request::Erase { .. } | Request::Cut { .. } | Request::Paste { .. } => true,
            Request::Clip { place_at, .. } => place_at.is_some(),
            Request::PlaceBatch { .. } | Request::InsertImage { .. } | Request::ReplaceImage { .. } => true,
            #[cfg(feature = "mcp")]
            Request::UploadImage { .. } | Request::CancelUpload { .. } => false,
            Request::Status { .. } | Request::CancelBatch { .. } => false,
        }
    }

    /// Writes, plus a clip: its region is named on one document.
    pub fn requires_target(&self) -> bool {
        #[cfg(feature = "mcp")]
        if matches!(self, Request::UploadImage { .. } | Request::CancelUpload { .. }) { return true; }
        self.mutates() || matches!(self, Request::Clip { .. } | Request::InspectImage { .. } | Request::AdjustImage { .. })
    }
}

/// A region of a page: a rectangle, or an outline of 3 to 1,000 corners.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Region {
    Rect(PdfRect),
    /// Corners in order, not repeating the first.
    Outline(Vec<[f32; 2]>),
}

// Keep the existing Rust/wire placement type and legacy null defaults, but do
// not advertise a clip-only parameter as a valid operation on a cut or paste.
#[cfg(feature = "mcp")]
fn clipboard_position(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = <PlaceAt as schemars::JsonSchema>::json_schema(generator);
    let properties = schema.get_mut("properties").and_then(|v| v.as_object_mut()).expect("PlaceAt object schema");
    properties.retain(|key, _| matches!(key.as_str(), "page" | "at"));
    schema
}
#[cfg(feature = "mcp")]
fn optional_clipboard_position(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = clipboard_position(generator);
    schema.insert("type".into(), serde_json::json!(["object", "null"]));
    schema
}

/// Where to put a piece down.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "mcp", derive(rmcp::schemars::JsonSchema))]
#[derive(Default)]
#[serde(deny_unknown_fields)]
pub struct PlaceAt {
    /// One-based displayed page.
    pub page: u32,
    /// Where its middle goes, in PDF points. Omit to put it where it came from:
    /// the same place on a sheet the same size, as Ctrl+Shift+V does.
    #[serde(default)]
    pub at: Option<[f32; 2]>,
    /// Clip only: source-page PDF point to map to `at`. At zero rotation the source PDF axes are preserved.
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub source_point: Option<[f32; 2]>,
    /// Clip only: positive uniform multiplier of original paper dimensions (default 1).
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub scale: Option<f64>,
    /// Clip only: turn counterclockwise in destination PDF space about `at` (or the
    /// placed centre). Relative to source PDF axes with a landmark, displayed orientation otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_degrees: Option<f64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LiftStatus {
    Lifting,
    Done,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    ImageUploaded { upload_id: String, next_offset: usize, complete: bool },
    UploadCancelled,
    /// The region erased, as its bounds, and the overlay layer it was erased
    /// from if only one (as the Erase tool does when an overlay's slider is
    /// at one end).
    Erased {
        page: u32,
        bounds: PdfRect,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
    },
    /// A cut or clip under way: ask `status` with `lift`. A cut has erased
    /// already. `render` is the image's operation, when asked for.
    Lifting {
        lift: u64,
        erased: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        render: Option<Operation>,
    },
    /// Completed placements in input order, returned by poll_operation. An
    /// image insertion or replacement returns one item, at index zero.
    BatchPlaced { items: Vec<super::content_batch::Placed> },
    BatchCancelled,
    /// What came of a lift: its size in points, the markups it was put down as,
    /// or why it failed. The piece stays on the clipboard to paste again.
    Lift {
        lift: u64,
        status: LiftStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_pt: Option<[f64; 2]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        placed: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The markups put down, as `list` names them.
    Pasted { placed: Vec<String> },
}
