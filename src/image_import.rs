//! Image import and adjustments — self-contained one-page PDF art for placed clips.
//!
//! Synchronous and bounded; callers run it off the UI thread. No file,
//! network or font lookups. Raster samples are treated as sRGB (gray as
//! DeviceGray); embedded colour profiles are not applied.
//!
//! PATH: src/image_import.rs
//! CONSUMED BY: image insertion and replacement (desktop, clipboard and MCP)

pub(crate) mod effects;
mod jpeg;
mod svg;

use std::fmt;
use std::io::{self, Cursor, Write};

use flate2::{write::ZlibEncoder, Compression};
use markup_model::ClipArt;
use pdf_content::lopdf::{dictionary, Dictionary, Document, Object, Stream};

use crate::control::content_batch::MAX_ART_BYTES;

/// Input limit for encoded images. Transport limits may be smaller.
pub const MAX_ENCODED_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 16 * 1024 * 1024;
pub const MAX_RASTER_SIDE: u32 = 16_384; // GPU JPEG decoder's dimension limit
pub use svg::{MAX_SVG_BYTES, MAX_SVG_DEPTH, MAX_SVG_NODES, MAX_SVG_PATH_SEGMENTS, MAX_SVG_SIDE_PT};

const DEFAULT_DPI: f64 = 96.0;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

pub enum ImageSource {
    Png(Vec<u8>),
    Jpeg(Vec<u8>),
    Svg(Vec<u8>),
    /// Straight (non-premultiplied) RGBA8, top row first; no row padding.
    Rgba { width: u32, height: u32, pixels: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format { Png, Jpeg, Svg }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    Invalid(String),
    Unsupported(String),
    Limit(&'static str),
    Pdf(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "Invalid image: {reason}"),
            Self::Unsupported(feature) => write!(f, "Unsupported image feature: {feature}"),
            Self::Limit(reason) => f.write_str(reason),
            Self::Pdf(reason) => write!(f, "Could not create the image PDF: {reason}"),
        }
    }
}

impl std::error::Error for ImportError {}

fn invalid(reason: impl Into<String>) -> ImportError { ImportError::Invalid(reason.into()) }
fn unsupported(feature: impl Into<String>) -> ImportError { ImportError::Unsupported(feature.into()) }

/// Identifies likely image format from contents, not the name. Import still
/// validates it. SVG sniffing only reads a bounded prefix of the XML prolog.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(PNG_MAGIC) { return Some(Format::Png); }
    if bytes.starts_with(b"\xff\xd8\xff") { return Some(Format::Jpeg); }
    svg::sniff(bytes).then_some(Format::Svg)
}

pub fn import(source: ImageSource) -> Result<ClipArt, ImportError> {
    match source {
        ImageSource::Png(bytes) => { encoded_limit(&bytes)?; png(bytes) }
        ImageSource::Jpeg(bytes) => { encoded_limit(&bytes)?; jpeg::import(bytes) }
        ImageSource::Svg(bytes) => { encoded_limit(&bytes)?; svg::import(&bytes) }
        ImageSource::Rgba { width, height, pixels } => {
            let len = pixel_count(width, height)? * 4;
            if pixels.len() != len { return Err(invalid("RGBA byte count does not match its dimensions")); }
            samples(width, height, png::ColorType::Rgba, &pixels, [DEFAULT_DPI; 2])
        }
    }
}

fn encoded_limit(bytes: &[u8]) -> Result<(), ImportError> {
    if bytes.len() > MAX_ENCODED_BYTES { return Err(ImportError::Limit("Encoded image exceeds 32 MiB")); }
    Ok(())
}

fn pixel_count(width: u32, height: u32) -> Result<usize, ImportError> {
    if width == 0 || height == 0 { return Err(invalid("image dimensions must be positive")); }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS { return Err(ImportError::Limit("Image exceeds 16,777,216 pixels")); }
    if width.max(height) > MAX_RASTER_SIDE { return Err(ImportError::Limit("Image exceeds 16,384 pixels on one side")); }
    Ok(pixels as usize)
}

fn sane_dpi(dpi: [f64; 2]) -> Option<[f64; 2]> {
    dpi.iter().all(|d| (10.0..=2400.0).contains(d)).then_some(dpi)
}

fn point_size(width: u32, height: u32, dpi: [f64; 2]) -> [f64; 2] {
    // lopdf stores PDF real numbers as f32; use the same size for the clip.
    [f64::from((f64::from(width) * 72.0 / dpi[0]) as f32), f64::from((f64::from(height) * 72.0 / dpi[1]) as f32)]
}

fn png(bytes: Vec<u8>) -> Result<ClipArt, ImportError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let error = |e| invalid(format!("PNG: {e}"));
    let header = decoder.read_header_info().map_err(error)?;
    pixel_count(header.width, header.height)?;
    let mut reader = decoder.read_info().map_err(error)?;
    let info = reader.info();
    if info.animation_control.is_some() { return Err(unsupported("animated PNG (APNG)")); }
    let dpi = info.pixel_dims.filter(|dims| dims.unit == png::Unit::Meter)
        .and_then(|dims| sane_dpi([f64::from(dims.xppu) * 0.0254, f64::from(dims.yppu) * 0.0254]))
        .unwrap_or([DEFAULT_DPI; 2]);
    let len = reader.output_buffer_size().ok_or(ImportError::Limit("PNG decoded buffer is too large"))?;
    let mut pixels = vec![0; len];
    let frame = reader.next_frame(&mut pixels).map_err(error)?;
    reader.finish().map_err(error)?;
    samples(frame.width, frame.height, frame.color_type, &pixels[..frame.buffer_size()], dpi)
}

fn image_dict(width: u32, height: u32, gray: bool) -> Dictionary {
    dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => width, "Height" => height,
        "BitsPerComponent" => 8, "ColorSpace" => if gray { "DeviceGray" } else { "DeviceRGB" },
    }
}

fn deflated(mut dict: Dictionary, samples: &[u8]) -> Result<Stream, ImportError> {
    let pdf_error = |e: io::Error| ImportError::Pdf(e.to_string());
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(samples).map_err(pdf_error)?;
    dict.set("Filter", "FlateDecode");
    Ok(Stream::new(dict, encoder.finish().map_err(pdf_error)?))
}

fn samples(width: u32, height: u32, colour: png::ColorType, pixels: &[u8], dpi: [f64; 2]) -> Result<ClipArt, ImportError> {
    use png::ColorType::*;
    let mut doc = Document::with_version("1.4");
    let mut dict = image_dict(width, height, matches!(colour, Grayscale | GrayscaleAlpha));
    let mut planes = Vec::new();
    let samples = match colour {
        Rgb | Grayscale => pixels,
        Rgba | GrayscaleAlpha => {
            let channels = colour.samples();
            planes.reserve(pixels.len() / channels * (channels - 1));
            let mut alpha = Vec::with_capacity(pixels.len() / channels);
            for sample in pixels.chunks_exact(channels) {
                planes.extend_from_slice(&sample[..channels - 1]);
                alpha.push(sample[channels - 1]);
            }
            if alpha.iter().any(|&value| value != 255) {
                let mask = doc.add_object(deflated(image_dict(width, height, true), &alpha)?);
                dict.set("SMask", mask);
            }
            &planes
        }
        Indexed => return Err(invalid("PNG palette could not be expanded")),
    };
    let image = deflated(dict, samples)?;
    image_pdf(doc, image, point_size(width, height, dpi), 1)
}

fn image_pdf(mut doc: Document, image: Stream, [w, h]: [f64; 2], orientation: u16) -> Result<ClipArt, ImportError> {
    // EXIF orientations expressed in PDF space (y up), including the four
    // that exchange width and height. Samples themselves are never rotated.
    let (matrix, size) = match orientation {
        2 => ([-w, 0.0, 0.0, h, w, 0.0], [w, h]),
        3 => ([-w, 0.0, 0.0, -h, w, h], [w, h]),
        4 => ([w, 0.0, 0.0, -h, 0.0, h], [w, h]),
        5 => ([0.0, -w, -h, 0.0, h, w], [h, w]),
        6 => ([0.0, -w, h, 0.0, 0.0, w], [h, w]),
        7 => ([0.0, w, h, 0.0, 0.0, 0.0], [h, w]),
        8 => ([0.0, w, -h, 0.0, h, 0.0], [h, w]),
        _ => ([w, 0.0, 0.0, h, 0.0, 0.0], [w, h]),
    };
    let [a, b, c, d, e, f] = matrix;
    let image = doc.add_object(image);
    let contents = doc.add_object(Stream::new(Dictionary::new(), format!("q {a} {b} {c} {d} {e} {f} cm /Im Do Q\n").into_bytes()));
    let pages = doc.new_object_id();
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), size[0].into(), size[1].into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image } }, "Contents" => contents,
    });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }));
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut pdf = BoundedPdf::default();
    if let Err(error) = doc.save_to(&mut pdf) {
        return Err(if pdf.exceeded { pdf_limit() } else { ImportError::Pdf(error.to_string()) });
    }
    clip(pdf.bytes, size)
}

fn pdf_limit() -> ImportError { ImportError::Limit("Image PDF exceeds 32 MiB") }

fn clip(pdf: Vec<u8>, size: [f64; 2]) -> Result<ClipArt, ImportError> {
    if pdf.len() > MAX_ART_BYTES { return Err(pdf_limit()); }
    Ok(ClipArt::new(pdf, size))
}

#[derive(Default)]
struct BoundedPdf { bytes: Vec<u8>, exceeded: bool }

impl Write for BoundedPdf {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_ART_BYTES - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("Image PDF exceeds 32 MiB"));
        }
        self.bytes.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
