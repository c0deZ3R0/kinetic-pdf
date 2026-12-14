//! Markup anchors - turn an anchor on a displayed sheet into PDF points or bands.
//!
//! Page fractions follow the sheet as displayed (rotation and crop applied); text
//! quotes become one highlight band per line from the page's selectable glyphs;
//! quads are taken as given, each a valid box.
//! Render pixels are resolved by the caller first, since only the live app knows
//! which render an id belongs to; vector shapes are traced by `place` itself
//! (`trace`) and refused here. Only explicit scratchpad points may extend off paper.
//!
//! PATH: src/app/control/markups/anchor.rs
//! CONSUMED BY: src/app/control/markups/place.rs (placement core)
use crate::control::markups::Anchor;
use crate::control::{Error, ErrorCode};
use crate::domain::{PageGeometry, PdfBox, TextChar};

/// Points accepted in one anchor.
const MOST_POINTS: usize = 4096;
/// Longest quote, in bytes.
const MOST_QUOTE: usize = 4096;

/// An anchor in PDF points: vertices, or highlight bands for a text quote.
pub(super) struct Resolved {
    pub(super) points: Vec<[f32; 2]>,
    pub(super) quads: Vec<PdfBox>,
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorCode::InvalidParameters, message)
}

/// Resolves `anchor` on a sheet shown with `geometry`. `chars` is the page's
/// selectable text, needed only for a quote. Render pixels must already have
/// been converted to `PdfPoints`.
pub(super) fn resolve(anchor: &Anchor, geometry: PageGeometry, chars: Option<&[TextChar]>) -> Result<Resolved, Error> {
    let resolved = match anchor {
        Anchor::ScratchpadPoints { points } => {
            let mut workspace = geometry;
            workspace.bounds = scratch_bounds(geometry);
            let result = Resolved { points: points.clone(), quads: Vec::new() };
            check_on_page(&result, workspace)?;
            return Ok(result);
        }
        Anchor::PdfPoints { points } => Resolved { points: points.clone(), quads: Vec::new() },
        Anchor::PageFractions { points } => from_fractions(points, geometry)?,
        Anchor::Text { quote, occurrence } => from_quote(quote, *occurrence, chars)?,
        Anchor::Quads { quads } => from_quads(quads)?,
        Anchor::RenderPixels { .. } => return Err(invalid("Resolve render pixels against their render before placing")),
        Anchor::VectorMatches { .. } => return Err(invalid("Use vector_matches with count place or replace, not preview or reshape")),
        Anchor::VectorShapes { .. } => {
            return Err(Error::new(ErrorCode::Unsupported, "Vector shapes only anchor new areas in place (check them with validate_only); preview and reshape take points"));
        }
    };
    check_on_page(&resolved, geometry)?;
    Ok(resolved)
}

fn from_fractions(points: &[[f32; 2]], geometry: PageGeometry) -> Result<Resolved, Error> {
    let in_range = |n: &f32| n.is_finite() && (0.0..=1.0).contains(n);
    if !points.iter().flatten().all(in_range) {
        return Err(invalid("Page fractions must be between 0 and 1"));
    }
    let points = points
        .iter()
        .map(|&[x, y]| {
            let (x, y) = geometry.from_view(x, y);
            [x, y]
        })
        .collect();
    Ok(Resolved { points, quads: Vec::new() })
}

/// Bands as given: each must be a finite box with width and height.
fn from_quads(quads: &[crate::control::PdfRect]) -> Result<Resolved, Error> {
    if quads.is_empty() {
        return Err(invalid("Give at least one quad"));
    }
    let quads = quads.iter().map(|&quad| super::super::checked_rect(quad)).collect::<Result<_, _>>()?;
    Ok(Resolved { points: Vec::new(), quads })
}

fn from_quote(quote: &str, occurrence: u32, chars: Option<&[TextChar]>) -> Result<Resolved, Error> {
    if quote.is_empty() || quote.len() > MOST_QUOTE || occurrence == 0 {
        return Err(invalid("A text anchor needs a quote of at most 4096 bytes and a one-based occurrence"));
    }
    let chars = chars.ok_or_else(|| Error::new(ErrorCode::Busy, "Read this page's text, then retry the text anchor"))?;
    let needle: Vec<char> = quote.chars().collect();
    let start = chars
        .windows(needle.len())
        .enumerate()
        .filter(|(_, run)| run.iter().map(|c| c.ch).eq(needle.iter().copied()))
        .nth(occurrence as usize - 1)
        .map(|(at, _)| at)
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "That occurrence of the quote is not on this page; check the text and occurrence"))?;
    let quads = crate::selection::bands(chars, start..start + needle.len());
    if quads.is_empty() {
        return Err(Error::new(ErrorCode::Unsupported, "The matched text has no selectable glyph bounds; use a geometric anchor"));
    }
    Ok(Resolved { points: Vec::new(), quads })
}

/// Bound untrusted coordinates for numeric safety, independently of pan range.
pub(super) fn scratch_bounds(g: PageGeometry) -> PdfBox {
    const LIMIT: f32 = 1_000_000.;
    let b = g.bounds;
    PdfBox { left: b.left - LIMIT, right: b.right + LIMIT, bottom: b.bottom - LIMIT, top: b.top + LIMIT }
}

fn check_on_page(resolved: &Resolved, geometry: PageGeometry) -> Result<(), Error> {
    let page = geometry.bounds;
    let point_on_page = |&[x, y]: &[f32; 2]| x.is_finite() && y.is_finite() && page.contains(x, y);
    let quad_on_page = |q: &PdfBox| page.contains(q.left, q.bottom) && page.contains(q.right, q.top);
    if resolved.points.len() > MOST_POINTS {
        return Err(invalid("An anchor may have at most 4096 points"));
    }
    if !resolved.points.iter().all(point_on_page) || !resolved.quads.iter().all(quad_on_page) {
        return Err(invalid("The placement lies outside the visible page; read page_bounds and keep points inside it"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(rotation: u8) -> PageGeometry {
        PageGeometry { rotation, bounds: PdfBox { left: 30.0, bottom: 50.0, right: 430.0, top: 650.0 } }
    }

    fn glyphs(text: &str) -> Vec<TextChar> {
        text.chars()
            .enumerate()
            .map(|(i, ch)| TextChar {
                ch,
                bounds: Some(PdfBox { left: 10.0 + i as f32 * 12.0, bottom: 10.0, right: 20.0 + i as f32 * 12.0, top: 20.0 }),
                ink_bounds: None,
            })
            .collect()
    }

    #[test]
    fn fractions_round_trip_through_every_rotation_and_an_offset_crop_box() {
        for rotation in 0..4 {
            let geometry = page(rotation);
            let fractions = vec![[0.2, 0.3], [0.8, 0.9]];
            let resolved = resolve(&Anchor::PageFractions { points: fractions.clone() }, geometry, None).unwrap();
            for (pdf, fraction) in resolved.points.iter().zip(fractions) {
                let (x, y) = geometry.to_view(pdf[0], pdf[1]);
                assert!((x - fraction[0]).abs() < 1e-5 && (y - fraction[1]).abs() < 1e-5);
            }
            let off_page = Anchor::PdfPoints { points: vec![[0.0, 0.0]] };
            assert_eq!(resolve(&off_page, geometry, None).err().unwrap().code, ErrorCode::InvalidParameters);
        }
    }

    #[test]
    fn quotes_are_exact_and_need_the_page_text() {
        let chars = glyphs("測定 測定");
        let geometry = PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 100.0, top: 100.0 } };
        let quote = |occurrence| Anchor::Text { quote: "測定".into(), occurrence };
        let second = resolve(&quote(2), geometry, Some(&chars)).unwrap();
        assert!(second.quads[0].left >= 46.0);
        assert_eq!(resolve(&quote(3), geometry, Some(&chars)).err().unwrap().code, ErrorCode::NotFound);
        assert_eq!(resolve(&quote(1), geometry, None).err().unwrap().code, ErrorCode::Busy);
        assert_eq!(resolve(&quote(0), geometry, Some(&chars)).err().unwrap().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn unresolved_render_pixels_and_bad_fractions_are_refused() {
        let pixels = Anchor::RenderPixels { render_id: "r".into(), points: vec![[1.0, 1.0]] };
        assert!(resolve(&pixels, page(0), None).is_err());
        let outside = Anchor::PageFractions { points: vec![[1.5, 0.5]] };
        assert!(resolve(&outside, page(0), None).is_err());
    }
}
