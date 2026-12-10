//! Regression tests for open paths with straight and quadratic segments.
//!
//! PATH: crates/markup-model/tests/curved_paths.rs
//! CONSUMED BY: the Cargo test runner.

use markup_model::geom::quadratic_point;
use markup_model::hash::geom_hash;
use markup_model::hit::hit_test;
use markup_model::{quantities, Affine, DisplayUnits, Geometry, Hit, Markup, MarkupKind, Pt, QuantityError, Rect, Scale, ScaleId, Slope};

const A: Pt = Pt::new(0.0, 0.0);
const B: Pt = Pt::new(100.0, 0.0);
const C: Pt = Pt::new(50.0, 100.0);
const D: Pt = Pt::new(150.0, 0.0);

fn mixed_path() -> Geometry {
    Geometry::CurvedPath { anchors: vec![A, B, D], controls: vec![Some(C), None] }
}

#[test]
fn flattening_keeps_legacy_paths_and_uses_only_one_copy_of_each_join() {
    assert_eq!(Geometry::Line { a: A, b: B }.flattened_path(), vec![A, B]);
    assert_eq!(Geometry::Polyline { pts: vec![A, B, D] }.flattened_path(), vec![A, B, D]);
    assert!(Geometry::Polygon { pts: vec![A, B, C], holes: vec![] }.flattened_path().is_empty());

    let path = mixed_path();
    let flat = path.flattened_path();
    let peak = Pt::new(50.0, 50.0);
    assert_eq!(path.first_point(), Some(A));
    assert_eq!(path.rings(), vec![&[A, B, D][..]], "samples and controls aren't anchors");
    assert_eq!(flat.first(), Some(&A));
    assert!(flat.contains(&peak));
    assert_eq!(&flat[flat.len() - 2..], &[B, D]);
    assert_eq!(flat.iter().filter(|&&p| p == B).count(), 1);

    let backtrack = Geometry::CurvedPath { anchors: vec![A, A], controls: vec![Some(B)] };
    assert!(backtrack.flattened_path().contains(&Pt::new(50.0, 0.0)), "a collinear curve can double back");
}

#[test]
fn bounds_and_hits_follow_the_curve_not_the_control_or_chord() {
    let path = mixed_path();
    assert_eq!(path.bounds(), Some(Rect::from_corners(A, Pt::new(150.0, 50.0))));
    assert_eq!(hit_test(&path, B, 0.1), Some(Hit::Vertex { ring: 0, index: 1 }));
    assert_eq!(hit_test(&path, Pt::new(50.0, 50.0), 0.1), Some(Hit::Midpoint { ring: 0, index: 0 }));
    assert_eq!(hit_test(&path, quadratic_point(A, C, B, 0.3), 0.001), Some(Hit::Edge { ring: 0, index: 0 }));
    assert_eq!(hit_test(&path, Pt::new(110.0, 0.0), 0.1), Some(Hit::Edge { ring: 0, index: 1 }));
    assert_eq!(hit_test(&path, Pt::new(50.0, 0.0), 0.1), None, "no chord or closing edge");
    assert_eq!(hit_test(&path, C, 0.1), None, "the control is not a handle");

    let asymmetric = Geometry::CurvedPath { anchors: vec![A, Pt::new(100.0, 45.0)], controls: vec![Some(Pt::new(50.0, 90.0))] };
    assert!((asymmetric.bounds().unwrap().max.y - 60.0).abs() < 1e-12, "the extremum need not be at t = 0.5");
}

#[test]
fn quantities_measure_scaled_arc_length_and_straight_segments() {
    let scale = Scale::from_view_axes(ScaleId(1), (1.0, 2.0), (1.0, 0.5), 0, DisplayUnits::METRIC).unwrap();
    // After scaling, x' = 200 and y' = 100 (1 - 2t). Integrating speed from 0 to 1:
    let arc = (200.0f64.hypot(100.0) + 400.0 * 0.5f64.asinh()) / 2.0;
    let length = Markup::new(0, MarkupKind::Length, Geometry::CurvedPath { anchors: vec![A, B], controls: vec![Some(C)] });
    assert!((quantities(&length, Some(&scale)).unwrap().length_m.unwrap() - arc).abs() < 1e-6);
    assert!(quantities(&length, None).unwrap().uncalibrated);

    let mut run = Markup::new(0, MarkupKind::Polylength, mixed_path());
    run.extras.slope = Some(Slope { rise: 3.0, run: 4.0 });
    let measured = quantities(&run, Some(&scale)).unwrap().length_m.unwrap();
    assert!((measured - (arc + 100.0) * 1.25).abs() < 1e-6, "{measured}");

    run.geometry = Geometry::CurvedPath { anchors: vec![A, B, D], controls: vec![Some(C)] };
    assert_eq!(quantities(&run, None), Err(QuantityError::WrongGeometry));
    run.geometry = Geometry::CurvedPath { anchors: vec![A, B], controls: vec![None] };
    assert_eq!(quantities(&run, None), Err(QuantityError::WrongGeometry));
    run.geometry = Geometry::CurvedPath { anchors: vec![A, B], controls: vec![Some(Pt::new(f64::NAN, 0.0))] };
    assert_eq!(quantities(&run, Some(&scale)), Err(QuantityError::NotFinite));
}

#[test]
fn editing_anchors_keeps_control_slots_aligned() {
    let mut path = mixed_path();
    let midpoint = quadratic_point(A, C, B, 0.5);
    let old_outline = path.flattened_path();
    assert!(path.insert_vertex(0, 1, midpoint));
    assert_eq!(path.flattened_path(), old_outline, "insertion at the curve midpoint preserves its shape");
    assert_eq!(path, Geometry::CurvedPath {
        anchors: vec![A, midpoint, B, D], controls: vec![Some(A.midpoint(C)), Some(B.midpoint(C)), None],
    });
    *path.vertex_mut(0, 1).unwrap() = Pt::new(50.0, 60.0);
    assert_eq!(path.vertex(0, 1), Some(Pt::new(50.0, 60.0)));
    assert!(path.vertex_mut(1, 0).is_none());
    assert!(path.remove_vertex(0, 0), "the first edge goes but the second curve stays");
    assert_eq!(path, Geometry::CurvedPath {
        anchors: vec![Pt::new(50.0, 60.0), B, D], controls: vec![Some(B.midpoint(C)), None],
    });
    assert!(path.insert_vertex(0, 2, Pt::new(125.0, 0.0)), "a straight segment splits into two straight segments");
    assert!(path.remove_vertex(0, 1), "removing a curve's anchor rejoins its neighbors with a straight edge");
    assert_eq!(path, Geometry::Polyline { pts: vec![Pt::new(50.0, 60.0), Pt::new(125.0, 0.0), D] });
}

#[test]
fn affine_changes_apply_to_controls_as_well_as_anchors() {
    let m = Markup::new(0, MarkupKind::Polylength, mixed_path());
    let map = Affine([0.0, 2.0, -1.0, 0.0, 4.0, 6.0]);
    assert_eq!(m.transformed(&map).geometry, Geometry::CurvedPath {
        anchors: vec![map.apply(A), map.apply(B), map.apply(D)], controls: vec![Some(map.apply(C)), None],
    });
}

#[test]
fn hash_keeps_curve_controls_and_their_segment_positions() {
    let with_controls = |controls| Geometry::CurvedPath { anchors: vec![A, B, D], controls };
    let c = Pt::new(123.456_789_123, 70.0);
    let saved = with_controls(vec![Some(c), None]);
    let read_back = with_controls(vec![Some(Pt::new(f64::from(c.x as f32), c.y)), None]);
    assert_ne!(saved, read_back);
    assert_eq!(geom_hash(&saved, None), geom_hash(&read_back, None));
    for changed in [with_controls(vec![None, Some(c)]), with_controls(vec![Some(C), None]), Geometry::Polyline { pts: vec![A, B, D] }] {
        assert_ne!(geom_hash(&saved, None), geom_hash(&changed, None));
    }
    let serialized = serde_json::to_string(&saved).unwrap();
    assert_eq!(serde_json::from_str::<Geometry>(&serialized).unwrap(), saved);
}
