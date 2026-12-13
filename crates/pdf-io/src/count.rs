//! Count marker persistence in /KPDF, separate from the measured centres.
//!
//! Version 1 stores the nominal size in PDF points and a builtin name or an
//! inline UTF-8 SVG string. Reading applies the shared count-marker validator.
//!
//! PATH: crates/pdf-io/src/count.rs
//! CONSUMED BY: pdf-io's annotation reader and writer

use markup_model::count::{CompiledCountMarker, CountMarker, CountSymbol, MAX_SVG_BYTES};
use markup_model::markup::RawValue;
use markup_model::{Geometry, Markup, MarkupKind};
use pdf_content::lopdf::{dictionary, Dictionary, Document, Object, StringFormat};

use crate::values::{get, name, number, read_name, real, to_raw};

pub(crate) const KEY: &[u8] = b"CountMarker";

pub(crate) fn read(doc: &Document, kpdf: &Dictionary, width: f64) -> Option<CountMarker> {
    let entry = get(doc, kpdf, KEY)?.as_dict().ok()?;
    if get(doc, entry, b"V")?.as_i64().ok()? != 1 {
        return None;
    }
    let size_pt = number(doc, entry, b"SizePt")?;
    let symbol = match read_name(doc, entry, b"Kind")? {
        b"plus" => CountSymbol::Plus,
        b"x" => CountSymbol::X,
        b"circle" => CountSymbol::Circle,
        b"square" => CountSymbol::Square,
        b"triangle" => CountSymbol::Triangle,
        b"diamond" => CountSymbol::Diamond,
        b"svg" => {
            let bytes = get(doc, entry, b"SVG")?.as_str().ok()?;
            if bytes.len() > MAX_SVG_BYTES {
                return None;
            }
            CountSymbol::Svg { svg: std::str::from_utf8(bytes).ok()?.to_owned() }
        }
        _ => return None,
    };
    let marker = CountMarker { size_pt, symbol };
    marker.validate_for_width(width).ok()?;
    Some(marker)
}

pub(crate) fn compile_markup(m: &Markup) -> Option<CompiledCountMarker> {
    if m.kind == MarkupKind::Count && matches!(&m.geometry, Geometry::Points { .. }) {
        m.style.count_marker.as_ref()?.compile_for_width(m.style.width).ok()
    } else {
        None
    }
}

pub(crate) fn write(marker: &CountMarker) -> Dictionary {
    let mut entry = dictionary! { "V" => 1, "Kind" => name(marker.symbol.name()), "SizePt" => real(marker.size_pt) };
    if let CountSymbol::Svg { svg } = &marker.symbol {
        entry.set("SVG", Object::String(svg.as_bytes().to_vec(), StringFormat::Hexadecimal));
    }
    entry
}

/// Keep an unsupported entry when it fits a bounded raw representation. As
/// with other private metadata, indirect objects stay in the original PDF.
/// Streams can't be represented losslessly as raw values, so don't copy them.
pub(crate) fn keep_raw(entry: &Object) -> Option<RawValue> {
    fn fits(entry: &Object, depth: usize, budget: &mut usize) -> Option<()> {
        if depth > 16 {
            return None;
        }
        *budget = budget.checked_sub(16)?;
        match entry {
            Object::Array(items) => {
                for item in items {
                    fits(item, depth + 1, budget)?;
                }
            }
            Object::Dictionary(dict) => {
                for (key, value) in dict.iter() {
                    *budget = budget.checked_sub(key.len())?;
                    fits(value, depth + 1, budget)?;
                }
            }
            Object::Name(bytes) | Object::String(bytes, _) => *budget = budget.checked_sub(bytes.len())?,
            Object::Stream(_) => return None,
            _ => {}
        }
        Some(())
    }
    fits(entry, 0, &mut (MAX_SVG_BYTES + 4096))?;
    Some(to_raw(entry))
}
