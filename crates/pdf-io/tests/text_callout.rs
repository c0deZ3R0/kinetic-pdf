//! Text callout regressions - Verify exact leader appearances and persistence.
//!
//! PATH: crates/pdf-io/tests/text_callout.rs
//! CONSUMED BY: Cargo's pdf-io integration tests

use markup_model::geom::quadratic_point;
use markup_model::{Frame, Geometry, Markup, MarkupKind, Pt, Rect, ScaleStore, TextBox};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::{content::Content, Document};
use pdf_io::write::Changes;

#[test]
fn curved_callout_uses_a_tangent_head_tight_world_bounds_and_a_standard_fallback() {
    for curved in [false, true] {
        let frame = Frame { origin: Pt::new(280.0, 160.0), across: Pt::new(0.8, 0.6), up: Pt::new(-0.6, 0.8), width: 100.0, height: 40.0 };
        let corners = frame.corners(frame.width, frame.height);
        let from = frame.to_user(0.0, 20.0);
        let tip = frame.to_user(-100.0, 20.0);
        let control = frame.to_user(-40.0, 220.125_000_1);
        let mut original = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts: corners.clone(), holes: vec![] });
        original.style.width = 1.0;
        let words = original.extras.text.insert(TextBox::plain("", &Default::default(), Default::default()));
        words.callout = Some(tip);
        words.callout_control = curved.then_some(control);

        let bytes = pdf_io::append(blank_page_pdf(612, 792), &ScaleStore::default(), &Changes { markups: &[&original], ..Default::default() }, 0).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
        let annot = doc.get_dictionary(page.get(b"Annots").unwrap().as_array().unwrap()[0].as_reference().unwrap()).unwrap();
        assert_eq!(annot.get(b"IT").unwrap().as_name().unwrap(), b"FreeTextCallout");
        assert_eq!(annot.get(b"LE").unwrap().as_name().unwrap(), b"ClosedArrow");
        assert_eq!(pdf_io::values::numbers(&doc, annot.get(b"CL").unwrap()).unwrap(), [tip.x, tip.y, from.x, from.y]);
        let private = annot.get(b"KPDF").unwrap().as_dict().unwrap();
        let json = pdf_io::values::read_text(&doc, private, b"Text").unwrap();
        assert_eq!(json.contains("callout_control"), curved);
        let read = pdf_io::read(&doc);
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        assert_eq!(read.markups[0].extras.text, original.extras.text);

        let stream = annot.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
        let form = doc.get_object(stream).unwrap().as_stream().unwrap();
        let ops = Content::decode(&form.get_plain_content().unwrap()).unwrap().operations;
        assert_eq!(ops.iter().any(|op| op.operator == "c"), curved);
        if !curved { continue; }

        let cubic = ops.iter().position(|op| op.operator == "c").unwrap();
        let coords = |at: usize, pair: usize| Pt::new(ops[at].operands[pair].as_float().unwrap() as f64, ops[at].operands[pair + 1].as_float().unwrap() as f64);
        let (c1, c2, end) = (coords(cubic, 0), coords(cubic, 2), coords(cubic, 4));
        // Recover the de Casteljau trim parameter from the first elevated control.
        let t = c1.x / (-40.0 * (2.0 / 3.0));
        let (a, c, b) = (Pt::new(0.0, 20.0), Pt::new(-40.0, 220.125_000_1), Pt::new(-100.0, 20.0));
        assert!((0.8..1.0).contains(&t));
        assert!(end.dist(quadratic_point(a, c, b, t)) < 0.01);
        assert!(c2.dist(end + (a + (c - a) * t - end) * (2.0 / 3.0)) < 0.01);
        let (point, left, right) = (coords(cubic + 2, 0), coords(cubic + 3, 0), coords(cubic + 4, 0));
        assert_eq!(point, b);
        assert!((point - left.midpoint(right)).cross(b - c).abs() < 0.2);
        assert!((point - left.midpoint(right)).dot(b - c) > 0.0);

        let bbox = pdf_io::values::numbers(&doc, form.dict.get(b"BBox").unwrap()).unwrap();
        assert_eq!(bbox, pdf_io::values::numbers(&doc, annot.get(b"Rect").unwrap()).unwrap());
        let actual = Rect::from_corners(Pt::new(bbox[0], bbox[1]), Pt::new(bbox[2], bbox[3]));
        let path: Vec<_> = (0..=1000).map(|i| quadratic_point(from, control, tip, t * f64::from(i) / 1000.0)).collect();
        let head = [point, left, right].map(|p| frame.to_user(p.x, p.y));
        let expected = Rect::around(&path).unwrap().expand(0.5).union(Rect::around(&corners).unwrap()).union(Rect::around(&head).unwrap());
        assert!(actual.min.dist(expected.min) < 0.01 && actual.max.dist(expected.max) < 0.01, "{actual:?} != {expected:?}");
        assert!(!actual.contains(control), "a control point is not a curve extremum");
    }
}
