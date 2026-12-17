//! Drawing and measurement markups as data, and the maths that turns
//! measurements into quantities.
//!
//! Geometry plus scale is the source of truth: every quantity is worked out
//! from vertices in PDF points and the scale the markup resolves to, and any
//! number stored in a file is only a cache of that. All quantity maths is in
//! `f64`, and quantities are always metres, square metres and cubic metres;
//! other units exist only when formatting and parsing (`units`).
//!
//! This crate knows nothing of pdfium, lopdf or egui, so it can be tested on
//! its own. Reading and writing PDFs, drawing and tools build on it.
//!
//! - `geom`: points, boxes, shoelace areas, simple-polygon checks
//! - `units`: length, area and volume units; formatting and parsing
//! - `scale`: scales and calibration, sheet sizes, verification
//! - `viewport`: per-page viewports and resolving a markup's scale
//! - `markup`: kinds, geometry, style, metadata and structural group membership
//! - `count`: validated, sized artwork for explicit count marker styles
//! - `quantity`: quantities, the `Measure` trait, totals
//! - `layers`: named layers and what stacks above what
//! - `zorder`: sparse integer stacking places, renumbered when a gap runs out
//! - `hit`: picking vertices, edges and bodies
//! - `store`: every markup in a document, measured and spatially indexed
//! - `transform`: user space to screen, with /Rotate and CropBox
//! - `affine`: turning and stretching markups
//! - `hash`: the /KPDF /GeomHash
//! - `outline`: a drawing's filled subpaths cleaned into simple polygons
//! - `split`: partition markups with a finite open cutter
//!
//! PATH: crates/markup-model/src/lib.rs
//! CONSUMED BY: the app (session, tools, measuring, saving), pdf-io, and
//! vector outlines (src/vectors.rs)

pub mod affine;
pub mod count;
pub mod geom;
pub mod hash;
pub mod hit;
pub mod id;
pub mod layers;
pub mod markup;
pub mod outline;
pub mod quantity;
pub mod scale;
pub mod snap;
pub mod spatial;
pub mod split;
pub mod store;
pub mod automation;
pub mod frames;
pub mod story;
pub mod text;
pub mod transform;
pub mod units;
pub mod viewport;
pub mod zorder;

pub use affine::{box_mapped, Affine};
pub use count::{CountMarker, CountSymbol};
pub use geom::{Pt, Rect};
pub use hit::Hit;
pub use id::{LayerId, MarkupGroupId, MarkupId, PageIndex, ScaleId, ViewportId};
pub use layers::{next_z, placed_in_front, restacked, Layer, LayerStack, Place, Restack};
pub use markup::{clip_cropped, clip_resized, ClipArt, Extras, FillPattern, Geometry, LabelFont, Markup, MarkupKind, MarkupMeta, Slope, Style};
pub use quantity::{quantities, Measure, Quantities, QuantityError, Totals};
pub use scale::Scale;
pub use snap::{Snap, SnapIndex, SnapKind};
pub use store::MarkupStore;
pub use text::{box_resized, callout_start, Frame, HAlign, Paragraph, Run, RunFormat, TextBox, VAlign};
pub use transform::PageTransform;
pub use units::{DisplayUnits, Precision};
pub use viewport::{ScaleRef, ScaleStore, Viewport};
pub use zorder::ZOrder;
