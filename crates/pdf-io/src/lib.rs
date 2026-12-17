//! Markups and measurement scales to and from PDF, plus native Markdown pages.
//!
//! Markups use standard ISO 32000 annotations and appearances so other
//! viewers can show them. Where applicable, they carry a dimension /IT and
//! /Measure. A /KPDF dictionary preserves details the standard cannot express.
//! Page scales live in /VP; each scale's /Measure is an indirect object shared
//! by its viewports and measurements.
//!
//! Written with lopdf as incremental updates, never touching the original
//! bytes. lopdf holds real numbers as 32 bits; see `docs/design-log.md`.
//!
//! - `write`: appending viewports and markups
//! - `read`: reading them back
//! - `layers`: layers as optional content groups
//! - `measure`: a scale as a /Measure dictionary and back
//! - `appearance`: the /AP stream other viewers draw
//! - `count`: versioned private count marker metadata
//! - `curve`: exact private curves and their sampled polygon, polyline, or ink fallback
//! - `values`: numbers, text, dates and kept values
//! - `zorder`: a markup's exact stacking rank in /KPDF, and older files' real /Z
//!
//! PATH: crates/pdf-io/src/lib.rs
//! CONSUMED BY: Kinetic PDF's engine and PDF persistence tests

pub mod appearance;
pub mod layers;
pub mod measure;
pub mod markdown;
pub mod read;
pub mod values;
pub mod write;
pub mod zorder;
mod count;
mod curve;
mod text;

use std::fmt;

pub use read::{read, Read};
pub use write::append;

use markup_model::PageIndex;
use pdf_content::lopdf;

#[derive(Debug)]
pub enum Error {
    Pdf(lopdf::Error),
    NoPage(PageIndex),
    /// Something valid that this doesn't handle yet.
    Unsupported(String),
    /// Something malformed.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Pdf(e) => write!(f, "{e}"),
            Error::NoPage(p) => write!(f, "there's no page {}", p + 1),
            Error::Unsupported(what) => write!(f, "{what} isn't supported yet"),
            Error::Invalid(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<lopdf::Error> for Error {
    fn from(e: lopdf::Error) -> Error {
        Error::Pdf(e)
    }
}
