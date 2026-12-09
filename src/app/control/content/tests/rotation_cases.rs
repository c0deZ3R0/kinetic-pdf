//! Rotation geometry and rejection before a clip transaction starts.
//!
//! PATH: src/app/control/content/tests/rotation_cases.rs
//! CONSUMED BY: control content unit tests; uses generated geometry only
use super::*;
use crate::app::picked::{caught, measurement_outlines, BoxRule};
use markup_model::{
    hit::{hit_test_markup, Hit},
    markup::{ClipArt, Geometry, Markup, MarkupKind},
};

#[cfg(feature = "mcp")]
#[test]
fn only_clip_placement_advertises_a_rotation_angle() {
    let schema = rmcp::schemars::schema_for!(Request).to_value();
    let variants = schema["oneOf"].as_array().unwrap();
    for op in ["cut", "paste", "clip"] {
        let fields = &variants.iter().find(|v| v.pointer("/properties/operation/const").is_some_and(|v| v == op)).unwrap()["properties"];
        let place = &fields["place_at"];
        if op == "clip" {
            assert!(place.to_string().contains("PlaceAt"));
            assert!(schema.pointer("/$defs/PlaceAt/properties/rotation_degrees").is_some());
        } else {
            assert!(place.pointer("/properties/at").is_some());
            assert!(place.pointer("/properties/rotation_degrees").is_none());
            assert_eq!(place["additionalProperties"], false);
        }
    }
}

#[test]
fn relative_turn_starts_in_the_requested_basis_on_cropped_rotated_pages() {
    let r = api::PdfRect {
        left: 100.,
        bottom: 150.,
        right: 220.,
        top: 260.,
    };
    for source_rotation in 0..4 {
        let src = PageGeometry {
            rotation: source_rotation,
            bounds: PdfBox {
                left: 30.,
                bottom: 45.,
                right: 600.,
                top: 720.,
            },
        };
        for destination_rotation in 0..4 {
            let dst = PageGeometry {
                rotation: destination_rotation,
                bounds: PdfBox {
                    left: 20.,
                    bottom: 10.,
                    right: 1200.,
                    top: 1400.,
                },
            };
            for (source_point, at) in [
                (None, None),
                (None, Some([500., 550.])),
                (Some([140., 160.]), Some([500., 550.])),
            ] {
                let p = PlaceAt {
                    page: 2,
                    source_point,
                    at,
                    scale: Some(0.75),
                    ..Default::default()
                };
                let zero = clip_corners(src, dst, r, &p).unwrap();
                let pivot = at
                    .map(|[x, y]| Pt::new(x.into(), y.into()))
                    .unwrap_or((zero[0] + zero[2]) * 0.5);
                for degrees in [90., -43., 397.] {
                    let corners = clip_corners(
                        src,
                        dst,
                        r,
                        &PlaceAt {
                            rotation_degrees: Some(degrees),
                            ..p.clone()
                        },
                    )
                    .unwrap();
                    let (sin, cos) = degrees.to_radians().sin_cos();
                    for (p, q) in zero.iter().zip(corners) {
                        let v = *p - pivot;
                        assert!((q - (pivot + Pt::new(cos * v.x - sin * v.y, sin * v.x + cos * v.y))).len() < 0.001);
                    }
                    let v = corners[1] - corners[0];
                    let base = if source_point.is_some() {
                        src.rotation
                    } else {
                        dst.rotation
                    };
                    let expected = (f64::from(base) * 90. + degrees).rem_euclid(360.).to_radians();
                    assert!((v * (1. / v.len()) - Pt::new(expected.cos(), expected.sin())).len() < 1e-5);
                }
            }
        }
    }
}

#[test]
fn invalid_rotation_is_rejected_before_clip_cut_paste_or_preview() {
    let mut s = setup();
    let before = s.app.control_state().document;
    // At zero degrees this 120 pt square fits, but a 45° turn sends a corner off-page.
    for (degrees, at) in [
        (f64::NAN, [150., 150.]),
        (f64::INFINITY, [150., 150.]),
        (45., [60., 60.]),
    ] {
        let p = PlaceAt {
            page: 1,
            at: Some(at),
            rotation_degrees: Some(degrees),
            ..Default::default()
        };
        assert!(run(
            &mut s.app,
            Request::Clip {
                page: 1,
                region: square(),
                place_at: Some(p),
                image: true
            }
        )
        .is_err());
    }
    let place = PlaceAt {
        page: 1,
        at: Some([150., 150.]),
        rotation_degrees: Some(0.),
        ..Default::default()
    };
    for request in [
        Request::Cut {
            page: 1,
            region: square(),
            place_at: Some(place.clone()),
        },
        Request::Paste { place_at: place },
    ] {
        assert_eq!(run(&mut s.app, request).unwrap_err().code, ErrorCode::InvalidParameters);
    }
    assert!(!s.app.is_lifting());
    assert!(s.renders.try_recv().is_err());
    assert_eq!(s.app.control_state().document, before);
}

#[test]
fn selection_and_hits_follow_the_turned_quad_not_its_bounding_box() {
    let art = ClipArt::new(Vec::new(), [60., 20.]);
    let pivot = Pt::new(120., 140.);
    let mut pts = art.corners(pivot, Pt::new(1., 0.), Pt::new(0., 1.), 1.);
    let placement = art.placement(&pts).unwrap();
    rotation::set_orientation(&mut pts, placement, 45., pivot).unwrap();
    let inside = (pts[0] + pts[2]) * 0.5;
    let mut clip = Markup::new(
        0,
        MarkupKind::Clip,
        Geometry::Polygon {
            pts: pts.clone(),
            holes: vec![],
        },
    );
    clip.extras.clip = Some(art);
    let bounds = clip.geometry.bounds().unwrap();
    let outside = Pt::new(bounds.min.x + 1., bounds.max.y - 1.);
    assert_eq!(hit_test_markup(&clip, inside, 0.1), Some(Hit::Inside));
    assert_eq!(hit_test_markup(&clip, outside, 0.1), None);
    assert_eq!(
        hit_test_markup(&clip, pts[2], 0.1),
        Some(Hit::Vertex { ring: 0, index: 2 })
    );
    for (p, expected) in [(inside, true), (outside, false)] {
        let b = PdfBox {
            left: p.x as f32 - 0.1,
            right: p.x as f32 + 0.1,
            bottom: p.y as f32 - 0.1,
            top: p.y as f32 + 0.1,
        };
        assert_eq!(
            caught(&measurement_outlines(&clip.geometry), &b, BoxRule::Touching),
            expected
        );
    }
}
