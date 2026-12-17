//! Split regressions - finite cutter contacts, partitioning and preservation.
//!
//! PATH: crates/markup-model/src/split/tests.rs
//! CONSUMED BY: markup-model's unit test runner.

use super::*;
use crate::markup::RawValue;
use crate::{LayerId, ScaleId, ScaleRef, Slope};

mod curved;

fn points(coords: &[(f64, f64)]) -> Vec<Pt> {
    coords.iter().map(|&(x, y)| Pt::new(x, y)).collect()
}

fn line(kind: MarkupKind) -> Markup {
    Markup::new(3, kind, Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(12.0, 0.0) })
}

fn polygon(kind: MarkupKind, outer: &[(f64, f64)], holes: Vec<Vec<Pt>>) -> Markup {
    Markup::new(3, kind, Geometry::Polygon { pts: points(outer), holes })
}

const SQUARE: &[(f64, f64)] = &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];

fn pieces(m: &Markup, cutter: &[(f64, f64)]) -> Vec<Markup> {
    let result = split_markup(m, &points(cutter));
    let SplitResult::Pieces(pieces) = result else { panic!("expected pieces; got {result:?}") };
    for (i, p) in pieces.iter().enumerate() {
        assert_ne!(p.id, m.id);
        assert!(pieces[..i].iter().all(|other| p.id != other.id));
        let mut expected = m.clone();
        expected.id = p.id;
        expected.geometry = p.geometry.clone();
        expected.extras.foreign_nm = None;
        expected.extras.missing_pdf_name = false;
        expected.extras.changed_externally = false;
        assert_eq!(*p, expected);
    }
    pieces
}

fn areas(parts: &[Markup]) -> Vec<f64> {
    let mut areas: Vec<_> = parts.iter().map(|p| {
        let Geometry::Polygon { pts, holes } = &p.geometry else { panic!("expected a polygon") };
        geom::signed_area(pts).abs() - holes.iter().map(|h| geom::signed_area(h).abs()).sum::<f64>()
    }).collect();
    areas.sort_unstable_by(f64::total_cmp);
    areas
}

fn assert_areas(parts: &[Markup], expected: &[f64]) {
    let areas = areas(parts);
    assert_eq!(areas.len(), expected.len(), "{areas:?}");
    assert!(areas.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6), "{areas:?} != {expected:?}");
}

#[test]
fn line_cuts_are_ordered_and_repeat_visits_collapse() {
    for kind in [MarkupKind::Line, MarkupKind::Length] {
        let mut m = line(kind);
        m.style.width = 5.0;
        m.meta.label = "pipe".into();
        m.layer = LayerId::new();
        m.scale_ref = ScaleRef::Override(ScaleId::new());
        m.extras.group = Some("takeoff".into());
        m.extras.z = crate::ZOrder(2);
        m.extras.foreign_nm = Some("original".into());
        m.extras.missing_pdf_name = true;
        m.extras.changed_externally = true;
        let parts = pieces(&m, &[(9.0, -1.0), (9.0, 1.0), (3.0, 1.0), (3.0, -1.0), (9.0, -1.0), (9.0, 1.0)]);
        assert_eq!(parts.len(), 3);
        for (p, (x, y)) in parts.iter().zip([(0.0, 3.0), (3.0, 9.0), (9.0, 12.0)]) {
            assert_eq!(p.geometry, Geometry::Line { a: Pt::new(x, 0.0), b: Pt::new(y, 0.0) });
        }
    }
}

#[test]
fn coincident_vertices_cut_once_and_keep_unvisited_anchors() {
    let m = Markup::new(0, MarkupKind::Polylength, Geometry::Polyline {
        pts: points(&[(1.0, -2.0), (2.0, -1.0), (3.0, 0.0), (3.0, 0.0), (4.0, 2.0), (6.0, 2.0)]),
    });
    let parts = pieces(&m, &[(0.0, 0.0), (3.0, 0.0), (9.0, 0.0)]);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].geometry, Geometry::Polyline { pts: points(&[(1.0, -2.0), (2.0, -1.0), (3.0, 0.0)]) });
    assert_eq!(parts[1].geometry, Geometry::Polyline { pts: points(&[(3.0, 0.0), (4.0, 2.0), (6.0, 2.0)]) });
}

#[test]
fn distinct_visits_by_target_to_same_point_cut_separately() {
    let m = Markup::new(0, MarkupKind::Polylength, Geometry::Polyline {
        pts: points(&[(0.0, 0.0), (8.0, 0.0), (0.0, 0.0)]),
    });
    let parts = pieces(&m, &[(4.0, -1.0), (4.0, 1.0)]);
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[1].geometry, Geometry::Polyline { pts: points(&[(4.0, 0.0), (8.0, 0.0), (4.0, 0.0)]) });
}

#[test]
fn finite_open_line_cutter_ignores_touches_and_overlap() {
    let m = line(MarkupKind::Line);
    for cutter in [
        &[(3.0, 1.0), (3.0, 2.0)][..], // would cross if extended
        &[(3.0, -1.0), (3.0, 0.0)],   // cutter endpoint
        &[(0.0, -1.0), (0.0, 1.0)],   // markup endpoint
        &[(3.0, 1.0), (4.0, 0.0), (5.0, 1.0)], // V tangent
        &[(-1.0, -1.0), (-1.0, 0.0), (6.0, 0.0), (6.0, 1.0)], // overlap
        &[(3.0, -1.0), (13.0, -1.0), (13.0, 1.0), (3.0, 1.0)], // would cross if closed
        &[(3.0, -1.0), (f64::NAN, 0.0), (3.0, 1.0)],
        &[(3.0, 0.0), (3.0, 0.0)],
    ] {
        assert_eq!(split_markup(&m, &points(cutter)), SplitResult::Miss, "{cutter:?}");
    }
}

#[test]
fn ink_keeps_all_fragments_uncut_strokes_and_dots_in_order() {
    let above = points(&[(1.0, 4.0), (5.0, 4.0)]);
    let dot = points(&[(21.0, 0.0)]);
    let m = Markup::new(0, MarkupKind::Pen, Geometry::Ink { strokes: vec![
        above.clone(), points(&[(0.0, 0.0), (8.0, 0.0)]), dot.clone(), points(&[(8.0, 1.0), (0.0, 1.0)]),
    ] });
    let parts = pieces(&m, &[(4.0, -2.0), (4.0, 2.0)]);
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].geometry, Geometry::Ink { strokes: vec![above, points(&[(0.0, 0.0), (4.0, 0.0)])] });
    assert_eq!(parts[1].geometry, Geometry::Ink { strokes: vec![points(&[(4.0, 0.0), (8.0, 0.0)]), dot, points(&[(8.0, 1.0), (4.0, 1.0)])] });
    assert_eq!(parts[2].geometry, Geometry::Ink { strokes: vec![points(&[(4.0, 1.0), (0.0, 1.0)])] });
}

#[test]
fn bent_slice_preserves_polygon_kinds_and_volume_properties() {
    for kind in [MarkupKind::Area, MarkupKind::Perimeter, MarkupKind::Volume] {
        let mut m = polygon(kind, SQUARE, vec![]);
        m.extras.depth_m = Some(2.5);
        m.extras.slope = Some(Slope { rise: 1.0, run: 4.0 });
        // Diagonal-like but not straight: both interior vertices belong to the seam.
        let parts = pieces(&m, &[(-1.0, 2.0), (2.0, 2.0), (8.0, 5.0), (11.0, 5.0)]);
        assert_areas(&parts, &[35.0, 65.0]);
        for p in parts {
            let Geometry::Polygon { pts, .. } = p.geometry else { unreachable!() };
            for coord in [Pt::new(2.0, 2.0), Pt::new(8.0, 5.0)] {
                assert!(pts.iter().any(|&p| p.dist(coord) < 1e-7));
            }
        }
    }
}

#[test]
fn concave_polygon_can_partition_into_more_than_two_pieces() {
    let m = polygon(MarkupKind::Area, &[(0.0, 0.0), (8.0, 0.0), (8.0, 8.0), (6.0, 8.0), (6.0, 2.0), (2.0, 2.0), (2.0, 8.0), (0.0, 8.0)], vec![]);
    let parts = pieces(&m, &[(-1.0, 4.0), (9.0, 4.0)]);
    assert_areas(&parts, &[8.0, 8.0, 24.0]);
}

#[test]
fn untouched_hole_is_preserved_and_cut_hole_becomes_open_notches() {
    // Same winding for outer and hole: even-odd filling still subtracts it.
    let hole = points(&[(4.0, 4.0), (6.0, 4.0), (6.0, 6.0), (4.0, 6.0)]);
    let m = polygon(MarkupKind::Area, SQUARE, vec![hole]);
    let parts = pieces(&m, &[(-1.0, 2.0), (11.0, 2.0)]);
    assert_areas(&parts, &[20.0, 76.0]);
    assert_eq!(parts.iter().map(|p| p.geometry.rings().len() - 1).sum::<usize>(), 1);
    let parts = pieces(&m, &[(-1.0, 5.0), (11.0, 5.0)]);
    assert_areas(&parts, &[48.0, 48.0]);
    assert!(parts.iter().all(|p| p.geometry.rings().len() == 1));
    assert_eq!(split_markup(&m, &points(&[(-1.0, 5.0), (5.0, 5.0)])), SplitResult::Miss, "single slit into a hole");
}

#[test]
fn polygon_vertex_crossings_cut_but_tangencies_and_partial_spans_do_not() {
    let m = polygon(MarkupKind::Area, SQUARE, vec![]);
    assert_areas(&pieces(&m, &[(-1.0, -1.0), (0.0, 0.0), (11.0, 11.0)]), &[50.0, 50.0]);
    for cutter in [
        &[(0.0, 5.0), (10.0, 5.0)][..], // ends on the boundary
        &[(-1.0, 5.0), (5.0, 5.0)],    // finishes inside
        &[(-1.0, 0.0), (11.0, 0.0)],   // coincident edge
        &[(-1.0, 1.0), (1.0, -1.0)],   // tangent corner
        &[(2.0, 2.0), (7.0, 7.0)],     // wholly inside
    ] {
        assert_eq!(split_markup(&m, &points(cutter)), SplitResult::Miss, "{cutter:?}");
    }
}

#[test]
fn transverse_polygon_slice_keeps_spans_beside_a_tangent_or_overlap() {
    let notch_tip = polygon(MarkupKind::Area, &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (8.0, 10.0), (5.0, 5.0), (2.0, 10.0), (0.0, 10.0)], vec![]);
    let cutter = &[(-1.0, 5.0), (11.0, 5.0)];
    assert_areas(&pieces(&notch_tip, cutter), &[17.5, 17.5, 50.0]);

    let flat_notch = polygon(MarkupKind::Area, &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (7.0, 10.0), (7.0, 5.0), (3.0, 5.0), (3.0, 10.0), (0.0, 10.0)], vec![]);
    assert_areas(&pieces(&flat_notch, cutter), &[15.0, 15.0, 50.0]);
}

#[test]
fn slice_tangent_to_hole_is_unsupported_when_the_result_would_touch_its_boundary() {
    let hole = points(&[(5.0, 5.0), (6.0, 6.0), (5.0, 7.0), (4.0, 6.0)]);
    let m = polygon(MarkupKind::Area, SQUARE, vec![hole]);
    assert_eq!(split_markup(&m, &points(&[(-1.0, 5.0), (11.0, 5.0)])), SplitResult::Unsupported);
}

#[test]
fn oval_secants_are_unsupported_but_tangents_and_endpoint_touches_miss() {
    let oval = polygon(MarkupKind::Ellipse, SQUARE, vec![]);
    assert_eq!(split_markup(&oval, &points(&[(1.0, 9.999), (9.0, 9.999)])), SplitResult::Unsupported);
    assert_eq!(split_markup(&oval, &points(&[(1.0, 10.0), (9.0, 10.0)])), SplitResult::Miss);
    assert_eq!(split_markup(&oval, &points(&[(5.0, 5.0), (5.0, 10.0)])), SplitResult::Miss);
}

#[test]
fn crossed_ambiguous_kinds_and_opaque_data_are_not_rewritten() {
    let cutter = points(&[(4.0, -1.0), (4.0, 1.0)]);
    let miss = points(&[(4.0, 5.0), (4.0, 6.0)]);
    let arrow = line(MarkupKind::Arrow);
    assert_eq!(split_markup(&arrow, &cutter), SplitResult::Unsupported);
    assert_eq!(split_markup(&arrow, &miss), SplitResult::Miss);
    let mut raw = line(MarkupKind::Length);
    raw.extras.raw.insert(b"Unknown".to_vec(), RawValue::Null);
    assert_eq!(split_markup(&raw, &cutter), SplitResult::Unsupported);
    assert_eq!(split_markup(&raw, &miss), SplitResult::Miss);
    let box_markup = polygon(MarkupKind::Box, SQUARE, vec![]);
    assert_eq!(split_markup(&box_markup, &cutter), SplitResult::Unsupported);
    let curved = Markup::new(0, MarkupKind::Arrow, Geometry::CurvedPath {
        anchors: points(&[(0.0, 0.0), (8.0, 0.0)]), controls: vec![Some(Pt::new(4.0, 4.0))],
    });
    assert_eq!(split_markup(&curved, &points(&[(4.0, 1.0), (4.0, 3.0)])), SplitResult::Unsupported);
    assert_eq!(split_markup(&curved, &cutter), SplitResult::Miss);
}
