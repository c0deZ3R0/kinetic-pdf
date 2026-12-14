//! Curve codec - Exact private paths and rings alongside sampled PDF geometry.
//!
//! Private coordinates use round-trippable decimal strings, not lopdf's f32
//! PDF reals. The sampled fallback is fingerprinted to detect outside edits.
//!
//! PATH: crates/pdf-io/src/curve.rs
//! CONSUMED BY: pdf-io's annotation reader and writer

use markup_model::hash::geom_hash_hex;
use markup_model::{Geometry, MarkupKind, Pt};
use pdf_content::lopdf::{Dictionary, Document, Object};

use crate::values::{get, number_of, points, read_text, resolve, text};
use crate::Error;

pub(crate) const ANCHORS: &[u8] = b"PathAnchors";
pub(crate) const CONTROLS: &[u8] = b"PathControls";
pub(crate) const HOLES: &[u8] = b"PathHoles";
pub(crate) const VERTICES_HASH: &[u8] = b"PathVerticesHash";
pub(crate) const KEYS: &[&[u8]] = &[ANCHORS, CONTROLS, HOLES, VERTICES_HASH];

pub(crate) fn present(dict: &Dictionary) -> bool {
    KEYS.iter().any(|key| dict.has(key))
}

fn pdf_finite(p: Pt) -> bool {
    (p.x as f32).is_finite() && (p.y as f32).is_finite()
}

fn valid_ring(pts: &[Pt], controls: &[Option<Pt>]) -> bool {
    valid_vertices(pts, 2)
        && controls.len() == pts.len()
        && (pts.len() >= 3 || (pts[0] != pts[1] && has_curve(controls)))
        && controls.iter().flatten().copied().all(pdf_finite)
}

/// Two anchors can define a D or a lens, but only if the sampled ring really
/// encloses an area, including after rounding to standard PDF coordinates.
fn valid_short_ring(anchors: &[Pt], sampled: &[Pt]) -> bool {
    anchors.len() != 2 || (markup_model::geom::is_simple(sampled)
        && markup_model::geom::is_simple(&sampled.iter().copied().map(pdf_point).collect::<Vec<_>>()))
}

fn valid_short_rings(pts: &[Pt], holes: &[Vec<Pt>], sampled_pts: &[Pt], sampled_holes: &[Vec<Pt>]) -> bool {
    valid_short_ring(pts, sampled_pts) && holes.len() == sampled_holes.len()
        && holes.iter().zip(sampled_holes).all(|(anchors, samples)| valid_short_ring(anchors, samples))
}

fn has_curve(controls: &[Option<Pt>]) -> bool {
    controls.iter().any(Option::is_some)
}

fn valid_path(anchors: &[Pt], controls: &[Option<Pt>]) -> bool {
    valid_vertices(anchors, 2) && controls.len() == anchors.len() - 1 && has_curve(controls) && controls.iter().flatten().copied().all(pdf_finite)
}

fn valid_polygon(pts: &[Pt], controls: &[Option<Pt>], holes: &[Vec<Pt>], hole_controls: &[Vec<Option<Pt>>]) -> bool {
    valid_ring(pts, controls)
        && holes.len() == hole_controls.len()
        && holes.iter().zip(hole_controls).all(|(hole, controls)| valid_ring(hole, controls))
        && (has_curve(controls) || hole_controls.iter().any(|controls| has_curve(controls)))
}

pub(crate) fn valid_vertices(vertices: &[Pt], min: usize) -> bool {
    vertices.len() >= min && vertices.iter().copied().all(pdf_finite)
}

pub(crate) fn read_vertices(doc: &Document, obj: &Object, min: usize) -> Option<Vec<Pt>> {
    let (pairs, rest) = resolve(doc, obj)?.as_array().ok()?.as_chunks::<2>();
    if !rest.is_empty() || pairs.len() < min {
        return None;
    }
    pairs.iter().map(|[x, y]| {
        let p = Pt::new(number_of(doc, x)?, number_of(doc, y)?);
        pdf_finite(p).then_some(p)
    }).collect()
}

/// The standard shape another reader can use when the exact data is absent.
/// Sample only after validating the model's segment cardinality and numbers.
pub(crate) fn fallback(kind: MarkupKind, geometry: &Geometry) -> Result<Option<Geometry>, Error> {
    use MarkupKind::*;
    let invalid = || Error::Invalid(format!("{kind:?} markup with invalid curved geometry"));
    Ok(Some(match geometry {
        Geometry::CurvedPath { anchors, controls } => {
            if !matches!(kind, Length | Polylength | Line | Arrow | Pen) || !valid_path(anchors, controls) {
                return Err(invalid());
            }
            let pts = geometry.flattened_path();
            if !valid_vertices(&pts, 2) {
                return Err(invalid());
            }
            if kind == Pen { Geometry::Ink { strokes: vec![pts] } } else { Geometry::Polyline { pts } }
        }
        Geometry::CurvedPolygon { pts, controls, holes, hole_controls } => {
            if !matches!(kind, Polygon | Area | Perimeter | Volume) || !valid_polygon(pts, controls, holes, hole_controls) {
                return Err(invalid());
            }
            let (sampled_pts, sampled_holes) = geometry.flattened_polygon().ok_or_else(invalid)?;
            if !valid_vertices(&sampled_pts, 3) || !sampled_holes.iter().all(|h| valid_vertices(h, 3))
                || !valid_short_rings(pts, holes, &sampled_pts, &sampled_holes)
            {
                return Err(invalid());
            }
            Geometry::Polygon { pts: sampled_pts, holes: sampled_holes }
        }
        _ => return Ok(None),
    }))
}

fn exact_points(pts: &[Pt]) -> Object {
    Object::Array(pts.iter().flat_map(|p| [p.x, p.y]).map(|n| Object::string_literal(format!("{n:e}"))).collect())
}

fn exact_number(doc: &Document, obj: &Object) -> Option<f64> {
    let bytes = resolve(doc, obj)?.as_str().ok()?;
    // A shortest scientific representation of any f64 needs less than this.
    if bytes.len() > 32 {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn exact_point(doc: &Document, [x, y]: &[Object; 2]) -> Option<Pt> {
    Some(Pt::new(exact_number(doc, x)?, exact_number(doc, y)?))
}

fn pdf_point(p: Pt) -> Pt {
    Pt::new(f64::from(p.x as f32), f64::from(p.y as f32))
}

fn fallback_hash(geometry: &Geometry) -> String {
    // Hash the PDF-real projection, including values that underflow to zero.
    let mut projected = geometry.clone();
    projected.for_each_point_mut(|p| *p = pdf_point(*p));
    geom_hash_hex(&projected, None)
}

fn write_segments(dict: &mut Dictionary, anchors: &[Pt], controls: &[Option<Pt>]) {
    dict.set(ANCHORS.to_vec(), exact_points(anchors));
    dict.set(CONTROLS.to_vec(), Object::Array(controls.iter().map(|p| p.map_or(Object::Null, |p| exact_points(&[p]))).collect()));
}

pub(crate) fn write(dict: &mut Dictionary, geometry: &Geometry, fallback: &Geometry) {
    match geometry {
        Geometry::CurvedPath { anchors, controls } => write_segments(dict, anchors, controls),
        Geometry::CurvedPolygon { pts, controls, holes, hole_controls } => {
            write_segments(dict, pts, controls);
            let exact_holes: Vec<_> = holes.iter().zip(hole_controls).map(|(pts, controls)| {
                let mut hole = Dictionary::new();
                write_segments(&mut hole, pts, controls);
                Object::Dictionary(hole)
            }).collect();
            dict.set(HOLES.to_vec(), exact_holes);
            // Standard /Polygon has no hole field. Preserve sampled cutouts in
            // the legacy /KPDF /Holes, as well as drawing them in the /AP.
            if let Geometry::Polygon { holes, .. } = fallback {
                if !holes.is_empty() {
                    dict.set("Holes", holes.iter().map(|h| points(h)).collect::<Vec<_>>());
                }
            }
        }
        _ => return,
    }
    // Compare against what we published, not a new flattening: a different
    // viewer may edit the samples, or our own sampling algorithm may change.
    dict.set(VERTICES_HASH.to_vec(), text(&fallback_hash(fallback)));
}

fn read_segments(doc: &Document, dict: &Dictionary, closed: bool) -> Option<(Vec<Pt>, Vec<Option<Pt>>)> {
    let entries = get(doc, dict, ANCHORS)?.as_array().ok()?;
    let (pairs, rest) = entries.as_chunks::<2>();
    if !rest.is_empty() || pairs.len() < 2 {
        return None;
    }
    let controls = get(doc, dict, CONTROLS)?.as_array().ok()?;
    let expected = if closed { pairs.len() } else { pairs.len() - 1 };
    if controls.len() != expected {
        return None;
    }
    let anchors = pairs.iter().map(|pair| exact_point(doc, pair)).collect::<Option<_>>()?;
    let controls = controls.iter().map(|o| match resolve(doc, o)? {
        Object::Null => Some(None),
        Object::Array(p) => Some(Some(exact_point(doc, p.as_slice().try_into().ok()?)?)),
        _ => None,
    }).collect::<Option<_>>()?;
    Some((anchors, controls))
}

pub(crate) fn read(doc: &Document, dict: &Dictionary, sampled: &Geometry) -> Option<Geometry> {
    if read_text(doc, dict, VERTICES_HASH)? != fallback_hash(sampled) {
        return None;
    }
    match sampled {
        Geometry::Polyline { .. } | Geometry::Ink { .. } if !dict.has(HOLES) => {
            let (anchors, controls) = read_segments(doc, dict, false)?;
            valid_path(&anchors, &controls).then_some(Geometry::CurvedPath { anchors, controls })
        }
        Geometry::Polygon { pts: sampled_pts, holes: sampled_holes } => {
            let (pts, controls) = read_segments(doc, dict, true)?;
            let entries = get(doc, dict, HOLES)?.as_array().ok()?;
            if entries.len() != sampled_holes.len() {
                return None;
            }
            let mut holes = Vec::with_capacity(entries.len());
            let mut hole_controls = Vec::with_capacity(entries.len());
            for entry in entries {
                let (ring, ring_controls) = read_segments(doc, resolve(doc, entry)?.as_dict().ok()?, true)?;
                holes.push(ring);
                hole_controls.push(ring_controls);
            }
            if !valid_polygon(&pts, &controls, &holes, &hole_controls) || !valid_short_rings(&pts, &holes, sampled_pts, sampled_holes) {
                return None;
            }
            let short_ring = pts.len() == 2 || holes.iter().any(|h| h.len() == 2);
            let geometry = Geometry::CurvedPolygon { pts, controls, holes, hole_controls };
            if short_ring && fallback(MarkupKind::Area, &geometry).is_err() {
                return None;
            }
            Some(geometry)
        }
        _ => None,
    }
}
