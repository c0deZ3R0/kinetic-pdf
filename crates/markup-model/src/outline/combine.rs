//! Combining outlines - the union of a drawing's filled shapes, less the shapes
//! painted over them.
//!
//! A later fill covers an earlier one where they overlap (a driveway over a
//! footpath), and touching fills of one material are one area. Such shapes
//! share edges exactly, which defeats simple clipping, so this uses a robust
//! overlay engine (`i_overlay`) on a fixed grid of 1/1024 pt. Each shape is
//! first resolved by its own fill rule; then the cutters of each part are
//! taken from it and the parts unioned. What comes out passes the same checks
//! as `clean`: simple outer rings, holes inside them, no slivers, and valid as
//! an area markup. Source indices per output polygon track the parts still visible there.
//!
//! `i_overlay` is named only here.
//!
//! PATH: crates/markup-model/src/outline/combine.rs
//! CONSUMED BY: `outline` (re-exported); kinetic-pdf `src/vectors.rs`

use i_overlay::core::fill_rule::FillRule as OverlayFill;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;

use super::{assemble, is_valid_area, returns_to_start, split_at_repeats, CleanError, CleanOptions, Cleaned, FillRule, Polygon, Repairs, Subpath};
use crate::geom::{self, Pt};

/// Grid steps per point that shapes are snapped to while combined: a
/// thousandth of a point, far finer than anything is drawn to.
const GRID: f64 = 1024.0;

/// Points one `combine` takes at most, shapes and cutters together.
pub const MOST_COMBINED_POINTS: usize = 200_000;

/// A filled shape as painted: its subpaths and the rule that fills them.
#[derive(Clone, Copy, Debug)]
pub struct Region<'a> {
    pub subpaths: &'a [Subpath],
    pub rule: FillRule,
    /// Refuse a subpath that isn't closed, rather than close it as a fill
    /// would: for a shape that is only stroked.
    pub must_close: bool,
}

impl Region<'_> {
    fn points(&self) -> usize {
        self.subpaths.iter().map(|s| s.points.len()).sum()
    }
}

/// A shape and the shapes to take from it.
#[derive(Clone, Debug)]
pub struct Part<'a> {
    pub shape: Region<'a>,
    pub cutters: Vec<Region<'a>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Combined {
    /// What shows: the parts, less their cutters, unioned.
    pub cleaned: Cleaned,
    /// Part indices contributing positive visible area to each resulting polygon.
    pub sources: Vec<Vec<usize>>,
    /// The area of the parts unioned, before anything was taken away.
    pub before: f64,
    /// The area the cutters took away.
    pub subtracted: f64,
}

type Contours = Vec<Vec<[f64; 2]>>;
type Shapes = Vec<Contours>;

/// The union of every part's shape less that part's cutters, as simple
/// polygons. Each shape and cutter is resolved by its own fill rule first.
pub fn combine(parts: &[Part], options: CleanOptions) -> Result<Combined, CleanError> {
    let regions = parts.iter().flat_map(|part| std::iter::once(&part.shape).chain(&part.cutters));
    if regions.map(Region::points).sum::<usize>() > MOST_COMBINED_POINTS {
        return Err(CleanError::TooManyPoints);
    }
    let mut whole: Contours = Vec::new();
    let mut showing: Contours = Vec::new();
    let mut visible_parts = Vec::with_capacity(parts.len());
    for part in parts {
        let shape = resolved(&part.shape, options)?;
        let mut cutters: Contours = Vec::new();
        for cutter in &part.cutters {
            cutters.extend(resolved(cutter, options)?);
        }
        let left = overlay(&shape, &cutters, OverlayRule::Difference, OverlayFill::NonZero)?;
        whole.extend(shape);
        let contours: Contours = left.into_iter().flatten().collect();
        showing.extend(contours.iter().cloned());
        visible_parts.push(contours);
    }
    let before = area_of(&overlay(&whole, &Vec::new(), OverlayRule::Subject, OverlayFill::NonZero)?);
    let result = overlay(&showing, &Vec::new(), OverlayRule::Subject, OverlayFill::NonZero)?;
    let mut repairs = Repairs::default();
    let polygons = polygons_of(result, options, &mut repairs)?;
    if polygons.is_empty() {
        return Err(if before > options.min_area { CleanError::Covered } else { CleanError::Empty });
    }
    let area: f64 = polygons.iter().map(Polygon::area).sum();
    let sources = contributors(&polygons, &visible_parts)?;
    let cleaned = Cleaned { polygons, area, repairs };
    Ok(Combined { cleaned, sources, before, subtracted: (before - area).max(0.0) })
}

/// Intersect the finished polygons (holes included) with the visible remainder of
/// each source. A shared edge, or a part wholly removed by cutters, is not a source.
fn contributors(polygons: &[Polygon], parts: &[Contours]) -> Result<Vec<Vec<usize>>, CleanError> {
    if parts.len() == 1 {
        return Ok(vec![vec![0]; polygons.len()]);
    }
    let mut budget = MOST_COMBINED_POINTS * 32;
    polygons.iter().map(|polygon| {
        let contours: Contours = std::iter::once(&polygon.outer).chain(&polygon.holes).map(|ring| ring.iter().map(|p| [p.x,p.y]).collect()).collect();
        let mut sources = Vec::new();
        for (i, part) in parts.iter().enumerate().filter(|(_, part)| !part.is_empty()) {
            let points = polygon.points() + part.iter().map(Vec::len).sum::<usize>();
            budget = budget.checked_sub(points).ok_or(CleanError::TooManyPoints)?;
            if area_of(&overlay(part, &contours, OverlayRule::Intersect, OverlayFill::NonZero)?) > 0.0 {
                sources.push(i);
            }
        }
        Ok(sources)
    }).collect()
}

/// `region` resolved by its fill rule into outer rings, anticlockwise, and
/// holes, clockwise: what the nonzero rule then fills the same way.
fn resolved(region: &Region, options: CleanOptions) -> Result<Contours, CleanError> {
    let mut contours: Contours = Vec::with_capacity(region.subpaths.len());
    for subpath in region.subpaths {
        if region.must_close && !subpath.closed && !returns_to_start(&subpath.points, options.tolerance) {
            return Err(CleanError::Open);
        }
        if subpath.points.iter().any(|p| !p.is_finite()) {
            return Err(CleanError::OutOfRange);
        }
        if subpath.points.len() >= 3 {
            contours.push(subpath.points.iter().map(|p| [p.x, p.y]).collect());
        }
    }
    let rule = match region.rule {
        FillRule::NonZero => OverlayFill::NonZero,
        FillRule::EvenOdd => OverlayFill::EvenOdd,
    };
    Ok(overlay(&contours, &Vec::new(), OverlayRule::Subject, rule)?.into_iter().flatten().collect())
}

fn overlay(subject: &Contours, clip: &Contours, rule: OverlayRule, fill: OverlayFill) -> Result<Shapes, CleanError> {
    if subject.is_empty() {
        return Ok(Vec::new());
    }
    let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip_fixed_scale(subject, clip, GRID).map_err(|_| CleanError::OutOfRange)?;
    Ok(overlay.overlay(rule, fill))
}

/// Each shape's outer ring less its holes, in square points.
fn area_of(shapes: &Shapes) -> f64 {
    shapes.iter().flatten().map(|contour| ring_area(contour)).sum()
}

/// Signed: positive for an outer ring, negative for a hole.
fn ring_area(contour: &[[f64; 2]]) -> f64 {
    geom::signed_area(&points(contour))
}

fn points(contour: &[[f64; 2]]) -> Vec<Pt> {
    contour.iter().map(|&[x, y]| Pt::new(x, y)).collect()
}

/// The overlay's shapes as polygons, slivers dropped, each checked as an
/// area markup's outline and cutouts are.
///
/// The overlay's rings may meet at single points: an outer ring pinched
/// where two lobes touch, or two holes sharing a corner. Such a region is
/// sound, but an area markup's rings mustn't touch. Rings are split where
/// they meet themselves, so pinched lobes become polygons of their own, and
/// a hole corner on another ring is moved `PART` into its hole: an area
/// change of about a thousandth of a square point at a sharp corner.
fn polygons_of(shapes: Shapes, options: CleanOptions, repairs: &mut Repairs) -> Result<Vec<Polygon>, CleanError> {
    let mut outers = Vec::new();
    let mut holes = Vec::new();
    for contour in shapes.iter().flatten() {
        for ring in split_at_repeats(&points(contour), SAME_POINT) {
            let area = geom::signed_area(&ring);
            if ring.len() < 3 || area == 0.0 {
                continue;
            }
            if area > 0.0 {
                outers.push(ring);
            } else {
                holes.push(ring);
            }
        }
    }
    repairs.points_parted += part_holes(&outers, &mut holes);
    let polygons = assemble(outers, holes, options, repairs)?;
    debug_assert!(polygons.iter().all(is_valid_area), "assemble checks every polygon");
    Ok(polygons)
}

/// Points closer than this are one point where the overlay's rings meet:
/// far under its grid, which every point it gives lies on.
const SAME_POINT: f64 = 1e-6;

/// How far a hole's corner is moved into the hole to part it from another
/// ring it touches: one grid step.
const PART: f64 = 1.0 / GRID;

/// Moves each hole corner that lies on a corner of another ring a hair into
/// its own hole, and says how many moved.
fn part_holes(outers: &[Vec<Pt>], holes: &mut [Vec<Pt>]) -> usize {
    let mut parted = 0;
    for at in 0..holes.len() {
        let others: Vec<Pt> = outers.iter().chain(holes.iter().enumerate().filter(|(other, _)| *other != at).map(|(_, h)| h)).flatten().copied().collect();
        let hole = &mut holes[at];
        for corner in 0..hole.len() {
            if others.iter().any(|p| p.dist(hole[corner]) <= SAME_POINT) {
                hole[corner] = into_hole(hole, corner);
                parted += 1;
            }
        }
    }
    parted
}

/// Corner `at` of `hole` moved `PART` into the hole, along the line halving
/// the corner's angle.
fn into_hole(hole: &[Pt], at: usize) -> Pt {
    let n = hole.len();
    let (before, corner, after) = (hole[(at + n - 1) % n], hole[at], hole[(at + 1) % n]);
    let unit = |v: Pt| v * (1.0 / v.len().max(f64::MIN_POSITIVE));
    let mut halving = unit(before - corner) + unit(after - corner);
    if halving.len() < 1e-9 {
        // A straight corner: across the edge instead.
        let along = after - before;
        halving = Pt::new(-along.y, along.x);
    }
    let step = unit(halving) * PART;
    let ahead = corner + step;
    if geom::point_in_ring(ahead, hole) { ahead } else { corner + step * -1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f64, bottom: f64, right: f64, top: f64) -> Subpath {
        let points = vec![Pt::new(left, bottom), Pt::new(right, bottom), Pt::new(right, top), Pt::new(left, top)];
        Subpath { points, closed: true }
    }

    fn fill(subpaths: &[Subpath]) -> Region<'_> {
        Region { subpaths, rule: FillRule::NonZero, must_close: false }
    }

    fn run(parts: &[Part]) -> Result<Combined, CleanError> {
        combine(parts, CleanOptions::default())
    }

    #[test]
    fn a_shape_painted_on_top_sharing_edges_is_taken_away() {
        // A footpath with a driveway over its right half, sharing three edges.
        let footpath = [rect(0.0, 0.0, 100.0, 20.0)];
        let driveway = [rect(50.0, 0.0, 100.0, 20.0)];
        let result = run(&[Part { shape: fill(&footpath), cutters: vec![fill(&driveway)] }]).unwrap();
        assert_eq!((result.before, result.subtracted, result.cleaned.area), (2000.0, 1000.0, 1000.0));
        let [polygon] = &result.cleaned.polygons[..] else { panic!("{:?}", result.cleaned) };
        assert_eq!(polygon.outer.len(), 4, "no slivers or stray points along the shared edges");
        assert!(geom::is_simple(&polygon.outer));
    }

    #[test]
    fn a_shape_inside_becomes_a_hole_and_one_over_everything_covers_it() {
        let slab = [rect(0.0, 0.0, 100.0, 100.0)];
        let pit = [rect(40.0, 40.0, 60.0, 60.0)];
        let result = run(&[Part { shape: fill(&slab), cutters: vec![fill(&pit)] }]).unwrap();
        assert_eq!(result.cleaned.polygons[0].holes.len(), 1);
        assert_eq!(result.cleaned.area, 9600.0);
        let roof = [rect(-1.0, -1.0, 101.0, 101.0)];
        assert_eq!(run(&[Part { shape: fill(&slab), cutters: vec![fill(&roof)] }]), Err(CleanError::Covered));
    }

    #[test]
    fn touching_shapes_union_into_one() {
        let left = [rect(0.0, 0.0, 10.0, 10.0)];
        let right = [rect(10.0, 0.0, 20.0, 10.0)];
        let parts = [Part { shape: fill(&left), cutters: Vec::new() }, Part { shape: fill(&right), cutters: Vec::new() }];
        let result = run(&parts).unwrap();
        let [polygon] = &result.cleaned.polygons[..] else { panic!("{:?}", result.cleaned) };
        assert_eq!((polygon.outer.len(), result.cleaned.area, result.subtracted), (4, 200.0, 0.0));
        assert_eq!(result.sources, [vec![0, 1]]);
    }

    #[test]
    fn an_island_in_a_cutout_has_only_the_island_as_its_source() {
        let outer = [rect(0.0, 0.0, 30.0, 30.0)];
        let hole = [rect(5.0, 5.0, 25.0, 25.0)];
        let island = [rect(10.0, 10.0, 15.0, 15.0)];
        let parts = [Part { shape: fill(&outer), cutters: vec![fill(&hole)] }, Part { shape: fill(&island), cutters: vec![] },
            Part { shape: fill(&hole), cutters: vec![fill(&outer)] }];
        let result = run(&parts).unwrap();
        assert_eq!(result.sources.len(), 2);
        for (poly, sources) in result.cleaned.polygons.iter().zip(result.sources) {
            assert_eq!(sources, if poly.holes.is_empty() { vec![1] } else { vec![0] });
        }
    }

    #[test]
    fn each_part_loses_only_its_own_cutters() {
        // The left square has something painted over its left half; the right one doesn't.
        let left = [rect(0.0, 0.0, 10.0, 10.0)];
        let right = [rect(10.0, 0.0, 20.0, 10.0)];
        let over_left = [rect(0.0, 0.0, 5.0, 10.0)];
        let parts = [Part { shape: fill(&left), cutters: vec![fill(&over_left)] }, Part { shape: fill(&right), cutters: Vec::new() }];
        let result = run(&parts).unwrap();
        assert_eq!((result.before, result.cleaned.area, result.subtracted), (200.0, 150.0, 50.0));
    }

    #[test]
    fn overlapping_rings_and_fill_rules_resolve_before_combining() {
        // Two overlapping squares in one nonzero path: refused by `clean`, one region here.
        let both = [rect(0.0, 0.0, 10.0, 10.0), rect(5.0, 5.0, 15.0, 15.0)];
        let result = run(&[Part { shape: fill(&both), cutters: Vec::new() }]).unwrap();
        assert_eq!(result.cleaned.area, 175.0);
        let even_odd = Region { rule: FillRule::EvenOdd, ..fill(&both) };
        assert_eq!(run(&[Part { shape: even_odd, cutters: Vec::new() }]).unwrap().cleaned.area, 150.0);
    }

    fn triangle(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> Subpath {
        Subpath { points: [a, b, c].iter().map(|&(x, y)| Pt::new(x, y)).collect(), closed: true }
    }

    #[test]
    fn holes_meeting_at_a_corner_are_parted_by_a_hair() {
        // Overlays give this: two notches cut from one slab, their points
        // meeting.
        let slab = [rect(0.0, 0.0, 20.0, 20.0)];
        let left = [triangle((5.0, 5.0), (5.0, 7.0), (10.0, 6.0))];
        let right = [triangle((10.0, 6.0), (15.0, 7.0), (15.0, 5.0))];
        let part = Part { shape: fill(&slab), cutters: vec![fill(&left), fill(&right)] };
        let result = run(&[part]).unwrap();
        let [polygon] = &result.cleaned.polygons[..] else { panic!("{:?}", result.cleaned) };
        assert_eq!(polygon.holes.len(), 2);
        assert!(is_valid_area(polygon), "the holes no longer touch");
        assert!(result.cleaned.repairs.points_parted >= 1);
        assert!((result.cleaned.area - 390.0).abs() < 0.01, "{}", result.cleaned.area);
    }

    #[test]
    fn lobes_pinched_at_a_point_become_polygons_of_their_own() {
        // Overlays give this too: a fill whose two parts touch at one corner.
        let pinched = [rect(0.0, 0.0, 10.0, 10.0), rect(10.0, 10.0, 20.0, 20.0)];
        let result = run(&[Part { shape: fill(&pinched), cutters: Vec::new() }]).unwrap();
        assert_eq!((result.cleaned.polygons.len(), result.cleaned.area), (2, 200.0));
        assert!(result.cleaned.polygons.iter().all(is_valid_area));
        // A hole pinched against its own outline at a point.
        let slab = [rect(0.0, 0.0, 20.0, 20.0)];
        let notch = [triangle((0.0, 10.0), (5.0, 8.0), (5.0, 12.0))];
        let touching = run(&[Part { shape: fill(&slab), cutters: vec![fill(&notch)] }]).unwrap();
        assert!(touching.cleaned.polygons.iter().all(is_valid_area));
        assert!((touching.cleaned.area - 390.0).abs() < 0.01, "{}", touching.cleaned.area);
    }

    #[test]
    fn open_strokes_huge_inputs_and_bad_numbers_are_refused() {
        let open = [Subpath { points: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)], closed: false }];
        let stroke = Region { must_close: true, ..fill(&open) };
        assert_eq!(run(&[Part { shape: stroke, cutters: Vec::new() }]), Err(CleanError::Open));
        let nan = [Subpath { points: vec![Pt::new(f64::NAN, 0.0), Pt::new(1.0, 0.0), Pt::new(1.0, 1.0)], closed: true }];
        assert_eq!(run(&[Part { shape: fill(&nan), cutters: Vec::new() }]), Err(CleanError::OutOfRange));
        let many = [Subpath { points: vec![Pt::new(0.0, 0.0); MOST_COMBINED_POINTS + 1], closed: true }];
        assert_eq!(run(&[Part { shape: fill(&many), cutters: Vec::new() }]), Err(CleanError::TooManyPoints));
    }
}
