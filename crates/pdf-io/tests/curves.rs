//! Curved PDF markup regressions - Exact paths and rings, standard fallbacks,
//! label placement, and straight compatibility.
//!
//! PATH: crates/pdf-io/tests/curves.rs
//! CONSUMED BY: Cargo's pdf-io integration tests

use markup_model::{Geometry, Markup, MarkupKind, Pt, Scale, ScaleId, ScaleRef, ScaleStore};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::content::Content;
use pdf_content::lopdf::{Dictionary, Document, Object, ObjectId};
use pdf_io::write::Changes;

fn pt(x: f64, y: f64) -> Pt {
    Pt::new(x, y)
}

fn curved(kind: MarkupKind) -> Markup {
    // Deliberately not f32-exact, and with a straight segment after the curve.
    Markup::new(0, kind, Geometry::CurvedPath {
        anchors: vec![pt(20.000_000_001, 30.0), pt(80.0, 30.0), pt(130.0, 35.0)],
        controls: vec![Some(pt(50.0, 120.000_000_001)), None],
    })
}

fn append(markup: &Markup, scales: &ScaleStore) -> Result<Vec<u8>, pdf_io::Error> {
    pdf_io::append(blank_page_pdf(612, 792), scales, &Changes { markups: &[markup], ..Default::default() }, 1_789_653_909_000)
}

fn document(markup: &Markup) -> (Document, ObjectId) {
    let doc = Document::load_mem(&append(markup, &ScaleStore::default()).unwrap()).unwrap();
    let id = annot_id(&doc);
    (doc, id)
}

fn annot_id(doc: &Document) -> ObjectId {
    doc.get_dictionary(doc.get_pages()[&1]).unwrap().get(b"Annots").unwrap().as_array().unwrap()[0].as_reference().unwrap()
}

fn private(doc: &mut Document, id: ObjectId) -> &mut Dictionary {
    doc.get_dictionary_mut(id).unwrap().get_mut(b"KPDF").unwrap().as_dict_mut().unwrap()
}

fn pdf_points(pts: Vec<Pt>) -> Vec<Pt> {
    pts.into_iter().map(|p| pt(f64::from(p.x as f32), f64::from(p.y as f32))).collect()
}

fn fallback(markup: &Markup) -> Geometry {
    Geometry::Polyline { pts: pdf_points(markup.geometry.flattened_path()) }
}

fn appearance_content(doc: &Document, annot: &Dictionary) -> String {
    let stream = annot.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
    String::from_utf8(doc.get_object(stream).unwrap().as_stream().unwrap().get_plain_content().unwrap()).unwrap()
}

fn polygon(kind: MarkupKind) -> Markup {
    let mut markup = Markup::new(0, kind, Geometry::CurvedPolygon {
        pts: vec![pt(30.000_000_001, 30.0), pt(230.0, 30.0), pt(230.0, 230.0), pt(30.0, 230.0)],
        controls: vec![None, None, None, Some(pt(0.0, 130.000_000_001))],
        holes: vec![
            vec![pt(70.0, 70.0), pt(115.0, 70.0), pt(115.0, 115.0), pt(70.0, 115.0)],
            vec![pt(150.0, 150.0), pt(180.0, 150.0), pt(180.0, 180.0), pt(150.0, 180.0)],
        ],
        hole_controls: vec![vec![None, None, None, Some(pt(55.0, 92.500_000_001))], vec![None; 4]],
    });
    markup.style.fill = Some([0.2, 0.4, 0.6]);
    markup
}

fn polygon_samples(markup: &Markup) -> Geometry {
    let (pts, holes) = markup.geometry.flattened_polygon().unwrap();
    Geometry::Polygon { pts: pdf_points(pts), holes: holes.into_iter().map(pdf_points).collect() }
}

#[test]
fn curves_round_trip_exactly_and_publish_standard_polyline_geometry_and_cubic_appearance() {
    for kind in [MarkupKind::Length, MarkupKind::Polylength, MarkupKind::Line] {
        let mut original = curved(kind);
        let mut scales = ScaleStore::default();
        let scale = Scale::from_ratio(ScaleId::new(), 100.0).unwrap();
        original.scale_ref = if kind.is_measurement() { ScaleRef::Override(scale.id) } else { ScaleRef::Page };
        scales.set_scale(scale);
        let mut doc = Document::load_mem(&append(&original, &scales).unwrap()).unwrap();
        let id = annot_id(&doc);
        let annot = doc.get_dictionary(id).unwrap();
        assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), b"PolyLine");
        assert_eq!(annot.has(b"Measure"), kind.is_measurement());
        if kind.is_measurement() {
            assert_eq!(annot.get(b"IT").unwrap().as_name().unwrap(), b"PolyLineDimension");
        } else {
            assert!(!annot.has(b"IT"));
        }
        let Geometry::Polyline { pts } = fallback(&original) else { unreachable!() };
        assert!(pts.len() > 3);
        assert_eq!(pdf_io::values::read_points(&doc, annot.get(b"Vertices").unwrap()).unwrap(), pts);

        let stream = annot.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
        let form = doc.get_object(stream).unwrap().as_stream().unwrap();
        let content = String::from_utf8(form.get_plain_content().unwrap()).unwrap();
        assert!(content.contains("20 30 m 40 90 60 90 80 30 c 130 35 l\nS"), "{content}");
        let rect = pdf_io::values::numbers(&doc, annot.get(b"Rect").unwrap()).unwrap();
        assert!(rect[3] > 75.0, "the /Rect must enclose the curve's peak: {rect:?}");
        assert_eq!(pdf_io::values::numbers(&doc, form.dict.get(b"BBox").unwrap()).unwrap(), rect);

        let result = pdf_io::read(&doc);
        assert!(result.skipped.is_empty(), "{:?}", result.skipped);
        let back = &result.markups[0];
        assert_eq!((back.id, back.kind, back.scale_ref), (original.id, original.kind, original.scale_ref));
        assert_eq!(back.geometry, original.geometry);
        assert!(!back.extras.changed_externally);

        if kind.is_measurement() {
            doc.get_dictionary_mut(id).unwrap().remove(b"KPDF");
            let standard = pdf_io::read(&doc);
            assert!(standard.skipped.is_empty());
            assert_eq!(standard.markups[0].kind, MarkupKind::Polylength);
            assert_eq!(standard.markups[0].geometry, Geometry::Polyline { pts });
        }
    }
}

#[test]
fn missing_or_malformed_private_curves_fall_back_without_reemitting_failed_metadata() {
    let original = curved(MarkupKind::Polylength);
    let (doc, id) = document(&original);
    for change in 0..7 {
        let mut damaged = doc.clone();
        let kpdf = private(&mut damaged, id);
        match change {
            0 => { kpdf.remove(b"PathAnchors"); },
            1 => { kpdf.get_mut(b"PathAnchors").unwrap().as_array_mut().unwrap().pop(); },
            2 => kpdf.get_mut(b"PathAnchors").unwrap().as_array_mut().unwrap()[0] = Object::string_literal("NaN"),
            3 => kpdf.set("PathControls", vec![Object::Null]),
            4 => kpdf.set("PathControls", vec![Object::Null, Object::Null]),
            5 => kpdf.set("PathControls", vec![Object::Array(vec![Object::string_literal("50"), Object::string_literal("1e100")]), Object::Null]),
            6 => kpdf.set("PathControls", vec![Object::Array(vec![Object::string_literal("50")]), Object::Null]),
            _ => unreachable!(),
        }
        let result = pdf_io::read(&damaged);
        assert!(result.skipped.is_empty(), "{change}: {:?}", result.skipped);
        let back = &result.markups[0];
        assert_eq!(back.geometry, fallback(&original), "case {change}");
        assert!(back.extras.changed_externally);
        let (mut resaved, resaved_id) = document(back);
        let kpdf = private(&mut resaved, resaved_id);
        assert!(!kpdf.has(b"PathAnchors") && !kpdf.has(b"PathControls") && !kpdf.has(b"PathVerticesHash"));
    }
}

#[test]
fn external_vertices_edits_win_over_a_stale_private_curve() {
    for kind in [MarkupKind::Length, MarkupKind::Line, MarkupKind::Polylength] {
        let original = curved(kind);
        let (mut doc, id) = document(&original);
        let edited = vec![pt(20.0, 30.0), pt(70.0, 90.0), pt(80.0, 30.0), pt(130.0, 35.0)];
        doc.get_dictionary_mut(id).unwrap().set("Vertices", pdf_io::values::points(&edited));
        let read = pdf_io::read(&doc);
        let back = &read.markups[0];
        assert_eq!(back.geometry, Geometry::Polyline { pts: edited });
        assert!(back.extras.changed_externally);
        let (again, _) = document(back);
        let read_again = pdf_io::read(&again);
        assert_eq!(read_again.markups[0].geometry, back.geometry);
        assert!(!read_again.markups[0].extras.changed_externally);
    }
}

#[test]
fn broken_public_vertices_do_not_restore_private_curves() {
    for kind in [MarkupKind::Line, MarkupKind::Polylength] {
        let (mut doc, id) = document(&curved(kind));
        doc.get_dictionary_mut(id).unwrap().get_mut(b"Vertices").unwrap().as_array_mut().unwrap().push(Object::Integer(0));
        let read = pdf_io::read(&doc);
        if kind == MarkupKind::Line {
            assert_eq!(read.markups[0].geometry, Geometry::Line { a: pt(20.0, 30.0), b: pt(130.0, 35.0) });
            assert!(read.markups[0].extras.changed_externally);
        } else {
            assert!(read.markups.is_empty());
            assert_eq!(read.skipped.len(), 1);
        }
    }
}

#[test]
fn straight_legacy_annotations_keep_their_existing_standard_keys() {
    for kind in [MarkupKind::Length, MarkupKind::Polylength, MarkupKind::Line] {
        let geometry = if kind == MarkupKind::Polylength {
            Geometry::Polyline { pts: vec![pt(20.0, 30.0), pt(80.0, 30.0), pt(130.0, 35.0)] }
        } else {
            Geometry::Line { a: pt(20.0, 30.0), b: pt(80.0, 30.0) }
        };
        let (mut doc, id) = document(&Markup::new(0, kind, geometry.clone()));
        let annot = doc.get_dictionary(id).unwrap();
        assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), if kind == MarkupKind::Polylength { b"PolyLine".as_slice() } else { b"Line" });
        assert_eq!(annot.has(b"Vertices"), kind == MarkupKind::Polylength);
        assert_eq!(annot.has(b"L"), kind != MarkupKind::Polylength);
        let kpdf = private(&mut doc, id);
        assert!(!kpdf.has(b"PathAnchors") && !kpdf.has(b"PathControls") && !kpdf.has(b"PathVerticesHash"));
        let read = pdf_io::read(&doc);
        assert_eq!(read.markups[0].geometry, geometry);
        assert!(!read.markups[0].extras.changed_externally);
    }
}

#[test]
fn curved_polygon_and_holes_round_trip_with_sampled_vertices_and_even_odd_appearance() {
    for kind in [MarkupKind::Area, MarkupKind::Perimeter, MarkupKind::Volume] {
        let original = polygon(kind);
        let (mut doc, id) = document(&original);
        let annot = doc.get_dictionary(id).unwrap();
        assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), b"Polygon");
        assert_eq!(annot.get(b"IT").unwrap().as_name().unwrap(), b"PolygonDimension");
        let Geometry::Polygon { pts, holes } = polygon_samples(&original) else { unreachable!() };
        let vertices = pdf_io::values::read_points(&doc, annot.get(b"Vertices").unwrap()).unwrap();
        assert_eq!(vertices, pts);
        assert!(pts.len() > 4 && pts.first() != pts.last());
        assert!(holes[0].len() > 4 && holes[0].first() != holes[0].last());
        assert_eq!(holes[1].len(), 4);

        let appearance = appearance_content(&doc, annot);
        assert!(appearance.contains("10 163.333 10 96.667 30 30 c h"), "outline's closing curve: {appearance}");
        assert!(appearance.contains("60 100 60 85 70 70 c h"), "hole's closing curve: {appearance}");
        assert!(appearance.contains("150 150 m 180 150 l 180 180 l 150 180 l h"), "straight hole: {appearance}");
        assert_eq!(appearance.matches(" c h").count(), 4, "two curves each for fill and stroke: {appearance}");
        assert!(appearance.contains("rg f*"), "holes are cut out by even-odd fill: {appearance}");

        let result = pdf_io::read(&doc);
        assert!(result.skipped.is_empty(), "{:?}", result.skipped);
        let back = &result.markups[0];
        assert_eq!((back.id, back.kind, &back.geometry), (original.id, kind, &original.geometry));
        assert!(!back.extras.changed_externally);

        doc.get_dictionary_mut(id).unwrap().remove(b"KPDF");
        assert_eq!(pdf_io::read(&doc).markups[0].geometry, Geometry::Polygon { pts, holes: vec![] });
    }
}

#[test]
fn two_anchor_d_and_lens_round_trip_without_a_repeated_closing_point() {
    let anchors = vec![pt(30.0, 80.0), pt(130.0, 80.0)];
    for (first, cubics) in [(None, 1), (Some(pt(80.0, 160.0)), 2)] {
        let markup = Markup::new(0, MarkupKind::Area, Geometry::CurvedPolygon {
            pts: anchors.clone(), controls: vec![first, Some(pt(80.0, 20.0))], holes: vec![], hole_controls: vec![],
        });
        let (mut doc, id) = document(&markup);
        let annot = doc.get_dictionary(id).unwrap();
        let verts = pdf_io::values::read_points(&doc, annot.get(b"Vertices").unwrap()).unwrap();
        assert!(verts.len() >= 3 && verts.first() != verts.last());
        assert!(markup_model::geom::is_simple(&verts));
        assert_eq!(appearance_content(&doc, annot).matches(" c").count(), cubics);
        let read = pdf_io::read(&doc);
        assert_eq!(read.markups[0].geometry, markup.geometry);
        assert!(!read.markups[0].extras.changed_externally);

        let kpdf = private(&mut doc, id);
        kpdf.set("PathControls", vec![Object::Null, Object::Array(vec![Object::string_literal("80"), Object::string_literal("80")])]);
        assert_eq!(pdf_io::read(&doc).markups[0].geometry, Geometry::Polygon { pts: verts, holes: vec![] });
    }

    let straight = Markup::new(0, MarkupKind::Area, Geometry::Polygon { pts: anchors.clone(), holes: vec![] });
    assert!(matches!(append(&straight, &ScaleStore::default()), Err(pdf_io::Error::Invalid(_))));
    let collinear = Markup::new(0, MarkupKind::Area, Geometry::CurvedPolygon {
        pts: anchors, controls: vec![None, Some(pt(190.0, 80.0))], holes: vec![], hole_controls: vec![],
    });
    assert!(matches!(append(&collinear, &ScaleStore::default()), Err(pdf_io::Error::Invalid(_))));
}

#[test]
fn polygon_falls_back_to_legacy_samples_if_private_holes_or_samples_are_edited() {
    let mut original = polygon(MarkupKind::Area);
    let Geometry::CurvedPolygon { controls, .. } = &mut original.geometry else { unreachable!() };
    controls.fill(None);
    let (doc, id) = document(&original);
    assert_eq!(pdf_io::read(&doc).markups[0].geometry, original.geometry, "a curved hole alone is sufficient");

    for change in 0..3 {
        let mut damaged = doc.clone();
        let kpdf = private(&mut damaged, id);
        let mut expected = polygon_samples(&original);
        match change {
            0 => { kpdf.remove(b"PathHoles"); },
            1 => {
                let hole = kpdf.get_mut(b"PathHoles").unwrap().as_array_mut().unwrap()[0].as_dict_mut().unwrap();
                hole.get_mut(b"PathControls").unwrap().as_array_mut().unwrap().pop();
            }
            2 => {
                let edited = vec![pt(70.0, 70.0), pt(115.0, 70.0), pt(115.0, 115.0)];
                kpdf.get_mut(b"Holes").unwrap().as_array_mut().unwrap()[0] = pdf_io::values::points(&edited);
                let Geometry::Polygon { holes, .. } = &mut expected else { unreachable!() };
                holes[0] = edited;
            }
            _ => unreachable!(),
        }
        let read = pdf_io::read(&damaged);
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        let back = &read.markups[0];
        assert_eq!(back.geometry, expected);
        assert!(back.extras.changed_externally);
        let (mut again, again_id) = document(back);
        let kpdf = private(&mut again, again_id);
        assert!(kpdf.has(b"Holes") && !kpdf.has(b"PathHoles") && !kpdf.has(b"PathAnchors"));
        assert_eq!(pdf_io::read(&again).markups[0].geometry, expected);
    }
}

#[test]
fn curved_arrow_uses_terminal_tangent_and_standard_arrow_line_ending() {
    let mut original = Markup::new(0, MarkupKind::Arrow, Geometry::CurvedPath {
        anchors: vec![pt(20.0, 30.0), pt(80.0, 30.0)], controls: vec![Some(pt(80.0, 90.0))],
    });
    original.style.dash = vec![2.0, 3.0];
    let (mut doc, id) = document(&original);
    let annot = doc.get_dictionary(id).unwrap();
    assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), b"PolyLine");
    let endings = annot.get(b"LE").unwrap().as_array().unwrap();
    assert_eq!(endings[0].as_name().unwrap(), b"None");
    assert_eq!(endings[1].as_name().unwrap(), b"OpenArrow");
    assert_eq!(pdf_io::values::read_points(&doc, annot.get(b"L").unwrap()).unwrap(), vec![pt(20.0, 30.0), pt(80.0, 30.0)]);
    let appearance = appearance_content(&doc, annot);
    assert!(appearance.contains("20 30 m 60 70 80 70 80 30 c"), "{appearance}");
    assert!(appearance.contains("[] 0 d\n84 36.928 m 80 30 l 76 36.928 l"), "solid head aligned downwards, not along the horizontal chord: {appearance}");
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!((back.kind, &back.geometry, back.extras.changed_externally), (original.kind, &original.geometry, false));

    private(&mut doc, id).remove(b"PathControls");
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!(back.geometry, fallback(&original));
    let (again, again_id) = document(back);
    let annot = again.get_dictionary(again_id).unwrap();
    assert!(annot.get(b"LE").is_ok());
    assert!(appearance_content(&again, annot).contains("[] 0 d"), "the sampled arrow still has a solid head");
}

#[test]
fn curved_pen_writes_standard_ink_and_falls_back_to_freehand_after_edits() {
    let original = curved(MarkupKind::Pen);
    let (mut doc, id) = document(&original);
    let annot = doc.get_dictionary(id).unwrap();
    assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), b"Ink");
    assert!(!annot.has(b"Vertices") && !annot.has(b"Measure"));
    let ink = annot.get(b"InkList").unwrap().as_array().unwrap();
    assert_eq!(ink.len(), 1);
    let samples = pdf_points(original.geometry.flattened_path());
    assert_eq!(pdf_io::values::read_points(&doc, &ink[0]).unwrap(), samples);
    assert!(appearance_content(&doc, annot).contains("20 30 m 40 90 60 90 80 30 c 130 35 l"));
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!((back.kind, &back.geometry, back.extras.changed_externally), (MarkupKind::Pen, &original.geometry, false));

    let added = vec![pt(10.0, 10.0), pt(15.0, 20.0)];
    doc.get_dictionary_mut(id).unwrap().get_mut(b"InkList").unwrap().as_array_mut().unwrap().push(pdf_io::values::points(&added));
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!(back.geometry, Geometry::Ink { strokes: vec![samples, added] });
    assert!(back.extras.changed_externally);
    let (mut again, again_id) = document(back);
    assert!(!private(&mut again, again_id).has(b"PathAnchors"));
    assert_eq!(pdf_io::read(&again).markups[0].geometry, back.geometry);
}

#[test]
fn straightened_pen_paths_are_saved_as_ordinary_ink() {
    let pts = vec![pt(20.0, 30.0), pt(80.0, 30.0)];
    let markup = Markup::new(0, MarkupKind::Pen, Geometry::Line { a: pts[0], b: pts[1] });
    let (mut doc, id) = document(&markup);
    let annot = doc.get_dictionary(id).unwrap();
    assert_eq!(annot.get(b"Subtype").unwrap().as_name().unwrap(), b"Ink");
    assert!(annot.has(b"InkList") && !annot.has(b"L"));
    assert!(!private(&mut doc, id).has(b"PathAnchors"));
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!(back.geometry, Geometry::Ink { strokes: vec![pts] });
    assert!(!back.extras.changed_externally);
}

#[test]
fn open_path_appearance_labels_use_shared_length_midpoint() {
    let bent = curved(MarkupKind::Polylength);
    let uneven = Markup::new(0, MarkupKind::Polylength, Geometry::Polyline { pts: vec![pt(0.0, 0.0), pt(90.0, 0.0), pt(90.0, 10.0)] });
    assert_eq!(uneven.geometry.path_label_anchor(), Some(pt(50.0, 0.0)));
    for markup in [bent, uneven] {
        let at = markup.geometry.path_label_anchor().unwrap();
        let look = pdf_io::appearance::appearance(&markup, Some("X"));
        let content = Content::decode(&look.content).unwrap();
        let td = content.operations.iter().find(|op| op.operator == "Td").unwrap();
        let actual = |i: usize| f64::from(td.operands[i].as_float().unwrap());
        assert!((actual(0) - (at.x - markup.style.label_size * 0.28)).abs() < 0.001);
        assert!((actual(1) - (at.y + markup.style.width / 2.0 + markup.style.label_size * 0.3)).abs() < 0.001);
    }
}

#[test]
fn invalid_model_paths_are_not_written_as_curves() {
    let mut invalid = curved(MarkupKind::Line);
    let Geometry::CurvedPath { controls, .. } = &mut invalid.geometry else { unreachable!() };
    controls.fill(None);
    assert!(matches!(append(&invalid, &ScaleStore::default()), Err(pdf_io::Error::Invalid(_))));

    let mut invalid = polygon(MarkupKind::Area);
    let Geometry::CurvedPolygon { hole_controls, .. } = &mut invalid.geometry else { unreachable!() };
    hole_controls[0].pop();
    assert!(matches!(append(&invalid, &ScaleStore::default()), Err(pdf_io::Error::Invalid(_))));

    let mut invalid = polygon(MarkupKind::Area);
    let Geometry::CurvedPolygon { controls, hole_controls, .. } = &mut invalid.geometry else { unreachable!() };
    controls.fill(None);
    hole_controls.iter_mut().for_each(|slots| slots.fill(None));
    assert!(matches!(append(&invalid, &ScaleStore::default()), Err(pdf_io::Error::Invalid(_))));
}
