//! Outline cleaning - turns the subpaths a PDF fills into simple polygons an
//! area markup can hold.
//!
//! A drawing's fill is one path of several subpaths, painted by a fill rule.
//! As drawn they're rarely clean: closed by returning to the start rather than
//! with a close operator, carrying repeated points and moves that go nowhere,
//! and touching or crossing themselves by a hair where a stray vertex doubles
//! back. `clean` repairs those, splits a ring that crosses itself into simple
//! loops, keeps only the loops the fill rule makes an edge of what's painted,
//! and assembles each outer ring with its holes. Every polygon returned passes
//! the same checks an area markup's outline and cutouts do (`quantity`).
//!
//! `clean` doesn't combine rings that overlap one another; it reports them.
//! `combine` (in `combine.rs`, the only user of the overlay engine) unions
//! shapes and takes away those painted over them, with the same guarantees.
//! Everything is in PDF points, whatever space the caller's points are in.
//!
//! PATH: crates/markup-model/src/outline.rs
//! CONSUMED BY: kinetic-pdf `src/vectors.rs` (vector outlines for assistants)

use crate::geom::{self, Pt, Rect};
use crate::markup::{Geometry, Markup, MarkupKind};
use crate::quantity;

mod combine;
pub use combine::{combine, Combined, Part, Region, MOST_COMBINED_POINTS};

/// Points a ring may hold before cleaning it is refused: crossings are found
/// by comparing edges in pairs.
pub const MOST_RING_POINTS: usize = 20_000;

/// How a fill decides what's inside where subpaths overlap or cross.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug)]
pub struct CleanOptions {
    /// Points closer than this are one point, in points.
    pub tolerance: f64,
    /// Polygons smaller than this are slivers and dropped, in square points.
    pub min_area: f64,
}

impl Default for CleanOptions {
    fn default() -> Self {
        CleanOptions { tolerance: 0.01, min_area: 0.1 }
    }
}

/// One subpath as drawn: its points, and whether it was closed explicitly.
#[derive(Clone, Debug, PartialEq)]
pub struct Subpath {
    pub points: Vec<Pt>,
    pub closed: bool,
}

/// An outer ring, anticlockwise, and the holes in it, clockwise. Neither
/// repeats its first point.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    pub outer: Vec<Pt>,
    pub holes: Vec<Vec<Pt>>,
}

impl Polygon {
    /// The outer ring's area less its holes', in square points.
    pub fn area(&self) -> f64 {
        let holes: f64 = self.holes.iter().map(|h| geom::signed_area(h).abs()).sum();
        geom::signed_area(&self.outer).abs() - holes
    }

    pub fn points(&self) -> usize {
        self.outer.len() + self.holes.iter().map(Vec::len).sum::<usize>()
    }
}

/// What cleaning changed, so a caller can see what it removed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Repairs {
    /// Repeated points, a closing point repeating the first included.
    pub duplicate_points: usize,
    /// Vertices where the outline doubled straight back on itself.
    pub spikes: usize,
    /// Subpaths with no area: moves, lines, points.
    pub degenerate_rings: usize,
    /// Places a ring crossed or touched itself and was split.
    pub crossings_split: usize,
    /// Loops the fill rule doesn't make an edge of what's painted.
    pub redundant_rings: usize,
    /// Polygons under `CleanOptions::min_area`, and their area in all.
    pub slivers: usize,
    pub sliver_area: f64,
    /// Hole corners moved a hair into their hole, where two rings met at
    /// a single point (`combine`).
    pub points_parted: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cleaned {
    pub polygons: Vec<Polygon>,
    /// Every polygon's area, in square points.
    pub area: f64,
    pub repairs: Repairs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanError {
    /// A subpath isn't closed, so it bounds no area (strokes only; fills
    /// close every subpath).
    Open,
    /// Nothing is left with any area.
    Empty,
    /// A ring has more than `MOST_RING_POINTS` points.
    TooManyPoints,
    /// Separate rings overlap: they need a union, which isn't done here.
    OverlappingRings,
    /// A ring runs back along itself, or a hole touches its outline, so no
    /// simple polygon could be made.
    Unresolved,
    /// Shapes subtracted cover all of it.
    Covered,
    /// Coordinates too large or not finite to combine.
    OutOfRange,
}

impl CleanError {
    pub fn message(self) -> &'static str {
        match self {
            CleanError::Open => "The path isn't closed, so it bounds no area",
            CleanError::Empty => "Nothing with any area is left once cleaned",
            CleanError::TooManyPoints => "Too many points to clean or combine",
            CleanError::OverlappingRings => "Separate rings of this shape overlap; they would need a union",
            CleanError::Unresolved => "The outline runs back along itself or a hole touches its edge; no simple polygon could be made",
            CleanError::Covered => "Shapes painted on top cover all of it; nothing shows",
            CleanError::OutOfRange => "Coordinates are too large or not finite to combine",
        }
    }
}

/// Cleans the subpaths of one painted path into simple polygons, by `rule`.
/// With `must_close`, an open subpath -- one not closed and not returning to
/// its start -- is an error rather than closed as a fill would.
pub fn clean(subpaths: &[Subpath], rule: FillRule, must_close: bool, options: CleanOptions) -> Result<Cleaned, CleanError> {
    let mut repairs = Repairs::default();
    let mut loops: Vec<Vec<Pt>> = Vec::new();
    for subpath in subpaths {
        if subpath.points.len() > MOST_RING_POINTS {
            return Err(CleanError::TooManyPoints);
        }
        if must_close && !subpath.closed && !returns_to_start(&subpath.points, options.tolerance) {
            return Err(CleanError::Open);
        }
        let Some(ring) = repair_ring(&subpath.points, options.tolerance, &mut repairs) else {
            repairs.degenerate_rings += 1;
            continue;
        };
        loops.extend(split_crossings(ring, options.tolerance, &mut repairs)?);
    }
    let (outers, holes) = classify(&loops, rule, options.tolerance, &mut repairs);
    if overlapping(&outers, &holes) {
        return Err(CleanError::OverlappingRings);
    }
    let polygons = assemble(outers, holes, options, &mut repairs)?;
    if polygons.is_empty() {
        return Err(CleanError::Empty);
    }
    let area = polygons.iter().map(Polygon::area).sum();
    Ok(Cleaned { polygons, area, repairs })
}

fn returns_to_start(points: &[Pt], tolerance: f64) -> bool {
    match (points.first(), points.last()) {
        (Some(first), Some(last)) => points.len() > 2 && first.dist(*last) <= tolerance,
        _ => false,
    }
}

/// `points` as a ring without repeated points or spikes; `None` if nothing
/// with any area is left.
fn repair_ring(points: &[Pt], tolerance: f64, repairs: &mut Repairs) -> Option<Vec<Pt>> {
    let mut ring: Vec<Pt> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.is_finite() {
            return None;
        }
        if ring.last().is_some_and(|last| last.dist(p) <= tolerance) {
            repairs.duplicate_points += 1;
        } else {
            ring.push(p);
        }
    }
    while ring.len() > 1 && ring[0].dist(ring[ring.len() - 1]) <= tolerance {
        ring.pop();
        repairs.duplicate_points += 1;
    }
    remove_spikes(&mut ring, tolerance, repairs);
    let has_area = ring.len() >= 3 && spread(&ring) > tolerance * tolerance;
    has_area.then_some(ring)
}

/// The area of the triangles fanning out from the first point, each counted
/// as positive: zero only when every point lies on one line. A ring crossing
/// itself can have a signed area of zero and still enclose plenty.
fn spread(ring: &[Pt]) -> f64 {
    let first = ring[0];
    let twice: f64 = ring.windows(2).skip(1).map(|pair| (pair[0] - first).cross(pair[1] - first).abs()).sum();
    twice / 2.0
}

/// Takes out every vertex where the ring turns straight back the way it came,
/// and any point that leaves next to its neighbour.
fn remove_spikes(ring: &mut Vec<Pt>, tolerance: f64, repairs: &mut Repairs) {
    let mut at = 0;
    let mut unchanged = 0;
    while ring.len() >= 3 && unchanged < ring.len() {
        let n = ring.len();
        let (before, here, after) = (ring[(at + n - 1) % n], ring[at], ring[(at + 1) % n]);
        if before.dist(after) <= tolerance && n > 3 {
            // A spike's tip removed already: its two sides meet.
            ring.remove(at);
            repairs.duplicate_points += 1;
            at = (at + n - 2) % (n - 1);
            unchanged = 0;
        } else if is_spike(before, here, after, tolerance) {
            ring.remove(at);
            repairs.spikes += 1;
            at = (at + n - 2) % (n - 1);
            unchanged = 0;
        } else {
            at = (at + 1) % n;
            unchanged += 1;
        }
    }
}

/// Whether the outline goes from `before` to `here` and back towards
/// `before` again, within `tolerance` of the line it came along.
fn is_spike(before: Pt, here: Pt, after: Pt, tolerance: f64) -> bool {
    let (back, on) = (before - here, after - here);
    let longer = back.len().max(on.len());
    longer > 0.0 && back.dot(on) > 0.0 && back.cross(on).abs() <= tolerance * longer
}

/// `ring` split where it crosses or touches itself into loops that don't.
fn split_crossings(ring: Vec<Pt>, tolerance: f64, repairs: &mut Repairs) -> Result<Vec<Vec<Pt>>, CleanError> {
    if geom::is_simple(&ring) {
        return Ok(vec![ring]);
    }
    let crossings = crossings(&ring)?;
    repairs.crossings_split += crossings.iter().map(Vec::len).sum::<usize>() / 2;
    let mut walked: Vec<Pt> = Vec::with_capacity(ring.len() * 2);
    for (i, &p) in ring.iter().enumerate() {
        walked.push(p);
        walked.extend(crossings[i].iter().map(|&(_, at)| at));
    }
    let mut loops = Vec::new();
    for piece in split_at_repeats(&walked, tolerance) {
        let Some(piece) = repair_ring(&piece, tolerance, repairs) else {
            repairs.degenerate_rings += 1;
            continue;
        };
        if !geom::is_simple(&piece) {
            return Err(CleanError::Unresolved);
        }
        loops.push(piece);
    }
    Ok(loops)
}

/// For each edge `i` of `ring` (from point `i` to the next), the points where
/// other edges meet it, in order along it. A point is shared by both edges,
/// so the walk meets the same value twice.
fn crossings(ring: &[Pt]) -> Result<Vec<Vec<(f64, Pt)>>, CleanError> {
    let n = ring.len();
    let edge = |i: usize| (ring[i], ring[(i + 1) % n]);
    let boxes: Vec<Rect> = (0..n).map(|i| Rect::from_corners(edge(i).0, edge(i).1)).collect();
    let mut found: Vec<Vec<(f64, Pt)>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in i + 2..n {
            if (i == 0 && j == n - 1) || !boxes[i].intersects(&boxes[j]) {
                continue;
            }
            let ((a, b), (c, d)) = (edge(i), edge(j));
            match meeting(a, b, c, d) {
                Meeting::Apart => {}
                Meeting::Along => return Err(CleanError::Unresolved),
                Meeting::At(t, u, at) => {
                    found[i].push((t, at));
                    found[j].push((u, at));
                }
            }
        }
    }
    for along in &mut found {
        along.sort_by(|x, y| x.0.total_cmp(&y.0));
    }
    Ok(found)
}

enum Meeting {
    Apart,
    /// The edges lie along each other.
    Along,
    /// They meet this far along each, at this point.
    At(f64, f64, Pt),
}

fn meeting(a: Pt, b: Pt, c: Pt, d: Pt) -> Meeting {
    let (r, s) = (b - a, d - c);
    let denominator = r.cross(s);
    let offset = c - a;
    if denominator == 0.0 {
        let in_line = offset.cross(r) == 0.0;
        return if in_line && geom::segments_intersect(a, b, c, d) { Meeting::Along } else { Meeting::Apart };
    }
    let t = offset.cross(s) / denominator;
    let u = offset.cross(r) / denominator;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        Meeting::At(t, u, a + r * t)
    } else {
        Meeting::Apart
    }
}

/// Splits a walk round a closed ring into loops wherever it comes back to a
/// point it has been to before (within `tolerance`).
fn split_at_repeats(walked: &[Pt], tolerance: f64) -> Vec<Vec<Pt>> {
    let mut loops = Vec::new();
    let mut stack: Vec<Pt> = Vec::with_capacity(walked.len());
    for &p in walked {
        if let Some(from) = stack.iter().rposition(|q| q.dist(p) <= tolerance) {
            let closed: Vec<Pt> = stack.drain(from..).collect();
            loops.push(closed);
        }
        stack.push(p);
    }
    loops.push(stack);
    loops
}

/// Sorts loops into outer rings and holes by whether what the fill rule
/// paints is inside or outside each; loops with the same either side aren't
/// edges at all and are dropped.
fn classify(loops: &[Vec<Pt>], rule: FillRule, tolerance: f64, repairs: &mut Repairs) -> (Vec<Vec<Pt>>, Vec<Vec<Pt>>) {
    let painted = |p: Pt| {
        let winding: i32 = loops.iter().map(|ring| winding_number(p, ring)).sum();
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding % 2 != 0,
        }
    };
    let (mut outers, mut holes) = (Vec::new(), Vec::new());
    for ring in loops {
        // An edge shared with another ring can be painted on both sides, so
        // the first edge of a few that tells the sides apart decides.
        let edges = longest_edges(ring, EDGES_TRIED);
        let sides = edges.into_iter().map(|edge| either_side(ring, edge, tolerance));
        let telling = sides.map(|(inside, outside)| (painted(inside), painted(outside))).find(|(inside, outside)| inside != outside);
        match telling {
            Some((true, false)) => outers.push(oriented(ring, true)),
            Some(_) => holes.push(oriented(ring, false)),
            None => repairs.redundant_rings += 1,
        }
    }
    (outers, holes)
}

/// Edges tried, longest first, to tell which side of a ring is painted.
const EDGES_TRIED: usize = 16;

/// The indices of `ring`'s `most` longest edges, longest first.
fn longest_edges(ring: &[Pt], most: usize) -> Vec<usize> {
    let n = ring.len();
    let length = |i: usize| ring[i].dist(ring[(i + 1) % n]);
    let mut edges: Vec<usize> = (0..n).collect();
    edges.sort_by(|&i, &j| length(j).total_cmp(&length(i)));
    edges.truncate(most);
    edges
}

/// How many times `ring`, as it runs, winds anticlockwise round `p`.
fn winding_number(p: Pt, ring: &[Pt]) -> i32 {
    let mut winding = 0;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        let left = (b - a).cross(p - a);
        if a.y <= p.y && b.y > p.y && left > 0.0 {
            winding += 1;
        } else if a.y > p.y && b.y <= p.y && left < 0.0 {
            winding -= 1;
        }
    }
    winding
}

/// A point just inside `ring` and one just outside it, either side of the
/// middle of edge `edge`.
fn either_side(ring: &[Pt], edge: usize, tolerance: f64) -> (Pt, Pt) {
    let n = ring.len();
    let (a, b) = (ring[edge], ring[(edge + 1) % n]);
    let along = b - a;
    let length = along.len();
    let left = Pt::new(-along.y / length, along.x / length);
    let step = (length * 1e-3).min(tolerance / 2.0).max(f64::EPSILON * length.max(1.0));
    let middle = a.midpoint(b);
    let (on_left, on_right) = (middle + left * step, middle + left * -step);
    // Anticlockwise rings have their inside on the left of every edge.
    if geom::signed_area(ring) > 0.0 {
        (on_left, on_right)
    } else {
        (on_right, on_left)
    }
}

/// `ring` running anticlockwise, or clockwise when not.
fn oriented(ring: &[Pt], anticlockwise: bool) -> Vec<Pt> {
    let mut ring = ring.to_vec();
    if (geom::signed_area(&ring) > 0.0) != anticlockwise {
        ring.reverse();
    }
    ring
}

/// Whether any two rings cross each other's edges, rather than at most
/// touching: then the regions they bound overlap.
fn overlapping(outers: &[Vec<Pt>], holes: &[Vec<Pt>]) -> bool {
    let rings: Vec<&Vec<Pt>> = outers.iter().chain(holes).collect();
    let boxes: Vec<Option<Rect>> = rings.iter().map(|r| Rect::around(r.iter())).collect();
    for i in 0..rings.len() {
        for j in i + 1..rings.len() {
            let near = matches!((boxes[i], boxes[j]), (Some(a), Some(b)) if a.intersects(&b));
            if near && rings_properly_cross(rings[i], rings[j]) {
                return true;
            }
        }
    }
    false
}

/// Whether an edge of `r` crosses an edge of `s` at a point inside both.
fn rings_properly_cross(r: &[Pt], s: &[Pt]) -> bool {
    let edges = |ring: &[Pt]| (0..ring.len()).map(|i| (ring[i], ring[(i + 1) % ring.len()])).collect::<Vec<_>>();
    let side = |a: Pt, b: Pt, p: Pt| {
        let turn = (b - a).cross(p - a);
        if turn > 0.0 {
            1
        } else if turn < 0.0 {
            -1
        } else {
            0
        }
    };
    let theirs = edges(s);
    edges(r).into_iter().any(|(a, b)| {
        theirs.iter().any(|&(c, d)| {
            let apart = side(a, b, c) * side(a, b, d) < 0 && side(c, d, a) * side(c, d, b) < 0;
            apart && Rect::from_corners(a, b).intersects(&Rect::from_corners(c, d))
        })
    })
}

/// Each outer ring with the holes inside it, checked as an area markup's
/// outline and cutouts are.
fn assemble(outers: Vec<Vec<Pt>>, holes: Vec<Vec<Pt>>, options: CleanOptions, repairs: &mut Repairs) -> Result<Vec<Polygon>, CleanError> {
    let mut polygons: Vec<Polygon> = outers.into_iter().map(|outer| Polygon { outer, holes: Vec::new() }).collect();
    for hole in holes {
        let (inside, _) = either_side(&hole, longest_edges(&hole, 1)[0], options.tolerance);
        let around = polygons
            .iter_mut()
            .filter(|polygon| geom::point_in_ring(inside, &polygon.outer))
            .min_by(|x, y| geom::signed_area(&x.outer).total_cmp(&geom::signed_area(&y.outer)));
        match around {
            Some(polygon) => polygon.holes.push(hole),
            None => return Err(CleanError::Unresolved),
        }
    }
    let mut kept = Vec::with_capacity(polygons.len());
    for polygon in polygons {
        let area = polygon.area();
        if area < options.min_area {
            repairs.slivers += 1;
            repairs.sliver_area += area.max(0.0);
            continue;
        }
        if !is_valid_area(&polygon) {
            return Err(CleanError::Unresolved);
        }
        kept.push(polygon);
    }
    Ok(kept)
}

/// The same check an area markup's outline and cutouts pass.
fn is_valid_area(polygon: &Polygon) -> bool {
    let geometry = Geometry::Polygon { pts: polygon.outer.clone(), holes: polygon.holes.clone() };
    quantity::quantities(&Markup::new(0, MarkupKind::Area, geometry), None).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pts(coords: &[(f64, f64)]) -> Vec<Pt> {
        coords.iter().map(|&(x, y)| Pt::new(x, y)).collect()
    }

    fn closed(coords: &[(f64, f64)]) -> Subpath {
        Subpath { points: pts(coords), closed: true }
    }

    fn open(coords: &[(f64, f64)]) -> Subpath {
        Subpath { points: pts(coords), closed: false }
    }

    const SQUARE: [(f64, f64); 4] = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];

    fn cleaned(subpaths: &[Subpath], rule: FillRule) -> Cleaned {
        clean(subpaths, rule, false, CleanOptions::default()).unwrap()
    }

    #[test]
    fn a_ring_closed_by_returning_to_its_start_is_closed() {
        let mut coords = SQUARE.to_vec();
        coords.push((0.0, 0.0));
        let result = cleaned(&[open(&coords)], FillRule::NonZero);
        assert_eq!(result.polygons.len(), 1);
        assert_eq!(result.polygons[0].outer.len(), 4);
        assert_eq!(result.area, 100.0);
        assert_eq!(result.repairs.duplicate_points, 1);
        assert!(clean(&[open(&coords)], FillRule::NonZero, true, CleanOptions::default()).is_ok(), "returning to the start closes a stroke");
        assert_eq!(clean(&[open(&SQUARE)], FillRule::NonZero, true, CleanOptions::default()), Err(CleanError::Open));
    }

    #[test]
    fn repeated_points_moves_and_lines_are_dropped() {
        let result = cleaned(&[open(&[(0.0, 0.0), (0.0, 0.0)]), open(&[(5.0, 5.0), (8.0, 8.0)]), closed(&[(0.0, 0.0), (10.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)])], FillRule::NonZero);
        assert_eq!(result.polygons.len(), 1);
        assert_eq!(result.repairs.degenerate_rings, 2);
        assert_eq!(result.repairs.duplicate_points, 2, "the repeat, and the moveto's second point");
    }

    #[test]
    fn a_stray_vertex_doubling_back_is_removed() {
        // Along the bottom, out to 12 and straight back to 10.
        let result = cleaned(&[closed(&[(0.0, 0.0), (12.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)])], FillRule::NonZero);
        assert_eq!(result.repairs.spikes, 1);
        assert_eq!(result.area, 100.0);
        assert!(geom::is_simple(&result.polygons[0].outer));
    }

    #[test]
    fn a_hair_crossing_is_split_and_its_sliver_dropped() {
        // A square whose last corner overshoots the first edge by a hair,
        // making a figure-eight with a minute second loop.
        let ring = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.001, -0.05), (-0.001, -0.05)];
        let options = CleanOptions { tolerance: 0.0001, min_area: 0.01 };
        let result = clean(&[closed(&ring)], FillRule::NonZero, false, options).unwrap();
        assert_eq!(result.polygons.len(), 1);
        assert!(result.repairs.crossings_split >= 1, "{:?}", result.repairs);
        assert!((result.area - 100.0).abs() < 0.01, "{}", result.area);
        assert!(geom::is_simple(&result.polygons[0].outer));
    }

    #[test]
    fn a_bow_tie_becomes_two_triangles() {
        let result = cleaned(&[closed(&[(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)])], FillRule::NonZero);
        assert_eq!(result.polygons.len(), 2);
        assert!((result.area - 50.0).abs() < 1e-9);
        assert_eq!(result.repairs.crossings_split, 1);
    }

    #[test]
    fn holes_follow_the_fill_rule() {
        let hole = [(2.0, 2.0), (4.0, 2.0), (4.0, 4.0), (2.0, 4.0)];
        let even_odd = cleaned(&[closed(&SQUARE), closed(&hole)], FillRule::EvenOdd);
        assert_eq!(even_odd.polygons[0].holes.len(), 1);
        assert_eq!(even_odd.area, 96.0);
        assert!(geom::signed_area(&even_odd.polygons[0].holes[0]) < 0.0, "holes run clockwise");
        // Both anticlockwise: by nonzero the inner square is painted twice,
        // so it's no edge at all.
        let same_way = cleaned(&[closed(&SQUARE), closed(&hole)], FillRule::NonZero);
        assert_eq!((same_way.area, same_way.repairs.redundant_rings), (100.0, 1));
        let mut reversed = hole;
        reversed.reverse();
        assert_eq!(cleaned(&[closed(&SQUARE), closed(&reversed)], FillRule::NonZero).area, 96.0);
    }

    #[test]
    fn an_island_in_a_hole_is_its_own_polygon() {
        let hole = [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)];
        let island = [(4.0, 4.0), (6.0, 4.0), (6.0, 6.0), (4.0, 6.0)];
        let result = cleaned(&[closed(&SQUARE), closed(&hole), closed(&island)], FillRule::EvenOdd);
        assert_eq!(result.polygons.len(), 2);
        assert_eq!(result.area, 100.0 - 36.0 + 4.0);
        assert!(result.polygons.iter().any(|p| p.holes.is_empty() && geom::signed_area(&p.outer) == 4.0));
    }

    #[test]
    fn overlapping_subpaths_are_reported_not_guessed() {
        let shifted = [(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)];
        assert_eq!(clean(&[closed(&SQUARE), closed(&shifted)], FillRule::NonZero, false, CleanOptions::default()), Err(CleanError::OverlappingRings));
        // Squares side by side only touch, so each is kept as it is.
        let beside = [(10.0, 0.0), (20.0, 0.0), (20.0, 10.0), (10.0, 10.0)];
        assert_eq!(cleaned(&[closed(&SQUARE), closed(&beside)], FillRule::NonZero).area, 200.0);
    }

    #[test]
    fn a_ring_back_along_itself_or_too_big_is_refused() {
        let along = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (5.0, 10.0), (5.0, 0.0), (3.0, 0.0), (3.0, 5.0), (0.0, 5.0)];
        assert_eq!(clean(&[closed(&along)], FillRule::NonZero, false, CleanOptions::default()), Err(CleanError::Unresolved));
        let huge: Vec<(f64, f64)> = (0..=MOST_RING_POINTS).map(|i| (i as f64, (i % 2) as f64)).collect();
        assert_eq!(clean(&[closed(&huge)], FillRule::NonZero, false, CleanOptions::default()), Err(CleanError::TooManyPoints));
        assert_eq!(clean(&[open(&[(0.0, 0.0), (1.0, 1.0)])], FillRule::NonZero, false, CleanOptions::default()), Err(CleanError::Empty));
    }

    #[test]
    fn every_polygon_is_a_valid_area_outline() {
        let result = cleaned(&[closed(&[(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)]), closed(&[(20.0, 0.0), (30.0, 0.0), (30.0, 10.0)])], FillRule::EvenOdd);
        assert!(result.polygons.iter().all(|p| geom::is_simple(&p.outer) && is_valid_area(p)));
    }
}
