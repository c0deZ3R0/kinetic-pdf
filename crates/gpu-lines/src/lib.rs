//! Drawing a PDF page's annotations on the GPU.
//!
//! pdfium rasterises every path on the CPU, at a few microseconds each, so a
//! page of markup stamps or CAD linework -- about a million line segments --
//! takes the best part of a second to draw at any zoom. A GPU draws the same
//! shapes as instances of one quad: the page is uploaded once, and every pan
//! or zoom after that only changes a transform.
//!
//! This crate is a prototype, kept apart from the app until it proves itself:
//!
//! - `annotation_shapes` finds the annotations shown on a page -- by their
//!   flags and layers -- and places each appearance as PDF says, then an
//!   `Interpreter` reads its content stream (via `pdf-content`), following
//!   the graphics state: transforms, colours, transparency and blending,
//!   nested forms, layers inside the stream, text (`text`), its glyphs
//!   outlined from the fonts embedded (`font`), and images, decoded (`image`)
//!   and packed into texture pages (`atlas`).
//! - What it paints becomes `Shapes`, in the page's painting order: straight
//!   pieces of stroked lines, curves flattened, dashed, with triangles for
//!   their caps and joins (`stroke`), and triangles covering filled areas by
//!   their fill rule (`geometry`). What it can't draw yet is counted.
//! - `Renderer` draws the shapes with OpenGL (glow), a run of the same blend
//!   at a time, lines anti-aliased, hairlines one pixel wide at any zoom. Each
//!   page's shapes are uploaded apart, as an `Uploaded`, so any number of
//!   pages share its shaders.
//!
//! - `page_paths` runs the same interpreter in recording mode, keeping each
//!   path a page's content paints as flattened outlines with its colours, for
//!   reading a drawing's vectors rather than drawing them (`paths`).
//!
//! `examples/viewer` puts them on screen next to pdfium's own drawing.
//!
//! PATH: crates/gpu-lines/src/lib.rs
//! CONSUMED BY: the app's GPU page drawing (src/app/gpu.rs), snapping, clips,
//! erasing, and vector reads (src/vectors.rs)

pub use pdf_content::lopdf;

mod atlas;
mod clip;
mod colour;
mod font;
mod erase_font;
mod function;
mod geometry;
mod image;
mod interpret;
mod page;
mod paths;
mod pdf;
mod render;
mod shapes;
mod stroke;
#[cfg(test)]
mod test_font;
mod text;

pub use atlas::ATLAS_SIZE;
pub use clip::{clip_page, clip_shapes, erase_page, rect_in_polygon, ClipOptions, ClipOverlay, Clipped};
pub use geometry::Matrix;
pub use erase_font::{GlyphMetrics, TextMetrics};
pub use clip::erase_page_with_metrics;
pub use interpret::{Interpreter, MOST_IMAGE_DENSITY};
pub use paths::{page_paths, Limits, PagePaths, PaintedPath, PathFill, PathStroke, Rule, Subpath};
pub use page::{annotation_shapes, page_matrix, page_shapes, page_shapes_unless, page_size, STOPPED};
pub use render::{cost, Canvas, CanvasBatch, CanvasPool, Mark, PendingImage, Prepared, Progress, Renderer, Tint, Upload, Uploaded};
pub use shapes::{Blend, Primitive, Run, Shape, Shapes, Style};
