//! Curved split regressions: exact controls, repeated crossings, curved cutouts and quantities.
//! PATH: crates/markup-model/src/split/tests/curved.rs
//! CONSUMED BY: markup-model's split tests.

use super::*;

#[test]
fn curved_paths_keep_exact_subcurves_and_uncrossed_bends() {
    let p = Pt::new;
    for kind in [MarkupKind::Length, MarkupKind::Polylength, MarkupKind::Line, MarkupKind::Pen] {
        let m = Markup::new(0, kind, Geometry::CurvedPath {
            anchors: vec![p(-4., 0.), p(0., 0.), p(8., 0.)], controls: vec![None, Some(p(4., 8.))],
        });
        let straight = pieces(&m, &[(-2., -1.), (-2., 1.)]);
        assert_eq!(straight[1].geometry, Geometry::CurvedPath {
            anchors: vec![p(-2., 0.), p(0., 0.), p(8., 0.)], controls: vec![None, Some(p(4., 8.))],
        });
        let parts = pieces(&m, &[(-1., 3.), (9., 3.)]);
        assert_eq!(parts.len(), 3);
        if kind == MarkupKind::Polylength {
            let scale = crate::Scale::from_ratio(ScaleId::new(), 100.).unwrap();
            let length = |m: &Markup| crate::quantities(m, Some(&scale)).unwrap().length_m.unwrap();
            assert!((parts.iter().map(length).sum::<f64>() - length(&m)).abs() < 1e-7);
        }
        assert_eq!(parts[1].geometry, Geometry::CurvedPath { anchors: vec![p(2., 3.), p(6., 3.)], controls: vec![Some(p(4., 5.))] });
        assert_eq!(split_markup(&m, &points(&[(-1., 4.), (9., 4.)])), SplitResult::Miss, "tangent");
        assert_eq!(split_markup(&m, &points(&[(1., 3.), (2., 3.)])), SplitResult::Miss, "ends at curve");
        let at_vertex = pieces(&m, &[(0., -2.), (0., 2.)]);
        assert_eq!(at_vertex.len(), 2, "shared anchor counts once");
    }
}

#[test]
fn collinear_control_survives_cuts_through_it_and_elsewhere() {
    let p = Pt::new;
    let m = Markup::new(0, MarkupKind::Area, Geometry::polygon_with_controls(
        vec![p(0., 0.), p(12., 0.), p(12., 8.), p(0., 8.)],
        vec![None, None, Some(p(4., 8.)), None], vec![], vec![],
    ));
    let parts = pieces(&m, &[(-1., 3.), (13., 3.)]);
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().any(|m| m.geometry.curve_controls(0).contains(&Some(p(4., 8.)))));
    // At t=1/2 the nonuniformly parameterized straight edge reaches x=5, not 6.
    let parts = pieces(&m, &[(5., -1.), (5., 9.)]);
    assert_eq!(parts.len(), 2);
    let controls: Vec<_> = parts.iter().flat_map(|m| m.geometry.curve_controls(0).iter().flatten().copied()).collect();
    assert!(controls.contains(&p(8., 8.)) && controls.contains(&p(2., 8.)), "{controls:?}");
}

#[test]
fn splitting_a_shallow_bow_preserves_analytic_area_and_volume() {
    let p = Pt::new;
    let mut m = Markup::new(0, MarkupKind::Volume, Geometry::polygon_with_controls(
        vec![p(0., 0.), p(1200., 0.), p(1200., 1.), p(0., 1.)],
        vec![None, None, Some(p(600., 1.019)), None], vec![], vec![],
    ));
    m.extras.depth_m = Some(3.);
    let scale = crate::Scale::from_ratio(ScaleId::new(), 100.).unwrap();
    let measure = |m: &Markup| crate::quantities(m, Some(&scale)).unwrap();
    let before = measure(&m);
    let expected = 1200. * (1. + 0.019 / 3.) * scale.metres_per_point_x * scale.metres_per_point_y;
    assert!((before.area_m2.unwrap() - expected).abs() < 1e-12);
    for x in [600., 437.] {
        let parts = pieces(&m, &[(x, -1.), (x, 2.)]);
        assert_eq!(parts.len(), 2);
        let area: f64 = parts.iter().map(|p| measure(p).area_m2.unwrap()).sum();
        let volume: f64 = parts.iter().map(|p| measure(p).volume_m3.unwrap()).sum();
        // The polygon overlay rounds straight vertices to its 1e-8 point grid.
        assert!((area - expected).abs() < 1e-8, "{area} vs {expected}");
        assert!((volume - before.volume_m3.unwrap()).abs() < 3e-8);
    }
}

// An arched top (maximum y=12), and optionally a cutout with an arched top.
fn region(kind: MarkupKind, hole: bool) -> Markup {
    let p = Pt::new;
    let mut m = Markup::new(0, kind, Geometry::polygon_with_controls(
        vec![p(0., 0.), p(12., 0.), p(12., 8.), p(0., 8.)], vec![None, None, Some(p(6., 16.)), None],
        if hole { vec![vec![p(4., 2.), p(8., 2.), p(8., 5.), p(4., 5.)]] } else { vec![] },
        if hole { vec![vec![None, None, Some(p(6., 7.)), None]] } else { vec![] },
    ));
    m.extras.depth_m = Some(3.);
    m
}

#[test]
fn arched_region_crossed_twice_on_one_bend_never_flattens_the_outline() {
    let p = Pt::new;
    let m = region(MarkupKind::Area, false);
    let parts = pieces(&m, &[(-1., 11.), (13., 11.)]);
    assert_eq!(parts.len(), 2);
    let controls: Vec<_> = parts.iter().flat_map(|m| m.geometry.curve_controls(0).iter().flatten().copied()).collect();
    for c in [p(1.5, 10.), p(6., 13.), p(10.5, 10.)] { assert!(controls.contains(&c), "{controls:?}"); }
    assert_eq!(controls.len(), 3);
    assert_eq!(split_markup(&m, &points(&[(-2., 12.), (14., 12.)])), SplitResult::Miss);
}

#[test]
fn bent_cutter_crosses_arched_region_repeatedly_in_one_operation() {
    let m = region(MarkupKind::Area, false);
    let parts = pieces(&m, &[(3., -1.), (3., 14.), (9., 14.), (9., -1.)]);
    assert_eq!(parts.len(), 3);
    for part in parts {
        let Geometry::CurvedPolygon { controls, .. } = part.geometry else { panic!("lost arch") };
        assert_eq!(controls.iter().flatten().count(), 1);
    }
}

#[test]
fn cutting_curved_outline_and_hole_restores_arcs_on_both_notches() {
    for kind in [MarkupKind::Area, MarkupKind::Perimeter, MarkupKind::Volume] {
        let m = region(kind, true);
        let parts = pieces(&m, &[(6., -1.), (6., 14.)]);
        assert_eq!(parts.len(), 2);
        let scale = crate::Scale::from_ratio(ScaleId::new(), 100.).unwrap();
        let quantity = |m: &Markup| crate::quantities(m, Some(&scale)).unwrap();
        let before = quantity(&m);
        let sum = |get: fn(crate::Quantities) -> Option<f64>| parts.iter().map(|p| get(quantity(p)).unwrap()).sum::<f64>();
        assert!((sum(|q| q.area_m2) - before.area_m2.unwrap()).abs() < 1e-5);
        if kind == MarkupKind::Volume { assert!((sum(|q| q.volume_m3) - before.volume_m3.unwrap()).abs() < 3e-5); }
        assert!(sum(|q| q.perimeter_m) > before.perimeter_m.unwrap());
        for part in &parts {
            let Geometry::CurvedPolygon { controls, pts, holes, .. } = &part.geometry else { panic!("lost curves") };
            assert!(holes.is_empty());
            assert_eq!(controls.iter().flatten().count(), 2);
            assert!(pts.contains(&Pt::new(6., 6.)) && pts.contains(&Pt::new(6., 12.)));
        }
        let parts = pieces(&m, &[(1.1, -1.), (2.3, 14.)]);
        let with_hole = parts.iter().find(|p| p.geometry.rings().len() == 2).unwrap();
        assert!(with_hole.geometry.curve_controls(1).contains(&Some(Pt::new(6., 7.))));
    }
}
