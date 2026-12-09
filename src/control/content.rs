//! Page content contract - erase, cut and clip regions of a page, and put
//! what was cut or clipped down again.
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
    Paste { place_at: PlaceAt },
    /// Whether cut or clip `lift` has finished, and what came of it.
    Status { lift: u64 },
}

impl Request {
    /// Writes need the latest document target and may be wrapped in `once`.
    pub fn mutates(&self) -> bool {
        match self {
            Request::Erase { .. } | Request::Cut { .. } | Request::Paste { .. } => true,
            Request::Clip { place_at, .. } => place_at.is_some(),
            Request::Status { .. } => false,
        }
    }

    /// Writes, plus a clip: its region is named on one document.
    pub fn requires_target(&self) -> bool {
        self.mutates() || matches!(self, Request::Clip { .. })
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
    /// Clip only: source-page PDF point to map to `at`, preserving PDF-axis orientation.
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub source_point: Option<[f32; 2]>,
    /// Clip only: positive uniform multiplier of original paper dimensions (default 1).
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub scale: Option<f64>,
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
