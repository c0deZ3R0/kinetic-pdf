//! Regression tests for count markers in PDF annotations.
//!
//! Checks portable metadata, vector fills, and painted bounds without
//! changing the measured centres or their quantity.
//!
//! PATH: crates/pdf-io/tests/count_symbols.rs
//! CONSUMED BY: pdf-io integration test runner

use markup_model::count::{CountMarker, CountSymbol, MAX_SVG_BYTES};
use markup_model::{quantities, Geometry, Markup, MarkupKind, Pt, Rect, ScaleStore};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::{dictionary, Dictionary, Document, Stream};
use pdf_io::values::{get, numbers, read_points, to_raw};
use pdf_io::write::{Changes, Removal};

const MARKER_KEY: &[u8] = b"CountMarker";
const FIRST: Pt = Pt::new(100.0, 125.0);
const SECOND: Pt = Pt::new(300.0, 175.0);
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10"><path fill-rule="evenodd" d="M0 0H20V10H0Z M5 2H15V8H5Z"/><path d="M2 5C5 1 15 1 18 5" fill="none" stroke="black" stroke-width="2" stroke-linecap="square"/></svg>"#;

fn markup(marker: Option<CountMarker>) -> Markup {
    let mut m = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![FIRST, SECOND] });
    m.style.count_marker = marker;
    m.style.width = 8.0;
    m
}

fn save(m: &Markup) -> Vec<u8> {
    pdf_io::append(blank_page_pdf(400, 500), &ScaleStore::default(), &Changes { markups: &[m], ..Default::default() }, 0).unwrap()
}

fn annotation(doc: &Document) -> &Dictionary {
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let entries = page.get(b"Annots").unwrap().as_array().unwrap();
    assert_eq!(entries.len(), 1);
    doc.get_dictionary(entries[0].as_reference().unwrap()).unwrap()
}

fn bounds(doc: &Document, d: &Dictionary, key: &[u8]) -> Rect {
    let [x1, y1, x2, y2] = numbers(doc, d.get(key).unwrap()).unwrap()[..] else { panic!("invalid bounds") };
    Rect::from_corners(Pt::new(x1, y1), Pt::new(x2, y2))
}

fn appearance<'a>(doc: &'a Document, d: &'a Dictionary) -> &'a Stream {
    get(doc, d.get(b"AP").unwrap().as_dict().unwrap(), b"N").unwrap().as_stream().unwrap()
}

fn count_form<'a>(doc: &'a Document, form: &'a Stream) -> &'a Stream {
    let resources = form.dict.get(b"Resources").unwrap().as_dict().unwrap();
    let forms = resources.get(b"XObject").unwrap().as_dict().unwrap();
    get(doc, forms, b"CountMark").unwrap().as_stream().unwrap()
}

fn paint(doc: &Document, form: &Stream) -> String {
    String::from_utf8(count_form(doc, form).get_plain_content().unwrap()).unwrap()
}

fn assert_contains(outer: Rect, inner: Rect) {
    assert!(outer.contains(inner.min) && outer.contains(inner.max), "{outer:?} doesn't enclose {inner:?}");
}

#[test]
fn builtin_and_custom_counts_round_trip_independently_of_the_centres() {
    let symbols = [CountSymbol::Plus, CountSymbol::X, CountSymbol::Circle, CountSymbol::Square, CountSymbol::Triangle, CountSymbol::Diamond, CountSymbol::Svg { svg: SVG.into() }];
    for symbol in symbols {
        let marker = CountMarker { size_pt: 40.0, symbol };
        let m = markup(Some(marker.clone()));
        let doc = Document::load_mem(&save(&m)).unwrap();
        let annot = annotation(&doc);
        let kpdf = annot.get(b"KPDF").unwrap().as_dict().unwrap();
        let stored = kpdf.get(MARKER_KEY).unwrap().as_dict().unwrap();
        assert_eq!(stored.get(b"V").unwrap().as_i64().unwrap(), 1);
        assert_eq!(stored.get(b"Kind").unwrap().as_name().unwrap(), marker.symbol.name().as_bytes());
        if let CountSymbol::Svg { svg } = &marker.symbol {
            assert_eq!(stored.get(b"SVG").unwrap().as_str().unwrap(), svg.as_bytes());
        }
        assert_eq!(read_points(&doc, annot.get(b"Vertices").unwrap()).unwrap(), [FIRST, SECOND]);
        assert_eq!(read_points(&doc, kpdf.get(b"Points").unwrap()).unwrap(), [FIRST, SECOND]);
        let form = appearance(&doc, annot);
        let parent = String::from_utf8(form.get_plain_content().unwrap()).unwrap();
        assert_eq!(parent.matches("/CountMark Do").count(), 2, "{parent}");
        assert!(parent.contains("1 0 0 1 100 125 cm") && parent.contains("1 0 0 1 300 175 cm"), "{parent}");
        assert!(parent.contains("(2) Tj"), "{parent}");
        let marker_ops = paint(&doc, form);
        match marker.symbol {
            CountSymbol::Plus => assert!(marker_ops.contains("-20 0 m\n20 0 l"), "{marker_ops}"),
            CountSymbol::X => assert_eq!(marker_ops.matches(" l\n").count(), 2, "{marker_ops}"),
            CountSymbol::Circle => assert_eq!(marker_ops.matches(" c\n").count(), 4, "{marker_ops}"),
            CountSymbol::Triangle => assert_eq!(marker_ops.matches(" l\n").count(), 2, "{marker_ops}"),
            CountSymbol::Square | CountSymbol::Diamond => assert_eq!(marker_ops.matches(" l\n").count(), 3, "{marker_ops}"),
            CountSymbol::Svg { .. } => assert!(marker_ops.contains("f*\n") && marker_ops.contains(" c\n") && marker_ops.contains("2 J") && marker_ops.contains("S\n"), "{marker_ops}"),
        }
        let (page_rect, form_bbox) = (bounds(&doc, annot, b"Rect"), bounds(&doc, &form.dict, b"BBox"));
        assert_eq!(page_rect, form_bbox);
        let compiled = marker.compile().unwrap();
        assert_contains(page_rect, compiled.bounds_at(FIRST, m.style.width));
        assert_contains(page_rect, compiled.bounds_at(SECOND, m.style.width));

        let read = pdf_io::read(&doc);
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        let back = &read.markups[0];
        assert_eq!(back.style.count_marker, Some(marker));
        assert_eq!(back.geometry, m.geometry);
        assert_eq!(quantities(back, None).unwrap().count, Some(2));
        assert!(!back.extras.raw_kpdf.contains_key(MARKER_KEY));
    }
}

#[test]
fn each_closed_builtin_can_round_trip_as_a_fill_only_symbol() {
    for symbol in [CountSymbol::Circle, CountSymbol::Square, CountSymbol::Triangle, CountSymbol::Diamond] {
        let marker = CountMarker { size_pt: 120.0, symbol };
        let mut m = markup(Some(marker.clone()));
        let doc = Document::load_mem(&save(&m)).unwrap();
        let default_ops = paint(&doc, appearance(&doc, annotation(&doc)));
        assert!(default_ops.contains("S\n") && !default_ops.contains("f\n"), "{default_ops}");

        m.style.width = 0.0;
        m.style.fill = Some([0.0, 0.5, 0.25]);
        m.style.fill_opacity = 0.25;
        let doc = Document::load_mem(&save(&m)).unwrap();
        let annot = annotation(&doc);
        let form = appearance(&doc, annot);
        let ops = paint(&doc, form);
        assert!(ops.contains("q /GSfill gs\n") && ops.contains("f\n") && !ops.contains("S\n"), "{ops}");
        assert_eq!(numbers(&doc, annot.get(b"IC").unwrap()).unwrap(), [0.0, 0.5, 0.25]);
        let compiled = marker.compile_for_width(0.0).unwrap();
        assert_contains(bounds(&doc, &count_form(&doc, form).dict, b"BBox"), compiled.bounds(0.0));
        assert_contains(bounds(&doc, annot, b"Rect"), compiled.bounds_at(FIRST, 0.0));
        let back = pdf_io::read(&doc);
        assert_eq!(back.markups[0].style.count_marker, Some(marker));
        assert_eq!(back.markups[0].style.fill, m.style.fill);
        assert_eq!(back.markups[0].style.fill_opacity, m.style.fill_opacity);
        assert_eq!(back.markups[0].style.width, 0.0);
        assert_eq!(back.markups[0].geometry, m.geometry);
    }
}

#[test]
fn optional_and_intrinsic_svg_fills_use_their_roles_and_round_trip_override_ink() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10"><path d="M0 0H8V10H0Z" data-kpdf-fill="optional" stroke="black"/><path d="M12 0H20V10H12Z" stroke="black"/></svg>"#;
    let marker = CountMarker { size_pt: 30.0, symbol: CountSymbol::Svg { svg: svg.into() } };
    let mut m = markup(Some(marker.clone()));
    m.style.stroke = [0.0, 0.0, 1.0];
    m.style.opacity = 0.5;
    let doc = Document::load_mem(&save(&m)).unwrap();
    let fallback = paint(&doc, appearance(&doc, annotation(&doc)));
    assert_eq!(fallback.matches("f\n").count(), 1, "{fallback}");
    assert!(!fallback.contains("/GSfill"), "{fallback}");

    m.style.fill = Some([1.0, 0.0, 0.0]);
    m.style.fill_opacity = 0.25;
    let doc = Document::load_mem(&save(&m)).unwrap();
    let form = appearance(&doc, annotation(&doc));
    let outer = String::from_utf8(form.get_plain_content().unwrap()).unwrap();
    assert!(outer.contains("0 0 1 RG") && outer.contains("1 0 0 rg"), "{outer}");
    let ops = paint(&doc, form);
    assert_eq!(ops.matches("q /GSfill gs\n").count(), 2, "{ops}");
    assert_eq!(ops.matches("f\nQ\n").count(), 2, "{ops}");
    assert_eq!(ops.matches("S\n").count(), 2, "{ops}");
    let marker_form = count_form(&doc, form);
    let states = marker_form.dict.get(b"Resources").unwrap().as_dict().unwrap().get(b"ExtGState").unwrap().as_dict().unwrap();
    let fill_state = get(&doc, states, b"GSfill").unwrap().as_dict().unwrap();
    assert_eq!(pdf_io::values::number(&doc, fill_state, b"ca"), Some(0.25));
    assert!(!fill_state.has(b"CA"));
    let back = &pdf_io::read(&doc).markups[0];
    assert_eq!(back.style.count_marker, Some(marker));
    assert_eq!((back.style.stroke, back.style.opacity), (m.style.stroke, m.style.opacity));
    assert_eq!((back.style.fill, back.style.fill_opacity), (m.style.fill, m.style.fill_opacity));

    // Clip capture uses the inline appearance, not the saved form resource.
    let inline = pdf_io::appearance::appearance(&m, None);
    let inline_ops = String::from_utf8(inline.content).unwrap();
    assert_eq!(inline_ops.matches("q /GSfill gs\n").count(), 4, "{inline_ops}");
    assert!(!inline_ops.contains("/CountMark"), "{inline_ops}");
    let states = inline.resources.get(b"ExtGState").unwrap().as_dict().unwrap();
    let fill_state = get(&doc, states, b"GSfill").unwrap().as_dict().unwrap();
    assert_eq!(pdf_io::values::number(&doc, fill_state, b"ca"), Some(0.25));
}

#[test]
fn explicit_zero_width_keeps_svg_fill_but_does_not_draw_pdf_hairlines() {
    let mut m = markup(Some(CountMarker { size_pt: 20.0, symbol: CountSymbol::Svg { svg: SVG.into() } }));
    m.style.width = 0.0;
    let doc = Document::load_mem(&save(&m)).unwrap();
    let ops = paint(&doc, appearance(&doc, annotation(&doc)));
    assert!(ops.contains("f*\n"), "{ops}");
    assert!(!ops.contains(" c\n") && !ops.contains("S\n") && !ops.contains(" w "), "{ops}");

    m.style.count_marker = Some(CountMarker::default());
    let doc = Document::load_mem(&save(&m)).unwrap();
    assert!(paint(&doc, appearance(&doc, annotation(&doc))).is_empty());
}

#[test]
fn legacy_cross_extents_and_quantity_label_fit_the_appearance() {
    let mut m = markup(None);
    m.style.dash = vec![6.0, 3.0];
    m.style.label_size = 80.0;
    let doc = Document::load_mem(&save(&m)).unwrap();
    let annot = annotation(&doc);
    let kpdf = annot.get(b"KPDF").unwrap().as_dict().unwrap();
    assert!(!kpdf.has(MARKER_KEY));
    let form = appearance(&doc, annot);
    let stream = String::from_utf8(form.get_plain_content().unwrap()).unwrap();
    assert!(stream.contains("[6 3] 0 d") && stream.contains("88 125 m 112 125 l"), "{stream}");
    assert!(stream.contains("300 163 m 300 187 l"), "{stream}");
    let bbox = bounds(&doc, &form.dict, b"BBox");
    assert_eq!(bbox, bounds(&doc, annot, b"Rect"));
    assert_contains(bbox, Rect::from_corners(Pt::new(84.0, 109.0), Pt::new(316.0, 191.0)));
    assert!(bbox.max.y >= 200.0, "room for the large quantity label: {bbox:?}");
    assert!(pdf_io::read(&doc).markups[0].style.count_marker.is_none());
}

#[test]
fn unrecognized_or_invalid_marker_makes_a_legacy_appearance_without_losing_small_raw_metadata() {
    for (version, svg) in [(2, SVG), (1, "<svg><script>anything()</script></svg>")] {
        let mut source = markup(None);
        let unknown = dictionary! {
            "V" => version, "Kind" => pdf_io::values::name("svg"), "SizePt" => 34,
            "SVG" => pdf_io::values::text(svg), "FutureFlag" => true,
        };
        let raw = to_raw(&unknown.into());
        source.extras.raw_kpdf.insert(MARKER_KEY.to_vec(), raw.clone());
        let bytes = save(&source);
        let mut read = pdf_io::read(&Document::load_mem(&bytes).unwrap());
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        let m = &mut read.markups[0];
        assert!(m.style.count_marker.is_none());
        assert_eq!(m.extras.raw_kpdf.get(MARKER_KEY), Some(&raw));

        m.meta.name = "revised".into();
        let gone = Removal { page: 0, nm: m.id.to_nm() };
        let revised = pdf_io::append(bytes, &ScaleStore::default(), &Changes { markups: &[m], removed: &[gone], ..Default::default() }, 1).unwrap();
        let revised = Document::load_mem(&revised).unwrap();
        let saved_back = &pdf_io::read(&revised).markups[0];
        assert_eq!(saved_back.meta.name, "revised");
        assert!(saved_back.style.count_marker.is_none());
        assert_eq!(saved_back.extras.raw_kpdf.get(MARKER_KEY), Some(&raw));
        let stream = String::from_utf8(appearance(&revised, annotation(&revised)).get_plain_content().unwrap()).unwrap();
        assert!(stream.contains("88 125 m 112 125 l") && !stream.contains("/CountMark"), "{stream}");
    }
}

#[test]
fn reader_and_writer_use_the_same_width_validation_as_the_model() {
    let marker = CountMarker::default();
    assert!(marker.validate().is_ok());
    assert!(marker.validate_for_width(1001.0).is_err());
    let mut m = markup(Some(marker));
    m.style.width = 1001.0;
    let doc = Document::load_mem(&save(&m)).unwrap();
    let annot = annotation(&doc);
    assert!(!annot.get(b"KPDF").unwrap().as_dict().unwrap().has(MARKER_KEY));
    let form = appearance(&doc, annot);
    assert!(!form.dict.get(b"Resources").unwrap().as_dict().unwrap().has(b"XObject"));

    // A valid marker from an older (or external) writer still falls back when
    // the saved width isn't renderable; a later version can recover its data.
    let marker = dictionary! { "V" => 1, "Kind" => pdf_io::values::name("plus"), "SizePt" => 10 };
    let raw = to_raw(&marker.into());
    m.style.count_marker = None;
    m.extras.raw_kpdf.insert(MARKER_KEY.to_vec(), raw.clone());
    let back = pdf_io::read(&Document::load_mem(&save(&m)).unwrap());
    assert!(back.skipped.is_empty());
    assert!(back.markups[0].style.count_marker.is_none());
    assert_eq!(back.markups[0].extras.raw_kpdf.get(MARKER_KEY), Some(&raw));
    assert_eq!(quantities(&back.markups[0], None).unwrap().count, Some(2));
}

#[test]
fn oversized_inline_svg_is_not_compiled_or_copied_as_raw_metadata() {
    let mut source = markup(None);
    let marker = dictionary! {
        "V" => 1, "Kind" => pdf_io::values::name("svg"), "SizePt" => 34,
        "SVG" => pdf_io::values::text(&" ".repeat(2 * MAX_SVG_BYTES)),
    };
    source.extras.raw_kpdf.insert(MARKER_KEY.to_vec(), to_raw(&marker.into()));
    let back = pdf_io::read(&Document::load_mem(&save(&source)).unwrap());
    assert!(back.skipped.is_empty());
    assert!(back.markups[0].style.count_marker.is_none());
    assert!(!back.markups[0].extras.raw_kpdf.contains_key(MARKER_KEY));
    assert!(matches!(back.markups[0].geometry, Geometry::Points { .. }));
}
