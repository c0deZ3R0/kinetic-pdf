//! Regression tests for closed quadratic rings, cutouts, analytic areas and fill.
//!
//! PATH: crates/markup-model/tests/curved_polygons.rs
//! CONSUMED BY: the Cargo test runner.

use markup_model::geom::{quadratic_length, quadratic_point, signed_area, triangulate};
use markup_model::hash::geom_hash;
use markup_model::hit::{hit_test, hit_test_markup};
use markup_model::{quantities, Affine, DisplayUnits, Geometry, HAlign, Hit, Markup, MarkupKind, MarkupStore, Pt, QuantityError, Rect, RunFormat, Scale, ScaleId, ScaleStore, Slope, TextBox};

const fn p(x: f64, y: f64) -> Pt {
    Pt::new(x, y)
}

fn square(lo: f64, hi: f64) -> Vec<Pt> {
    vec![p(lo, lo), p(hi, lo), p(hi, hi), p(lo, hi)]
}

fn bowed_square() -> Geometry {
    Geometry::polygon_with_controls(
        square(0.0, 100.0), vec![None, None, None, Some(p(-40.0, 50.0))],
        vec![square(20.0, 40.0)], vec![vec![None, None, None, Some(p(10.0, 30.0))]],
    )
}

#[test]
fn flattening_closes_each_ring_without_a_repeated_point() {
    let path = bowed_square();
    let (outer, holes) = path.flattened_polygon().unwrap();
    assert_eq!(outer.first(), Some(&p(0.0, 0.0)));
    assert_ne!(outer.first(), outer.last());
    assert!(outer.contains(&p(-20.0, 50.0)), "last-to-first edge bows outward");
    assert!(holes[0].contains(&p(15.0, 30.0)));
    assert_ne!(holes[0].first(), holes[0].last());
    assert_eq!(path.rings().iter().map(|ring| ring.len()).collect::<Vec<_>>(), vec![4, 4]);
    assert_eq!(path.first_point(), Some(p(0.0, 0.0)));
    assert_eq!(path.bounds(), Some(Rect::from_corners(p(-20.0, 0.0), p(100.0, 100.0))));
    assert!(path.path_label_anchor().is_none());

    let mut legacy_outer = square(0.0, 100.0);
    legacy_outer.push(legacy_outer[0]);
    let legacy = Geometry::Polygon { pts: legacy_outer, holes: vec![] };
    assert_eq!(legacy.flattened_polygon(), Some((square(0.0, 100.0), vec![])));
}

#[test]
fn constructor_normalizes_slots_and_keeps_straight_geometry_legacy() {
    let outer = square(0.0, 100.0);
    let hole = square(20.0, 40.0);
    assert_eq!(
        Geometry::polygon_with_controls(outer.clone(), vec![None], vec![hole.clone()], vec![]),
        Geometry::Polygon { pts: outer.clone(), holes: vec![hole.clone()] },
    );
    assert_eq!(
        Geometry::polygon_with_controls(outer.clone(), vec![], vec![hole.clone()], vec![vec![Some(p(30.0, 10.0))]]),
        Geometry::CurvedPolygon { pts: outer, controls: vec![None; 4], holes: vec![hole], hole_controls: vec![vec![Some(p(30.0, 10.0)), None, None, None]] },
    );
}

#[test]
fn two_anchors_can_enclose_a_d_or_lens_but_a_straight_pair_cannot() {
    let anchors = vec![p(0.0, 0.0), p(100.0, 0.0)];
    let mut closed = anchors.clone();
    closed.push(anchors[0]);
    let scale = Scale::uniform(ScaleId(1), 1.0, "1 pt = 1 m").unwrap();
    for (first, expected) in [(None, 2_000.0), (Some(p(50.0, -30.0)), 3_000.0)] {
        let path = Geometry::polygon_with_controls(closed.clone(), vec![first, Some(p(50.0, 60.0)), None], vec![], vec![]);
        assert_eq!(path.rings()[0], anchors.as_slice());
        let (flat, holes) = path.flattened_polygon().unwrap();
        assert!(holes.is_empty());
        assert_ne!(flat.first(), flat.last());
        assert_eq!(hit_test(&path, p(50.0, 30.0), 0.01), Some(Hit::Midpoint { ring: 0, index: 1 }));
        let m = Markup::new(0, MarkupKind::Area, path);
        let q = quantities(&m, Some(&scale)).unwrap();
        assert!((q.area_m2.unwrap() - expected).abs() < 1e-10);
        let id = m.id;
        assert!(!MarkupStore::bulk([m], &ScaleStore::default()).measured(id).unwrap().triangles.is_empty());
    }
    let shallow = Geometry::polygon_with_controls(anchors.clone(), vec![None, Some(p(50.0, 0.001))], vec![], vec![]);
    assert!(quantities(&Markup::new(0, MarkupKind::Area, shallow), Some(&scale)).unwrap().area_m2.unwrap() > 0.0);
    for control in [None, Some(p(50.0, 0.0))] {
        let degenerate = Geometry::polygon_with_controls(anchors.clone(), vec![None, control], vec![], vec![]);
        assert!(quantities(&Markup::new(0, MarkupKind::Area, degenerate), None).is_err());
    }

    let mut triangle = Geometry::polygon_with_controls(vec![anchors[0], p(50.0, 0.0), anchors[1]],
        vec![None, None, Some(p(50.0, 60.0))], vec![], vec![]);
    assert!(triangle.remove_vertex(0, 1), "removing a straight-edge anchor leaves a valid D");
    assert_eq!(triangle.rings()[0], anchors.as_slice());
}

#[test]
fn curved_cutouts_subtract_from_area_and_volume_but_not_perimeter() {
    let scale = Scale::from_view_axes(ScaleId(1), (1.0, 2.0), (1.0, 0.5), 0, DisplayUnits::METRIC).unwrap();
    let mut m = Markup::new(0, MarkupKind::Volume, bowed_square());
    m.extras.depth_m = Some(2.0);
    m.extras.slope = Some(Slope { rise: 3.0, run: 4.0 });
    let q = quantities(&m, Some(&scale)).unwrap();
    // Each bowed side adds 2/3 × height × midpoint bulge to its ring.
    let expected = 10_000.0 - 400.0 + 2.0 / 3.0 * (100.0 * 20.0 - 20.0 * 5.0);
    assert!((q.area_m2.unwrap() / 1.25 - expected).abs() < 1e-10, "{q:?}");
    assert!((q.volume_m3.unwrap() / 2.0 - expected).abs() < 1e-10);
    let perimeter = 450.0 + quadratic_length(p(0.0, 100.0), p(-40.0, 50.0), p(0.0, 0.0), 2.0, 0.5);
    assert!((q.perimeter_m.unwrap() - perimeter).abs() < 0.02);
    for kind in [MarkupKind::Area, MarkupKind::Perimeter] {
        m.kind = kind;
        let other = quantities(&m, Some(&scale)).unwrap();
        assert_eq!(other.area_m2, q.area_m2);
        assert_eq!(other.perimeter_m, q.perimeter_m);
        assert_eq!(other.volume_m3, None);
    }
    assert!(quantities(&m, None).unwrap().uncalibrated);
}

#[test]
fn fill_triangles_cover_curved_material_and_exclude_the_cutout() {
    let geometry = bowed_square();
    let (outer, holes) = geometry.flattened_polygon().unwrap();
    let m = Markup::new(0, MarkupKind::Area, geometry);
    let id = m.id;
    let store = MarkupStore::bulk([m], &ScaleStore::default());
    let triangles = &store.measured(id).unwrap().triangles;
    let covered: f64 = triangles.iter().map(|t| signed_area(t).abs()).sum();
    assert!((covered - (signed_area(&outer).abs() - signed_area(&holes[0]).abs())).abs() < 1e-8);
    for tri in triangles {
        let center = (tri[0] + tri[1] + tri[2]) * (1.0 / 3.0);
        assert!(markup_model::geom::point_in_ring(center, &outer));
        assert!(!markup_model::geom::point_in_ring(center, &holes[0]));
    }
}

#[test]
fn curve_crossings_and_invalid_controls_do_not_measure() {
    let mut m = Markup::new(0, MarkupKind::Area, bowed_square());
    let Geometry::CurvedPolygon { hole_controls, .. } = &mut m.geometry else { panic!() };
    hole_controls[0][3] = Some(p(-100.0, 30.0));
    assert_eq!(quantities(&m, None), Err(QuantityError::BadCutout { index: 0 }));
    assert!(MarkupStore::bulk([m.clone()], &ScaleStore::default()).measured(m.id).unwrap().triangles.is_empty());
    let Geometry::CurvedPolygon { controls, .. } = &mut m.geometry else { panic!() };
    controls[3] = Some(p(f64::INFINITY, 50.0));
    assert_eq!(quantities(&m, None), Err(QuantityError::NotFinite));
    let Geometry::CurvedPolygon { controls, .. } = &mut m.geometry else { panic!() };
    controls.pop();
    assert_eq!(quantities(&m, None), Err(QuantityError::WrongGeometry));
}

#[test]
fn hits_use_the_outline_and_cutouts_with_anchor_edge_indices() {
    let path = bowed_square();
    assert_eq!(hit_test(&path, p(20.0, 40.0), 0.02), Some(Hit::Vertex { ring: 1, index: 3 }));
    assert_eq!(hit_test(&path, p(-20.0, 50.0), 0.02), Some(Hit::Midpoint { ring: 0, index: 3 }));
    assert_eq!(hit_test(&path, quadratic_point(p(20.0, 40.0), p(10.0, 30.0), p(20.0, 20.0), 0.3), 0.01), Some(Hit::Edge { ring: 1, index: 3 }));
    assert_eq!(hit_test(&path, p(-10.0, 50.0), 0.02), Some(Hit::Inside));
    assert_eq!(hit_test(&path, p(17.0, 30.0), 0.02), None, "inside the curved part of a cutout");
    assert_eq!(hit_test(&path, p(-22.0, 50.0), 0.02), None);
}

#[test]
fn inserting_on_the_closing_edge_splits_its_controls_and_keeps_other_rings() {
    let mut path = bowed_square();
    let initial = path.flattened_polygon().unwrap();
    assert!(path.insert_vertex(0, 4, p(-20.0, 50.0)));
    assert!(path.insert_vertex(1, 0, p(15.0, 30.0)));
    let (outer, holes) = path.flattened_polygon().unwrap();
    assert_eq!(outer, initial.0, "splitting at the true midpoint leaves the outline unchanged");
    let mut original_hole = initial.1[0].clone();
    let mid = original_hole.iter().position(|&pt| pt == p(15.0, 30.0)).unwrap();
    original_hole.rotate_left(mid);
    assert_eq!(holes[0], original_hole);
    assert_eq!(path.vertex(1, 0), Some(p(15.0, 30.0)));
    *path.vertex_mut(1, 0).unwrap() = p(16.0, 30.0);
    assert!(path.remove_vertex(1, 0));
    let Geometry::CurvedPolygon { hole_controls, .. } = &path else { panic!() };
    assert_eq!(hole_controls, &vec![vec![None; 4]]);
    assert!(path.remove_vertex(0, 4));
    assert_eq!(path, Geometry::Polygon { pts: square(0.0, 100.0), holes: vec![square(20.0, 40.0)] });
}

#[test]
fn transforms_and_hashes_include_control_slots_in_every_ring() {
    let original = bowed_square();
    let m = Markup::new(0, MarkupKind::Area, original.clone());
    let affine = Affine([0.0, 2.0, -1.0, 0.0, 8.0, 16.0]);
    let Geometry::CurvedPolygon { pts, controls, holes, hole_controls } = m.transformed(&affine).geometry else { panic!() };
    assert_eq!(pts[0], affine.apply(p(0.0, 0.0)));
    assert_eq!(holes[0][0], affine.apply(p(20.0, 20.0)));
    assert_eq!(controls[3], Some(affine.apply(p(-40.0, 50.0))));
    assert_eq!(hole_controls[0][3], Some(affine.apply(p(10.0, 30.0))));
    let mut changed = original.clone();
    let Geometry::CurvedPolygon { hole_controls, .. } = &mut changed else { panic!() };
    hole_controls[0].rotate_left(1);
    assert_ne!(geom_hash(&original, None), geom_hash(&changed, None));
    assert_eq!(serde_json::from_str::<Geometry>(&serde_json::to_string(&original).unwrap()).unwrap(), original);
}

#[test]
fn open_path_labels_and_curved_stroke_kinds_use_the_shared_path() {
    let polyline = Geometry::Polyline { pts: vec![p(0.0, 0.0), p(4.0, 0.0), p(4.0, 12.0)] };
    assert_eq!(polyline.path_label_anchor(), Some(p(4.0, 4.0)));
    let g = Geometry::CurvedPath { anchors: vec![p(0.0, 0.0), p(100.0, 0.0)], controls: vec![Some(p(50.0, 100.0))] };
    assert!(g.path_label_anchor().unwrap().dist(p(50.0, 50.0)) < 1e-12);
    assert!(g.flattened_polygon().is_none());
    for kind in [MarkupKind::Arrow, MarkupKind::Pen] {
        let m = Markup::new(0, kind, g.clone());
        assert_eq!(hit_test_markup(&m, p(0.0, 0.0), 0.01), Some(Hit::Vertex { ring: 0, index: 0 }));
        assert_eq!(hit_test_markup(&m, p(50.0, 50.0), 0.01), Some(Hit::Midpoint { ring: 0, index: 0 }));
    }
}

#[test]
fn placement_bounds_include_the_tight_leader_extrema_and_reject_nonfinite_points() {
    let path = bowed_square();
    let area = Markup::new(0, MarkupKind::Area, path.clone());
    assert_eq!(area.placement_bounds(), path.bounds());

    let corners = vec![p(0.0, 0.0), p(0.0, 100.0), p(-50.0, 100.0), p(-50.0, 0.0)];
    let mut m = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts: corners, holes: vec![] });
    m.style.width = 40.0;
    let mut text = TextBox::plain("Callout", &RunFormat::default(), HAlign::Left);
    text.callout = Some(p(20.0, 50.0));
    m.extras.text = Some(text);
    assert_eq!(m.placement_bounds(), Some(Rect::from_corners(p(-50.0, 0.0), p(20.0, 100.0))));
    m.extras.text.as_mut().unwrap().callout_control = Some(p(0.0, 170.0));
    assert_eq!(m.placement_bounds(), Some(Rect::from_corners(p(-50.0, 0.0), p(20.0, 110.0))), "not the control hull or stroke extent");

    m.for_each_place_mut(|point| *point = *point + p(5.0, 6.0));
    let text = m.extras.text.as_ref().unwrap();
    assert_eq!(text.callout, Some(p(25.0, 56.0)));
    assert_eq!(text.callout_control, Some(p(5.0, 176.0)));
    assert_eq!(m.placement_bounds(), Some(Rect::from_corners(p(-45.0, 6.0), p(25.0, 116.0))));
    m.extras.text.as_mut().unwrap().callout_control = Some(p(f64::NAN, 0.0));
    assert_eq!(m.placement_bounds(), None);
    m.extras.text.as_mut().unwrap().callout_control = None;
    m.extras.text.as_mut().unwrap().callout = Some(p(f64::INFINITY, 0.0));
    assert_eq!(m.placement_bounds(), None);
    m.extras.text.as_mut().unwrap().callout = None;
    *m.geometry.vertex_mut(0, 2).unwrap() = p(f64::NAN, 0.0);
    assert_eq!(m.placement_bounds(), None);
}

#[test]
fn triangulation_handles_many_blocked_ears_on_a_straight_polygon() {
    let mut comb = vec![p(0.0, 0.0), p(601.0, 0.0), p(601.0, 3.0)];
    for i in (0..200).rev() {
        let x = f64::from(i * 3);
        comb.extend([p(x + 3.0, 3.0), p(x + 3.0, 1.0), p(x + 2.0, 1.0), p(x + 2.0, 3.0)]);
    }
    comb.push(p(0.0, 3.0));
    let triangles = triangulate(&comb);
    assert_eq!(triangles.len(), comb.len() - 2);
    assert_eq!(triangles.iter().map(|t| signed_area(t).abs()).sum::<f64>(), signed_area(&comb));
}
