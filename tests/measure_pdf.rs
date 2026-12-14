//! Measurement markups written by `pdf-io` open in pdfium as the annotations
//! they claim to be, and draw from their appearance streams where they are.
//! Includes transparent gradients and independent count-symbol fills on cropped, rotated pages.
//!
//! PATH: tests/measure_pdf.rs
//! CONSUMED BY: Cargo's PDFium integration tests.

use markup_model::count::{CountMarker, CountSymbol};
use markup_model::{Geometry, Markup, MarkupKind, Pt, Rect, Scale, ScaleId, ScaleStore};
use pdf_content::fixtures::blank_page_pdf;
use pdfium_render::prelude::*;

const WIDTH: u16 = 1191;
const HEIGHT: u16 = 842;

fn written() -> (Vec<u8>, Vec<Markup>) {
    let mut scales = ScaleStore::default();
    let scale = Scale::from_ratio(ScaleId::new(), 100.0).unwrap();
    let id = scale.id;
    scales.set_scale(scale);
    scales.set_page_scale(0, Rect::from_corners(Pt::new(0.0, 0.0), Pt::new(f64::from(WIDTH), f64::from(HEIGHT))), id);

    let mut area = Markup::new(
        0,
        MarkupKind::Area,
        Geometry::Polygon {
            pts: vec![Pt::new(100.0, 100.0), Pt::new(500.0, 100.0), Pt::new(500.0, 400.0), Pt::new(100.0, 400.0)],
            holes: vec![vec![Pt::new(200.0, 200.0), Pt::new(260.0, 200.0), Pt::new(260.0, 260.0)]],
        },
    );
    area.style.fill = Some([0.2, 0.6, 0.9]);
    area.style.opacity = 0.5;
    let mut length = Markup::new(0, MarkupKind::Length, Geometry::Line { a: Pt::new(100.0, 600.0), b: Pt::new(700.0, 600.0) });
    length.style.width = 4.0;
    let polylength = Markup::new(0, MarkupKind::Polylength, Geometry::Polyline { pts: vec![Pt::new(800.0, 100.0), Pt::new(1000.0, 100.0), Pt::new(1000.0, 300.0)] });
    let mut mixed = Markup::new(0, MarkupKind::Polylength, Geometry::CurvedPath {
        anchors: vec![Pt::new(800.0, 500.0), Pt::new(900.0, 500.0), Pt::new(1100.0, 500.0)],
        controls: vec![None, Some(Pt::new(1000.0, 700.0))],
    });
    mixed.style.width = 5.0;
    let mut curved_area = Markup::new(0, MarkupKind::Area, Geometry::CurvedPolygon {
        pts: vec![Pt::new(520.0, 350.0), Pt::new(520.0, 120.0), Pt::new(750.0, 120.0), Pt::new(750.0, 350.0)],
        controls: vec![None, None, None, Some(Pt::new(635.0, 510.0))],
        holes: vec![vec![Pt::new(600.0, 230.0), Pt::new(600.0, 180.0), Pt::new(670.0, 180.0), Pt::new(670.0, 230.0)]],
        hole_controls: vec![vec![None, None, None, Some(Pt::new(635.0, 290.0))]],
    });
    curved_area.style.fill = Some([0.2, 0.6, 0.9]);
    let markups = vec![area, length, polylength, mixed, curved_area];
    let refs: Vec<&Markup> = markups.iter().collect();
    (pdf_io::append(blank_page_pdf(i64::from(WIDTH), i64::from(HEIGHT)), &scales, &pdf_io::write::Changes { viewport_pages: &[0], markups: &refs, ..Default::default() }, 0).unwrap(), markups)
}

/// The page drawn a pixel a point, and a function giving the RGB at a point
/// in user space.
fn render(page: &PdfPage, annotations: bool) -> impl Fn(f64, f64) -> [u8; 3] {
    let config = PdfRenderConfig::new().set_target_width(i32::from(WIDTH)).render_annotations(annotations);
    let bitmap = page.render_with_config(&config).unwrap();
    let (w, rgba) = (bitmap.width() as usize, bitmap.as_rgba_bytes());
    move |x, y| {
        let at = ((f64::from(HEIGHT) - y) as usize * w + x as usize) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2]]
    }
}

#[test]
fn gradients_preserve_stops_and_render_transparency_over_the_page() {
    use markup_model::markup::{Gradient, ColourStop};
    let pdfium = kinetic_pdf::worker::bind().unwrap();
    for radial in [false, true] {
        let mut m = Markup::new(0, MarkupKind::Box, Geometry::Polygon {
            pts: Rect::from_corners(Pt::new(100.0, 100.0), Pt::new(500.0, 500.0)).corners().to_vec(), holes: Vec::new(),
        });
        m.style.fill = Some([1.0, 0.0, 0.0]);
        m.style.gradient = Some(Gradient { radial, angle: 0.0, centre: [0.5, 0.5], stops: vec![
            ColourStop { at: 0.0, colour: [1.0, 0.0, 0.0], opacity: 1.0 },
            ColourStop { at: 0.5, colour: [0.0, 0.0, 1.0], opacity: 1.0 },
            ColourStop { at: 1.0, colour: [0.0, 0.0, 1.0], opacity: 0.0 },
        ] });
        let bytes = pdf_io::append(blank_page_pdf(WIDTH.into(), HEIGHT.into()), &ScaleStore::default(),
            &pdf_io::write::Changes { markups: &[&m], ..Default::default() }, 0).unwrap();
        let reopened = pdf_io::read(&pdf_content::lopdf::Document::load_mem(&bytes).unwrap());
        assert_eq!(reopened.markups[0].style.gradient, m.style.gradient);
        let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let page = doc.pages().get(0).unwrap();
        let pixel = render(&page, true);
        let (start, middle, end) = if radial { (pixel(300.0, 300.0), pixel(441.0, 300.0), pixel(495.0, 495.0)) }
            else { (pixel(105.0, 300.0), pixel(300.0, 300.0), pixel(495.0, 300.0)) };
        assert!(start[0] > 220 && start[2] < 30, "start {start:?}");
        assert!(middle[2] > 220 && middle[0] < 30, "middle {middle:?}");
        assert!(end.iter().all(|&c| c > 220), "end {end:?}");
    }
}

#[test]
fn pdfium_opens_the_markups_as_measurement_annotations_and_draws_them() {
    let (bytes, markups) = written();
    let pdfium = kinetic_pdf::worker::bind().unwrap();
    let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let page = doc.pages().get(0).unwrap();

    let annotations: Vec<_> = page.annotations().iter().collect();
    let types: Vec<_> = annotations.iter().map(|a| a.annotation_type()).collect();
    assert_eq!(types, [PdfPageAnnotationType::Polygon, PdfPageAnnotationType::Line, PdfPageAnnotationType::Polyline, PdfPageAnnotationType::Polyline, PdfPageAnnotationType::Polygon]);
    let names: Vec<_> = annotations.iter().map(|a| a.name()).collect();
    let ids: Vec<_> = markups.iter().map(|m| Some(m.id.to_nm())).collect();
    assert_eq!(names, ids);

    let plain = render(&page, false);
    let drawn = render(&page, true);
    let bluish = |[r, _, b]: [u8; 3]| i32::from(b) - i32::from(r) > 40;
    let white = |[r, g, b]: [u8; 3]| r > 240 && g > 240 && b > 240;
    assert!(white(plain(150.0, 150.0)), "without annotations the page is blank there");
    assert!(bluish(drawn(150.0, 150.0)), "the area's fill: {:?}", drawn(150.0, 150.0));
    assert!(white(drawn(250.0, 210.0)), "the cutout isn't filled: {:?}", drawn(250.0, 210.0));
    assert!(bluish(drawn(635.0, 408.0)), "the outer bend is filled beyond its closing chord");
    assert!(white(drawn(635.0, 246.0)), "the curved part of the hole is unfilled");
    assert!(bluish(drawn(635.0, 285.0)), "the hole does not extend to its control point");
    assert!(!white(drawn(850.0, 500.0)), "straight leg of the mixed run");
    assert!(!white(drawn(1000.0, 600.0)), "quadratic midpoint is painted");
    assert!(white(drawn(1000.0, 500.0)), "no chord across the curved leg");
    let [r, g, b] = drawn(200.0, 600.0);
    assert!(r > 150 && g < 100 && b < 100, "the length's red stroke: {:?}", [r, g, b]);
}

#[test]
fn a_large_count_svg_draws_its_thick_outline_and_hole_on_a_cropped_rotated_page() {
    use pdf_content::lopdf::{Document, Object};

    let mut base = Document::load_mem(&blank_page_pdf(500, 450)).unwrap();
    let page = base.get_pages()[&1];
    let page = base.get_dictionary_mut(page).unwrap();
    page.set("CropBox", [40, 30, 460, 410].into_iter().map(Object::Integer).collect::<Vec<_>>());
    page.set("Rotate", 90);
    let mut bytes = Vec::new();
    base.save_to(&mut bytes).unwrap();

    let mut count = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![Pt::new(230.0, 190.0)] });
    count.style.stroke = [0.0, 0.0, 1.0];
    count.style.opacity = 0.5;
    count.style.width = 24.0;
    count.style.count_marker = Some(CountMarker {
        size_pt: 120.0,
        symbol: CountSymbol::Svg {
            svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 60"><path fill-rule="evenodd" stroke="black" stroke-width="10" d="M0 0H100V60H0Z M30 15H70V45H30Z"/></svg>"#.into(),
        },
    });
    let pdfium = kinetic_pdf::worker::bind().unwrap();
    for fill in [None, Some([1.0, 0.0, 0.0])] {
        count.style.fill = fill;
        count.style.fill_opacity = 0.25;
        let saved = pdf_io::append(bytes.clone(), &ScaleStore::default(), &pdf_io::write::Changes { markups: &[&count], ..Default::default() }, 0).unwrap();
        let doc = pdfium.load_pdf_from_byte_slice(&saved, None).unwrap();
        let page = doc.pages().get(0).unwrap();
        assert_eq!((page.width().value, page.height().value), (380.0, 420.0));
        let config = PdfRenderConfig::new().set_target_width(760).render_annotations(true);
        let bitmap = page.render_with_config(&config).unwrap();
        let (w, rgba) = (bitmap.width() as usize, bitmap.as_rgba_bytes());
        let sample = |x, y| {
            let (x, y) = page.points_to_pixels(PdfPoints::new(x), PdfPoints::new(y), &config).unwrap();
            let at = (y as usize * w + x as usize) * 4;
            [rgba[at], rgba[at + 1], rgba[at + 2]]
        };
        let pale_blue = |[r, g, b]: [u8; 3]| (110..145).contains(&r) && (110..145).contains(&g) && b > 245;
        let white = |rgb: [u8; 3]| rgb.into_iter().all(|c| c > 245);
        let interior = sample(270.0, 190.0);
        let overlap = sample(285.0, 190.0);
        if fill.is_some() {
            let near = |actual: [u8; 3], expected: [u8; 3]| actual.into_iter().zip(expected).all(|(a, e)| a.abs_diff(e) < 10);
            assert!(near(interior, [255, 191, 191]), "red fill at quarter opacity: {interior:?}");
            assert!(near(overlap, [127, 95, 223]), "blue stroke composites over red fill: {overlap:?}");
        } else {
            assert!(pale_blue(interior), "intrinsic fill inherits blue at half opacity: {interior:?}");
            let [r, g, b] = overlap;
            assert!((50..80).contains(&r) && (50..80).contains(&g) && b > 245, "translucent stroke over intrinsic fill: {overlap:?}");
        }
        assert!(white(sample(230.0, 190.0)), "the even-odd hole stays open: {:?}", sample(230.0, 190.0));
        // The nominal right edge is x=290; its stroke extends to x=302.
        assert!(pale_blue(sample(300.0, 190.0)), "no clipping or change in stroke ink: {:?}", sample(300.0, 190.0));
        assert!(white(sample(305.0, 190.0)), "beyond the stroke: {:?}", sample(305.0, 190.0));
        assert!(white(sample(230.0, 245.0)), "the non-square marker stays page aligned: {:?}", sample(230.0, 245.0));
    }
}

#[test]
fn a_closed_builtin_with_no_stroke_can_still_draw_its_fill() {
    let mut count = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![Pt::new(150.0, 150.0)] });
    count.style.width = 0.0;
    count.style.opacity = 0.0;
    count.style.fill = Some([0.0, 1.0, 0.0]);
    count.style.fill_opacity = 1.0;
    count.style.count_marker = Some(CountMarker { size_pt: 60.0, symbol: CountSymbol::Square });
    let bytes = pdf_io::append(blank_page_pdf(i64::from(WIDTH), i64::from(HEIGHT)), &ScaleStore::default(), &pdf_io::write::Changes { markups: &[&count], ..Default::default() }, 0).unwrap();
    let pdfium = kinetic_pdf::worker::bind().unwrap();
    let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let page = doc.pages().get(0).unwrap();
    let sample = render(&page, true);
    assert_eq!(sample(176.0, 125.0), [0, 255, 0]);
    assert_eq!(sample(182.0, 125.0), [255, 255, 255]);
}
