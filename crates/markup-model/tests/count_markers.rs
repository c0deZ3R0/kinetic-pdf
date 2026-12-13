//! Count marker regressions - Test shared artwork, persistence and picking.
//!
//! PATH: crates/markup-model/tests/count_markers.rs
//! CONSUMED BY: cargo test -p markup-model

use markup_model::count::{CountCap, CountCommand, CountFillRole, CountFillRule, CountJoin, CountPaint, MAX_SVG_BYTES};
use markup_model::{CountMarker, CountSymbol, Geometry, Hit, Markup, MarkupKind, MarkupStore, Pt, Rect, ScaleStore, Style};
use serde_json::json;

fn svg(text: impl Into<String>, size_pt: f64) -> CountMarker {
    CountMarker { size_pt, symbol: CountSymbol::Svg { svg: text.into() } }
}

fn approx(a: f64, b: f64) { assert!((a - b).abs() < 1e-9, "{a} != {b}"); }

#[test]
fn builtin_size_is_nominal_and_stroke_is_separate() {
    let default = CountMarker::default();
    assert_eq!(default, CountMarker { size_pt: 10.0, symbol: CountSymbol::Plus });
    for symbol in [CountSymbol::Plus, CountSymbol::X, CountSymbol::Circle, CountSymbol::Square, CountSymbol::Triangle, CountSymbol::Diamond] {
        let closed = symbol.nominally_closed();
        let art = CountMarker { size_pt: 40.0, symbol }.compile().unwrap();
        let nominal = art.nominal_bounds;
        approx(nominal.width().max(nominal.height()), 40.0);
        assert_eq!(nominal.center(), Pt::default());
        assert_eq!(art.bounds(0.0), nominal);
        assert_eq!(art.bounds(4.0), nominal.expand(2.0));
        assert_eq!(art.has_fill(), closed);
        assert_eq!(art.paths[0].fill, closed.then_some(CountFillRule::NonZero));
        if closed { assert_eq!(art.paths[0].fill_role, CountFillRole::Optional); }
    }
    for size_pt in [0.0, -3.0, f64::NAN, f64::INFINITY, 1001.0] {
        assert!(CountMarker { size_pt, ..default.clone() }.validate().is_err());
    }
}

#[test]
fn svg_geometry_is_centred_y_up_and_fitted_without_controls_or_viewport_whitespace() {
    let art = svg(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200" width="200px" height="200">
      <g transform="translate(50 60) scale(2)"><path d="M0 0 Q10 -20 20 0 Z" fill-rule="evenodd"/></g>
    </svg>"#, 20.0).compile().unwrap();
    let bounds = art.nominal_bounds;
    approx(bounds.width(), 20.0);
    approx(bounds.height(), 10.0);
    assert_eq!(bounds.center(), Pt::default());
    assert_eq!(art.bounds(123.0), bounds, "fill only does not change with boldness");
    let path = &art.paths[0];
    assert_eq!(path.fill, Some(CountFillRule::EvenOdd));
    assert_eq!(path.commands[0], CountCommand::MoveTo(Pt::new(-10.0, -5.0)));
    assert!(matches!(path.commands[1], CountCommand::CubicTo(_, _, p) if p == Pt::new(10.0, -5.0)));
}

#[test]
fn svg_arcs_and_relative_smooth_quadratics_compile_to_correct_cubics() {
    let arc = svg(r#"<svg><path d="M0 0 A10 10 0 0 1 20 0Z"/></svg>"#, 20.0).compile().unwrap();
    approx(arc.nominal_bounds.width(), 20.0);
    approx(arc.nominal_bounds.height(), 10.0);
    let smooth = svg(r#"<svg><path d="M10 20 q10 -20 20 0 t20 0 Z"/></svg>"#, 40.0).compile().unwrap();
    approx(smooth.nominal_bounds.height(), 20.0);
    let CountCommand::CubicTo(a, _, to) = smooth.paths[0].commands[2] else { panic!("smooth quadratic must be a cubic") };
    approx(a.x, 20.0 / 3.0);
    approx(a.y, -40.0 / 3.0);
    assert_eq!(to, Pt::new(20.0, 0.0));
}

#[test]
fn svg_keeps_monochrome_fill_and_stroke_with_independent_size_and_boldness() {
    let source = r#"<svg color="red" fill="currentColor">
        <rect width="20" height="10" rx="2"/>
        <path d="M0 0 L10 10 20 0" style="fill:none;stroke:#ff0000;stroke-width:4;stroke-linecap:square;stroke-linejoin:miter;stroke-miterlimit:6"/>
    </svg>"#;
    let small = svg(source, 10.0).compile().unwrap();
    let large = svg(source, 20.0).compile().unwrap();
    assert_eq!(small.paths[0].fill, Some(CountFillRule::NonZero));
    assert_eq!(small.paths[0].fill_role, CountFillRole::Fallback);
    assert!(small.paths[0].stroke.is_none());
    assert!(small.paths[1].fill.is_none());
    let stroke = large.paths[1].stroke.unwrap();
    assert_eq!(stroke, small.paths[1].stroke.unwrap(), "changing size does not change stroke");
    assert_eq!((stroke.width_factor, stroke.cap, stroke.join, stroke.miter_limit), (2.0, CountCap::Square, CountJoin::Miter, 6.0));
    // At a 2pt base, the half width is 2pt. Permit an outer miter tip 6x as far.
    assert_eq!(large.bounds(2.0), large.nominal_bounds.expand(12.0));
}

#[test]
fn svg_rejects_active_unknown_and_invalid_input() {
    for bad in [
        r#"<!DOCTYPE svg><svg><path d="M0 0 L1 2 3 0Z"/></svg>"#,
        r#"<!DOCTYPE svg [<!ENTITY x SYSTEM 'file:///private'>]><svg>&x;</svg>"#,
        r#"<svg><path d="M0 0 L&#x31; 2 3 0Z"/></svg>"#,
        r#"<?xml-stylesheet href="https://example.com/style"?><svg/>"#,
        r#"<svg><script/></svg>"#,
        r#"<svg><image href="file:///private"/></svg>"#,
        r#"<svg><text>hello</text></svg>"#,
        r#"<svg><filter/></svg>"#,
        r#"<svg><foreignObject/></svg>"#,
        r##"<svg><use href="#a"/></svg>"##,
        r#"<svg><circle r="10" onload="alert(1)"/></svg>"#,
        r#"<svg><circle r="10" style="stroke:url(https://example.com)"/></svg>"#,
        r#"<svg><circle r="10" fill="url(#gradient)"/></svg>"#,
        r#"<svg><circle r="10" fill="blue" stroke="red"/></svg>"#,
        r#"<svg><circle r="10"/><rect fill="red" width="2" height="3"/></svg>"#,
        r#"<svg><circle r="NaN"/></svg>"#,
        r#"<svg width="0"><circle r="10"/></svg>"#,
        r#"<svg viewBox="0 0 10 -1"><circle r="10"/></svg>"#,
        r#"<svg><circle r="10" transform="scale(0)"/></svg>"#,
        r#"<svg><circle r="10" transform="scale(1e90)"/></svg>"#,
        r#"<svg><g transform="scale(2,1)"><circle r="10" stroke="black"/></g></svg>"#,
        r#"<svg><path d="M0 0 L1e99 1 2 2Z"/></svg>"#,
        r#"<svg><path d="M0 0 A1e100 1 0 0 0 1 1 L3 3"/></svg>"#,
        r#"<svg><path d="M0 0 A1 1 0 0 0 1e-250 1e-250 L3 3"/></svg>"#,
        r#"<svg><path d="M1 1Z"/></svg>"#,
        r#"<svg><circle r="7" fill="none"/></svg>"#,
    ] {
        assert!(svg(bad, 10.0).validate().is_err(), "accepted {bad}");
    }
}

#[test]
fn svg_limits_bytes_depth_nodes_and_path_output() {
    assert!(svg(" ".repeat(MAX_SVG_BYTES + 1), 10.0).validate().is_err());
    let deep = format!("<svg>{}<circle r='1'/>{}</svg>", "<g>".repeat(80), "</g>".repeat(80));
    let wide = format!("<svg>{}</svg>", "<circle r='1'/>".repeat(600));
    let path = format!("<svg><path d='M0 0{}'/></svg>", "L1 1L0 0".repeat(1100));
    let many = format!("<svg>{}</svg>", "<circle r='1'/>".repeat(60));
    assert!(svg(deep, 10.0).validate().unwrap_err().to_string().contains("deep"));
    assert!(svg(wide, 10.0).validate().is_err());
    assert!(svg(path, 10.0).validate().unwrap_err().to_string().contains("complex"));
    assert!(svg(many, 10.0).validate().is_ok());
    let many_paths = format!("<svg>{}</svg>", "<rect width='4' height='4' rx='1'/>".repeat(500));
    assert!(svg(many_paths, 10.0).validate().unwrap_err().to_string().contains("output path commands"));
}

#[test]
fn svg_must_fit_the_shared_mesh_budget_at_the_requested_width() {
    let marker = svg(r#"<svg><path d="M0 0 L1 0" stroke="black" stroke-width="300"/></svg>"#, 10.0);
    assert!(marker.validate_for_width(1.0).is_ok());
    assert!(marker.validate_for_width(0.0).is_ok(), "zero stroke width intentionally suppresses paint");
    assert!(marker.validate_for_width(1000.0).unwrap_err().to_string().contains("render complexity"));
    assert!(CountMarker::default().validate_for_width(f64::NAN).is_err());
    let curves = "C0 100 100 100 100 0 C100 -100 0 -100 0 0".repeat(440);
    let too_complex = svg(format!("<svg><path d='M0 0 {curves}'/></svg>"), 10.0);
    assert!(too_complex.validate().unwrap_err().to_string().contains("render complexity"));
}

#[test]
fn mesh_batches_keep_fill_and_outline_in_order_without_sharing_vertices() {
    let art = svg(r#"<svg>
      <path d="M0 0H10V10H0Z" stroke="black" data-kpdf-fill="optional"/>
      <circle r="2" cx="5" cy="5" stroke="black"/>
    </svg>"#, 10.0).compile().unwrap();
    let mesh = art.tessellate(1.0).unwrap();
    let roles: Vec<_> = mesh.batches.iter().map(|batch| batch.paint).collect();
    assert_eq!(roles, [CountPaint::Fill(CountFillRole::Optional), CountPaint::Stroke, CountPaint::Fill(CountFillRole::Fallback), CountPaint::Stroke]);
    let mut seen = std::collections::BTreeSet::new();
    let mut end = 0;
    for batch in mesh.batches {
        assert_eq!(batch.indices.start, end);
        end = batch.indices.end;
        let vertices: std::collections::BTreeSet<_> = mesh.indices[batch.indices].iter().copied().collect();
        assert!(seen.is_disjoint(&vertices));
        seen.extend(vertices);
    }
    assert_eq!(end, mesh.indices.len());
    assert!(svg(r#"<svg><path d="M0 0L2 1L4 0" stroke="black" data-kpdf-fill="optional"/></svg>"#, 10.0).validate().is_err());
}

#[test]
fn source_symbol_combines_relative_geometry_without_mutating_the_originals() {
    let p = Pt::new;
    let ring = |x, y, d| vec![p(x, y), p(x + d, y), p(x + d, y + d), p(x, y + d)];
    let mut area = Markup::new(3, MarkupKind::Area, Geometry::Polygon {
        pts: ring(100.0, 200.0, 40.0), holes: vec![ring(110.0, 210.0, 10.0)],
    });
    area.style.width = 2.0;
    area.style.fill = Some([0.0, 1.0, 0.0]);
    area.meta.label = "Not geometry".into();
    let mut line = Markup::new(3, MarkupKind::Polylength, Geometry::Polyline { pts: vec![p(200.0, 202.0), p(200.0, 208.0)] });
    line.style.width = 6.0;
    let source = [area, line];
    let original = source.clone();
    let marker = CountMarker::from_markups(&source).unwrap();
    assert_eq!(source, original);
    let CountSymbol::Svg { svg } = &marker.symbol else { panic!("expected reusable SVG source") };
    assert!(!svg.contains("Not geometry"));
    assert_eq!(marker.size_pt, 10.0);
    let art = marker.compile().unwrap();
    assert_eq!(art.nominal_bounds, Rect::from_corners(p(-5.0, -2.0), p(5.0, 2.0)));
    assert_eq!(art.paths[0].fill, Some(CountFillRule::EvenOdd));
    assert_eq!(art.paths[0].fill_role, CountFillRole::Optional);
    assert!(art.paths[1].fill.is_none());
    approx(art.paths[0].stroke.unwrap().width_factor, 1.0);
    approx(art.paths[1].stroke.unwrap().width_factor, 3.0);
    let CountCommand::MoveTo(start) = art.paths[1].commands[0] else { panic!("line start missing") };
    approx(start.x, 5.0);
    approx(start.y, -1.8);
    let mesh = art.tessellate(1.0).unwrap();
    let triangles = &mesh.indices[mesh.batches[0].indices.clone()];
    let filled_area: f64 = triangles.chunks_exact(3).map(|tri| {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| mesh.vertices[i as usize]);
        (b - a).cross(c - a).abs() / 2.0
    }).sum();
    approx(filled_area, 15.0); // 4 × 4 less the 1 × 1 cutout.
}

#[test]
fn source_symbol_retains_curve_controls_oriented_ovals_and_pen_subpaths() {
    let p = Pt::new;
    let curve = Markup::new(0, MarkupKind::Polylength, Geometry::CurvedPath {
        anchors: vec![p(0.0, 0.0), p(20.0, 5.0)], controls: vec![Some(p(2.0, 12.0))],
    });
    let region = Markup::new(0, MarkupKind::Area, Geometry::polygon_with_controls(
        vec![p(25.0, 0.0), p(35.0, 0.0)], vec![None, Some(p(30.0, 10.0))], vec![], vec![],
    ));
    let oval = Markup::new(0, MarkupKind::Ellipse, Geometry::Polygon {
        pts: vec![p(50.0, 0.0), p(50.0, 10.0), p(30.0, 10.0), p(30.0, 0.0)], holes: vec![],
    });
    let pen = Markup::new(0, MarkupKind::Pen, Geometry::Ink { strokes: vec![vec![p(5.0, -4.0), p(7.0, -3.0)], vec![p(3.0, -5.0)]] });
    let marker = CountMarker::from_markups(&[curve, region, oval, pen]).unwrap().compile().unwrap();
    let [curve, region, oval, pen] = marker.paths.as_slice() else { panic!("lost source paths") };
    assert!(matches!(curve.commands[1], CountCommand::CubicTo(..)));
    assert!(matches!(region.commands.as_slice(), [CountCommand::MoveTo(_), CountCommand::LineTo(_), CountCommand::CubicTo(..), CountCommand::Close]));
    assert_eq!(oval.commands.iter().filter(|cmd| matches!(cmd, CountCommand::CubicTo(..))).count(), 4);
    assert!(pen.fill.is_none());
    assert!(matches!(pen.commands.as_slice(), [CountCommand::MoveTo(_), CountCommand::LineTo(_), CountCommand::MoveTo(p), CountCommand::LineTo(q)] if p == q));
}

#[test]
fn source_symbol_rejects_unusable_geometry_or_mixed_pages() {
    let p = Pt::new;
    let valid = Markup::new(0, MarkupKind::Line, Geometry::Line { a: p(0.0, 0.0), b: p(10.0, 2.0) });
    let wrong_kind = Markup::new(0, MarkupKind::Text, valid.geometry.clone());
    let text_error = CountMarker::from_markups(&[valid.clone(), wrong_kind.clone()]).unwrap_err();
    assert!(text_error.to_string().contains("Text"));
    assert!(!CountMarker::supports_markup(&wrong_kind));
    assert!(CountMarker::supports_markup(&valid));
    assert!(CountMarker::from_markups(&[]).is_err());
    let mut wrong_page = valid.clone();
    wrong_page.page = 1;
    assert!(CountMarker::from_markups(&[valid, wrong_page]).is_err());
    let bad = Markup::new(0, MarkupKind::Line, Geometry::Line { a: p(f64::NAN, 0.0), b: p(10.0, 2.0) });
    assert!(CountMarker::from_markups(&[bad]).is_err());
    let huge = Markup::new(0, MarkupKind::Polylength, Geometry::Polyline { pts: vec![p(0.0, 0.0); 2050] });
    assert!(CountMarker::from_markups(&[huge]).unwrap_err().to_string().contains("too complex"));
}

#[test]
fn style_serde_preserves_legacy_absence_clear_and_tagged_symbols() {
    let mut style_json = serde_json::to_value(Style::default()).unwrap();
    assert_eq!(style_json["count_marker"], json!(null));
    style_json.as_object_mut().unwrap().remove("count_marker");
    assert!(serde_json::from_value::<Style>(style_json).unwrap().count_marker.is_none());
    assert_eq!(serde_json::to_value(CountMarker::default()).unwrap(), json!({"size_pt": 10.0, "symbol": {"kind": "plus"}}));
    let custom = svg(r#"<svg><circle r="10"/></svg>"#, 17.0);
    let json = serde_json::to_value(&custom).unwrap();
    assert_eq!(json["symbol"]["kind"], "svg");
    assert_eq!(serde_json::from_value::<CountMarker>(json).unwrap(), custom);
}

#[test]
fn store_picks_explicit_extent_but_prefers_centres_and_preserves_legacy() {
    let point = Pt::new(50.0, 50.0);
    let near_edge = Pt::new(58.0, 50.0);
    let points = |p| Geometry::Points { pts: vec![p] };
    let mut explicit = Markup::new(0, MarkupKind::Count, points(point));
    explicit.style.count_marker = Some(CountMarker { size_pt: 20.0, symbol: CountSymbol::Circle });
    let legacy = Markup::new(0, MarkupKind::Count, points(near_edge));
    let scales = ScaleStore::default();
    let (explicit_id, legacy_id) = (explicit.id, legacy.id);
    let mut store = MarkupStore::bulk([explicit, legacy], &scales);
    let vertex = Hit::Vertex { ring: 0, index: 0 };
    assert_eq!(store.pick(0, near_edge, 1.0), Some((legacy_id, vertex)));
    assert_eq!(store.measured(explicit_id).unwrap().result.as_ref().unwrap().count, Some(1));
    store.remove(legacy_id);
    assert_eq!(store.pick(0, near_edge, 1.0), Some((explicit_id, vertex)));
    assert_eq!(store.in_rect(0, Rect::from_corners(near_edge, near_edge)).count(), 1);
    let bad_svg = svg("<svg><filter/></svg>", 20.0);
    store.update(explicit_id, &scales, |m| m.style.count_marker = Some(bad_svg));
    assert!(store.compiled_count_marker(explicit_id).is_none());
    assert_eq!(store.pick(0, near_edge, 1.0), None);
    assert_eq!(store.pick(0, point, 1.0), Some((explicit_id, vertex)));
}
