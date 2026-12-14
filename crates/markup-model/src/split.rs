//! Split - partition markups with a finite, open cutter in PDF user space.
//!
//! Transverse crossings drive splits. Paths keep traversal order; polygon
//! seams are zero-width and may meet existing boundaries at tangencies.
//! Curved paths and rings retain their quadratic boundary segments. No document state is edited.
//!
//! PATH: crates/markup-model/src/split.rs
//! CONSUMED BY: the app's Split tool and markup-model geometry tests.

mod curves;

use i_overlay::core::fill_rule::FillRule;
use i_overlay::float::slice::FloatSlice;

use crate::{geom, quantity::valid_rings, Geometry, Markup, MarkupId, MarkupKind, Pt, Rect};

/// Outcome for one original. Only `Pieces` should replace the original.
#[derive(Clone, Debug, PartialEq)]
pub enum SplitResult {
    Miss,
    Unsupported,
    Pieces(Vec<Markup>),
}

/// Split `markup` without extending or closing the cutter. A touch at either
/// end of an open path is not a crossing. Polygon cuts must separate material
/// into multiple valid regions. Unhandled shapes or opaque payloads are left intact.
pub fn split_markup(markup: &Markup, cutter: &[Pt]) -> SplitResult {
    use Geometry::*;
    use MarkupKind as Kind;

    if !cutter.iter().all(|p| p.is_finite()) || !markup.geometry.is_finite() {
        return SplitResult::Miss;
    }
    let cutter = Path::new(cutter, false);
    if cutter.edge_count() == 0 {
        return SplitResult::Miss;
    }
    let geometries = match (markup.kind, &markup.geometry) {
        (Kind::Length | Kind::Line | Kind::Polylength | Kind::Pen, Line { a, b }) => {
            cut_path(&[*a, *b], &cutter).into_iter().map(|pts| Line { a: pts[0], b: pts[1] }).collect()
        }
        (Kind::Length | Kind::Line | Kind::Polylength | Kind::Pen, Polyline { pts }) => {
            cut_path(pts, &cutter).into_iter().map(|pts| Polyline { pts }).collect()
        }
        (Kind::Length | Kind::Line | Kind::Polylength | Kind::Pen, CurvedPath { anchors, controls }) => {
            match curves::path(markup.kind, anchors, controls, &cutter) {
                Ok(pieces) => pieces,
                Err(()) => return SplitResult::Unsupported,
            }
        }
        (Kind::Polygon | Kind::Area | Kind::Perimeter | Kind::Volume, CurvedPolygon { pts, controls, holes, hole_controls }) => {
            // Don't tessellate every curved region on the page for a local gesture.
            if markup.geometry.bounds().is_some_and(|bounds| !cutter.pts.windows(2).any(|w| Rect::from_corners(w[0], w[1]).intersects(&bounds))) {
                return SplitResult::Miss;
            }
            match curves::region(pts, controls, holes, hole_controls, &cutter) {
                Ok(pieces) => pieces,
                Err(()) => return SplitResult::Unsupported,
            }
        }
        (Kind::Pen, Ink { strokes }) => cut_ink(strokes, &cutter),
        (Kind::Polygon | Kind::Area | Kind::Perimeter | Kind::Volume, Polygon { pts, holes }) => {
            match cut_polygon(pts, holes, &cutter) {
                Ok(geometries) => geometries,
                Err(()) => return SplitResult::Unsupported,
            }
        }
        _ => return if crosses_unhandled(markup, &cutter) { SplitResult::Unsupported } else { SplitResult::Miss },
    };
    if geometries.len() < 2 {
        return SplitResult::Miss;
    }
    let extras = &markup.extras;
    // Unknown annotation keys can contain relationships or geometry for the
    // complete original. Neither copying them to each piece nor dropping them is safe.
    if !extras.raw.is_empty() || !extras.raw_kpdf.is_empty() || extras.text.is_some() || extras.clip.is_some() {
        return SplitResult::Unsupported;
    }
    SplitResult::Pieces(geometries.into_iter().map(|geometry| {
        let mut piece = markup.clone();
        piece.id = MarkupId::new();
        piece.geometry = geometry;
        piece.extras.foreign_nm = None;
        piece.extras.missing_pdf_name = false;
        piece.extras.changed_externally = false;
        piece
    }).collect())
}

// Positions are ordered by edge index, then by fraction along that edge. In
// particular, two visits to the same user-space point need not be the same cut.
const PARAM_EPS: f64 = 1e-12;

struct Path {
    pts: Vec<Pt>,
    closed: bool,
}

impl Path {
    fn new(pts: &[Pt], closed: bool) -> Self {
        let mut pts = pts.to_vec();
        pts.dedup();
        if closed && pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        Self { pts, closed }
    }

    fn edge_count(&self) -> usize {
        if self.closed && self.pts.len() > 1 { self.pts.len() } else { self.pts.len().saturating_sub(1) }
    }

    fn edge(&self, i: usize) -> (Pt, Pt) {
        (self.pts[i], self.pts[(i + 1) % self.pts.len()])
    }

    fn pos(&self, i: usize, t: f64) -> f64 {
        if t <= PARAM_EPS {
            i as f64
        } else if t >= 1.0 - PARAM_EPS {
            (if self.closed { (i + 1) % self.pts.len() } else { i + 1 }) as f64
        } else {
            i as f64 + t
        }
    }

    fn point(&self, pos: f64) -> Pt {
        let i = pos as usize;
        if pos.fract() == 0.0 {
            self.pts[i]
        } else {
            let (a, b) = self.edge(i);
            a + (b - a) * pos.fract()
        }
    }

    fn rays(&self, pos: f64) -> Option<[Pt; 2]> {
        let i = pos as usize;
        if pos.fract() != 0.0 {
            let (a, b) = self.edge(i);
            return Some([a - b, b - a]);
        }
        let n = self.pts.len();
        if !self.closed && (i == 0 || i == n - 1) {
            return None;
        }
        let p = self.pts[i];
        Some([self.pts[(i + n - 1) % n] - p, self.pts[(i + 1) % n] - p])
    }

    fn span(&self, a: f64, from: Pt, b: f64, to: Pt) -> Vec<Pt> {
        let mut pts = vec![from];
        pts.extend_from_slice(&self.pts[a as usize + 1..b.ceil() as usize]);
        pts.push(to);
        pts
    }
}

fn transverse(a: Option<[Pt; 2]>, b: Option<[Pt; 2]>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    // Four incident rays must alternate between the two paths. Shared rays
    // indicate overlap, and a V-shaped path can touch without crossing.
    let unit = |p: Pt| p * (1.0 / p.len());
    let (a, b) = (a.map(unit), b.map(unit));
    if a.iter().any(|u| b.iter().any(|v| u.cross(*v).abs() <= PARAM_EPS && u.dot(*v) > 0.0)) {
        return false;
    }
    let angle = |p: Pt| p.y.atan2(p.x);
    let mut rays = [(angle(a[0]), false), (angle(a[1]), false), (angle(b[0]), true), (angle(b[1]), true)];
    rays.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    (0..4).all(|i| rays[i].1 != rays[(i + 1) % 4].1)
}

#[derive(Clone, Copy)]
struct Contact {
    target: f64,
    cutter: f64,
    point: Pt,
    crosses: bool,
}

fn same_pos(a: f64, b: f64) -> bool {
    (a - b).abs() <= PARAM_EPS
}

fn on_unit(t: f64) -> bool {
    (-PARAM_EPS..=1.0 + PARAM_EPS).contains(&t)
}

fn contacts(target: &Path, cutter: &Path, mut overlaps: Option<&mut Vec<(f64, f64)>>) -> Vec<Contact> {
    let mut out = Vec::new();
    let cutter_edges: Vec<_> = (0..cutter.edge_count()).map(|j| {
        let (c, d) = cutter.edge(j);
        (j, c, d, Rect::from_corners(c, d))
    }).collect();
    for i in 0..target.edge_count() {
        let (a, b) = target.edge(i);
        let bounds = Rect::from_corners(a, b);
        let r = b - a;
        for &(j, c, d, clip) in &cutter_edges {
            if !bounds.intersects(&clip) {
                continue;
            }
            let s = d - c;
            let det = r.cross(s);
            let mut add = |t, u, can_cross| {
                if on_unit(t) && on_unit(u) {
                    let (t, u) = (target.pos(i, t), cutter.pos(j, u));
                    out.push(Contact { target: t, cutter: u, point: target.point(t), crosses: can_cross && transverse(target.rays(t), cutter.rays(u)) });
                }
            };
            if det.abs() > PARAM_EPS * r.len() * s.len() {
                add((c - a).cross(s) / det, (c - a).cross(r) / det, true);
            } else if let Some(overlaps) = overlaps.as_deref_mut().filter(|_| geom::segments_intersect(a, b, c, d)) {
                // Record both ends as nodes and the coincident interval as
                // existing boundary, not a new seam.
                let rr = r.dot(r);
                let ss = s.dot(s);
                let (u, v) = ((a - c).dot(s) / ss, (b - c).dot(s) / ss);
                add(0.0, u, false);
                add(1.0, v, false);
                add((c - a).dot(r) / rr, 0.0, false);
                add((d - a).dot(r) / rr, 1.0, false);
                let (lo, hi) = (cutter.pos(j, u.min(v).max(0.0)), cutter.pos(j, u.max(v).min(1.0)));
                if hi - lo > PARAM_EPS {
                    overlaps.push((lo, hi));
                }
            }
        }
    }
    out
}

/// No split is represented by an empty result so uncut ink strokes can be
/// kept verbatim (including dots and repeated samples).
fn cut_path(pts: &[Pt], cutter: &Path) -> Vec<Vec<Pt>> {
    let path = Path::new(pts, false);
    let mut hits = contacts(&path, cutter, None);
    hits.retain(|h| h.crosses);
    hits.sort_unstable_by(|a, b| a.target.total_cmp(&b.target));
    hits.dedup_by(|a, b| same_pos(a.target, b.target));
    if hits.is_empty() {
        return Vec::new();
    }
    let mut pieces = Vec::with_capacity(hits.len() + 1);
    let (mut from, mut start) = (0.0, path.pts[0]);
    for h in hits {
        pieces.push(path.span(from, start, h.target, h.point));
        (from, start) = (h.target, h.point);
    }
    let last = path.edge_count() as f64;
    pieces.push(path.span(from, start, last, path.point(last)));
    pieces
}

fn cut_ink(strokes: &[Vec<Pt>], cutter: &Path) -> Vec<Geometry> {
    let mut pieces = Vec::new();
    let mut pending = Vec::new();
    for stroke in strokes {
        let mut parts = cut_path(stroke, cutter);
        let Some(tail) = parts.pop() else {
            pending.push(stroke.clone());
            continue;
        };
        for part in parts {
            pending.push(part);
            pieces.push(Geometry::Ink { strokes: std::mem::take(&mut pending) });
        }
        pending.push(tail);
    }
    if !pieces.is_empty() {
        pieces.push(Geometry::Ink { strokes: pending });
    }
    pieces
}

// Finer than rendering tolerances; refuse input rings that can collapse on
// this grid. Use the existing overlay engine's open-string operation.
const GRID: f64 = 1e8;

fn cut_polygon(pts: &[Pt], holes: &[Vec<Pt>], cutter: &Path) -> Result<Vec<Geometry>, ()> {
    let rings: Vec<_> = std::iter::once(pts).chain(holes.iter().map(Vec::as_slice)).map(|r| Path::new(r, true)).collect();
    let mut per_ring = Vec::with_capacity(rings.len());
    let mut hits = Vec::new();
    let mut overlaps = Vec::new();
    for ring in &rings {
        let ring_hits = contacts(ring, cutter, Some(&mut overlaps));
        hits.extend(ring_hits.iter().copied());
        per_ring.push(ring_hits);
    }
    let cuts = polygon_cuts(&rings, cutter, hits, overlaps);
    if cuts.is_empty() {
        return Ok(Vec::new());
    }
    valid_rings(pts, holes).map_err(|_| ())?;
    let mut area = 0.0;
    let mut budget = 0.0;
    let mut contours = Vec::with_capacity(rings.len());
    for (index, (ring, mut ring_hits)) in rings.iter().zip(per_ring).enumerate() {
        let ring_area = geom::signed_area(&ring.pts).abs();
        let error = 2.0 * geom::ring_perimeter(&ring.pts, 1.0, 1.0) / GRID;
        if !ring_area.is_finite() || ring_area <= error {
            return Err(());
        }
        area += if index == 0 { ring_area } else { -ring_area };
        budget += error;
        // Insert the same contact into both the polygon and the cutter, so
        // grid conversion can't round a seam endpoint away from its ring.
        ring_hits.retain(|h| h.target.fract() != 0.0);
        ring_hits.sort_unstable_by(|a, b| a.target.total_cmp(&b.target));
        ring_hits.dedup_by(|a, b| same_pos(a.target, b.target));
        let mut it = ring_hits.into_iter().peekable();
        let mut ring_with_nodes = Vec::new();
        for (i, &p) in ring.pts.iter().enumerate() {
            ring_with_nodes.push(p);
            while it.peek().is_some_and(|h| h.target as usize == i) {
                ring_with_nodes.push(it.next().unwrap().point);
            }
        }
        contours.push(coords(ring_with_nodes));
    }
    let shapes = contours.slice_by_fixed_scale_as::<i64>(&cuts, FillRule::EvenOdd, GRID).map_err(|_| ())?;
    let mut pieces = Vec::with_capacity(shapes.len());
    let mut remaining = area;
    for shape in shapes {
        let mut rings = shape.into_iter().map(|r| r.into_iter().map(|[x, y]| Pt::new(x, y)).collect::<Vec<_>>());
        let pts = rings.next().ok_or(())?;
        let holes: Vec<_> = rings.collect();
        valid_rings(&pts, &holes).map_err(|_| ())?;
        let net = geom::signed_area(&pts).abs() - holes.iter().map(|h| geom::signed_area(h).abs()).sum::<f64>();
        if !(net > 0.0 && net.is_finite()) {
            return Err(());
        }
        remaining -= net;
        pieces.push(Geometry::Polygon { pts, holes });
    }
    if pieces.is_empty() || !(area > 0.0 && remaining.abs() <= budget + area * 1e-12) {
        return Err(());
    }
    // A valid single region did not partition (e.g. one radial slit in a
    // donut). Check its rings first so invalid touching output isn't a miss.
    if pieces.len() == 1 {
        pieces.clear();
    }
    Ok(pieces)
}

/// Keep interior subspans bracketed by transverse crossings. A tangent
/// nodes the seam, and a coincident edge can connect two active spans without
/// itself being cut. An exterior gap ends the run; touches in an unanchored
/// run cannot create a split on their own.
fn polygon_cuts(rings: &[Path], cutter: &Path, mut hits: Vec<Contact>, mut overlaps: Vec<(f64, f64)>) -> Vec<Vec<[f64; 2]>> {
    hits.sort_unstable_by(|a, b| a.cutter.total_cmp(&b.cutter));
    let mut unique: Vec<Contact> = Vec::new();
    for hit in hits {
        if let Some(last) = unique.last_mut().filter(|last| same_pos(last.cutter, hit.cutter)) {
            last.crosses &= hit.crosses;
        } else {
            unique.push(hit);
        }
    }
    let Some(first) = unique.iter().position(|h| h.crosses) else { return Vec::new() };
    let last = unique.iter().rposition(|h| h.crosses).unwrap();
    let inside = |p| geom::point_in_ring(p, &rings[0].pts) && !rings[1..].iter().any(|r| geom::point_in_ring(p, &r.pts));
    overlaps.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut overlaps = overlaps.into_iter().peekable();
    let mut overlap_end = f64::NEG_INFINITY;
    let mut cuts = Vec::new();
    let mut run = Vec::new();
    let mut anchored = false;
    for pair in unique[first..=last].windows(2) {
        let (a, b) = (pair[0], pair[1]);
        // Both ends of every overlap are already contacts, so membership is
        // constant between consecutive contacts. Sweep in cutter order.
        let middle = (a.cutter + b.cutter) * 0.5;
        while overlaps.peek().is_some_and(|&(lo, _)| lo < middle) {
            overlap_end = overlap_end.max(overlaps.next().unwrap().1);
        }
        if middle < overlap_end {
            continue;
        }
        let span = cutter.span(a.cutter, a.point, b.cutter, b.point);
        if inside(span[0].midpoint(span[1])) {
            anchored |= a.crosses || b.crosses;
            run.push(coords(span));
        } else {
            if anchored {
                cuts.append(&mut run);
            }
            run.clear();
            anchored = false;
        }
    }
    if anchored {
        cuts.append(&mut run);
    }
    cuts
}

fn coords(pts: Vec<Pt>) -> Vec<[f64; 2]> {
    pts.into_iter().map(|p| [p.x, p.y]).collect()
}

/// Test an oval in unit-circle coordinates so a shallow secant isn't mistaken
/// for a tangent (or vice versa) by a tessellated display outline.
fn crosses_oval(corners: &[Pt], cutter: &Path) -> bool {
    let [a, b, c, d] = *corners else { return false };
    let center = a.midpoint(c);
    let (u, v) = ((b - a) * 0.5, (d - a) * 0.5);
    let det = u.cross(v);
    if !det.is_finite() || det == 0.0 {
        return false;
    }
    let map = |p| {
        let w: Pt = p - center;
        Pt::new(w.cross(v) / det, u.cross(w) / det)
    };
    let pts: Vec<_> = cutter.pts.iter().copied().map(map).collect();
    if pts.windows(2).any(|pair| {
        let (a, d) = (pair[0], pair[1] - pair[0]);
        let len = d.len();
        if !(len.is_finite() && len > 0.0) {
            return false;
        }
        let unit = d * (1.0 / len);
        let distance = a.cross(unit);
        let half_chord2 = 1.0 - distance * distance;
        if half_chord2 <= PARAM_EPS {
            return false;
        }
        let (nearest, half_chord) = (-a.dot(unit), half_chord2.sqrt());
        [nearest - half_chord, nearest + half_chord].iter().any(|s| {
            let t = s / len;
            t > PARAM_EPS && t < 1.0 - PARAM_EPS
        })
    }) {
        return true;
    }
    pts.windows(3).any(|w| {
        let p = w[1];
        let inward = |q: Pt| p.dot(q - p) < -PARAM_EPS * (q - p).len();
        (p.len() - 1.0).abs() <= PARAM_EPS && inward(w[0]) != inward(w[2])
    })
}

fn crosses_unhandled(markup: &Markup, cutter: &Path) -> bool {
    let crosses = |pts: &[Pt], closed| contacts(&Path::new(pts, closed), cutter, None).iter().any(|h| h.crosses);
    match &markup.geometry {
        Geometry::Line { a, b } => {
            if crosses(&[*a, *b], false) {
                return true;
            }
            let (center, radius) = match markup.kind {
                MarkupKind::Radius => (*a, a.dist(*b)),
                MarkupKind::Diameter => (a.midpoint(*b), a.dist(*b) * 0.5),
                _ => return false,
            };
            let r = Pt::new(radius, radius);
            crosses_oval(&Rect::from_corners(center - r, center + r).corners(), cutter)
        }
        Geometry::Polyline { pts } => crosses(pts, false),
        Geometry::CurvedPath { .. } => crosses(&markup.geometry.flattened_path(), false),
        Geometry::Polygon { pts, .. } if markup.kind == MarkupKind::Ellipse && pts.len() == 4 => crosses_oval(pts, cutter),
        Geometry::Polygon { .. } | Geometry::CurvedPolygon { .. } => {
            let (pts, holes) = markup.geometry.flattened_polygon().unwrap();
            if crosses(&pts, true) || holes.iter().any(|h| crosses(h, true)) {
                return true;
            }
            // A text callout's leader can extend well beyond the text frame.
            if markup.kind == MarkupKind::Text {
                if let (Some(frame), Some(text)) = (crate::Frame::of(&pts), &markup.extras.text) {
                    if let Some(tip) = text.callout.filter(|p| p.is_finite()) {
                        let start = crate::callout_start(frame.width, frame.height, frame.to_box(tip));
                        let start = frame.to_user(start.0, start.1);
                        let mut leader = vec![start];
                        if let Some(c) = text.callout_control.filter(|p| p.is_finite()) {
                            geom::flatten_quadratic(start, c, tip, geom::PATH_FLATNESS, &mut leader);
                        } else {
                            leader.push(tip);
                        }
                        return crosses(&leader, false);
                    }
                }
            }
            false
        }
        Geometry::Ellipse { rect } => crosses_oval(&rect.corners(), cutter),
        Geometry::Ink { strokes } => strokes.iter().any(|s| crosses(s, false)),
        Geometry::Points { pts } => pts.iter().any(|&p| {
            // A point mark can be passed through but cannot be partitioned.
            (0..cutter.edge_count()).any(|i| {
                let (a, b) = cutter.edge(i);
                let (near, t) = geom::nearest_on_segment(p, a, b);
                near.dist(p) <= PARAM_EPS && cutter.rays(cutter.pos(i, t)).is_some()
            })
        }),
    }
}

#[cfg(test)]
mod tests;
