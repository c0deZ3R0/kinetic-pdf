//! Assistant raster integration tests against the bundled PDFium.
//!
//! PATH: tests/assistant_render.rs
//! CONSUMED BY: cargo test

mod common;

use std::{io::Cursor, sync::{Arc, atomic::AtomicBool}};

use kinetic_pdf::{annots, worker};
use kinetic_pdf::domain::{AnnotKey, Changes, NewHighlight, PageGeometry, PdfBox};
use kinetic_pdf::protocol::{AssistantRender, Reply, Request};
use kinetic_pdf::raster::assistant::project;
use pdfium_render::prelude::*;

#[test]
fn pdfium_draws_new_highlights_without_saving() {
    let pdfium = worker::bind().unwrap();
    let bytes = common::build_pdf_cropped(&[90], &[Some([36.0, 30.0, 580.0, 750.0])], &[]);
    let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
    let mut page = doc.pages().get(0).unwrap();
    let before = annots::render_region_in_steps(&page, [720, 544], [0, 0, 720, 544], true, |_| true).unwrap().unwrap().1;
    {
        let mut h = page.annotations_mut().create_highlight_annotation().unwrap();
        h.set_stroke_color(PdfColor::new(255, 0, 0, 255)).unwrap();
        h.attachment_points_mut().create_attachment_point_at_end(PdfQuadPoints::new_from_values(100.0, 500.0, 150.0, 500.0, 100.0, 480.0, 150.0, 480.0)).unwrap();
        h.set_bounds(PdfRect::new_from_values(480.0, 100.0, 500.0, 150.0)).unwrap();
    }
    let after = annots::render_region_in_steps(&page, [720, 544], [0, 0, 720, 544], true, |_| true).unwrap().unwrap().1;
    let pixel = (89 * 720 + 460) * 4;
    assert_eq!(&before[pixel..pixel + 3], &[255; 3]);
    assert!(after[pixel] > 220 && after[pixel + 1] < 100, "pixel after: {:?}", &after[pixel..pixel + 3]);
}

#[test]
fn worker_rasterizes_rotated_cropped_pixels_and_live_highlights() {
    worker::bind().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sheet.pdf");
    let initial = common::build_pdf_cropped(&[90], &[Some([36.0, 30.0, 580.0, 750.0])], &[common::Spec::plain(0, "saved")]);
    let mut pdf = pdf_content::lopdf::Document::load_mem(&initial).unwrap();
    let page = pdf.get_pages()[&1];
    pdf.add_page_contents(page, b"q 1 0 0 rg 100 300 10 20 re f 0 0 1 rg 240 180 20 10 re f Q\n".to_vec()).unwrap();
    let mut source = Vec::new();
    pdf.save_to(&mut source).unwrap();
    std::fs::write(&path, &source).unwrap();
    let (tx, rx, wanted) = common::start_worker();
    wanted.lock().unwrap().moving = true; // No viewport render or background scan supplies geometry.
    tx.send(Request::Open { generation: 1, path: path.clone() }).unwrap();
    let file = loop {
        match common::next_reply(&rx) {
            Reply::Opened { snapshot, .. } => break snapshot.file(),
            Reply::OpenFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    };
    let highlight = NewHighlight { page: 0, quads: vec![PdfBox { left: 150., bottom: 220., right: 190., top: 240. }], color: [0., 1., 0.], comment: "live".into() };
    let render = |id, turns, region, changes, blank| {
        tx.send(Request::AssistantRender(Box::new(AssistantRender {
            id, generation: 1, file, page: 0, turns, blank, region, dpi: Some(72.), changes,
            cancelled: Arc::new(AtomicBool::new(false)),
        }))).unwrap();
        let mut geometry = None;
        loop {
            match common::next_reply(&rx) {
                Reply::Highlights { geometry: notes, .. } => geometry = notes.first().map(|(_, g)| *g),
                Reply::AssistantRendered { id: reply_id, result } => {
                    assert_eq!(id, reply_id);
                    let image = result.unwrap();
                    if blank.is_none() { assert_eq!(geometry, Some(image.plan.geometry)); }
                    let mut png = png::Decoder::new(Cursor::new(image.png)).read_info().unwrap();
                    let mut rgb = vec![0; png.output_buffer_size().unwrap()];
                    let info = png.next_frame(&mut rgb).unwrap();
                    assert_eq!(info.color_type, png::ColorType::Rgb);
                    assert_eq!([info.width, info.height], image.plan.size);
                    let sample = move |point| {
                        let [x, y] = project(image.plan.pdf_to_pixel, point).map(|v| v.floor() as usize);
                        let at = (y * info.width as usize + x) * 3;
                        <[u8; 3]>::try_from(&rgb[at..at + 3]).unwrap()
                    };
                    break sample;
                }
                _ => {}
            }
        }
    };
    let crop = Some([75., 150., 275., 400.]);
    for turns in 0..4 {
        let sample = render(1 + u64::from(turns), turns, crop, Changes { adds: vec![highlight.clone()], ..Default::default() }, None);
        assert_eq!(sample([105., 310.]), [255, 0, 0]);
        assert_eq!(sample([250., 185.]), [0, 0, 255]);
        assert_eq!(sample([170., 230.]), [0, 255, 0]);
        assert_eq!(sample([205., 260.]), [255; 3]);
    }
    let original = render(5, 0, None, Changes::default(), None);
    assert_eq!(original([170., 230.]), [255; 3], "live edit didn't modify the source revision");
    assert!(original([200., 731.])[2] < 200, "saved highlight drawn");
    let removed = render(6, 0, None, Changes { deletes: vec![AnnotKey { page: 0, index: 0 }], ..Default::default() }, None);
    assert_eq!(removed([200., 731.]), [255; 3]);
    let blank = PageGeometry { rotation: 0, bounds: PdfBox { left: 0., bottom: 0., right: 300., top: 400. } };
    let blank = render(7, 3, None, Changes { adds: vec![highlight], ..Default::default() }, Some(blank));
    assert_eq!(blank([105., 310.]), [255; 3]);
    assert_eq!(blank([170., 230.]), [0, 255, 0]);
    assert_eq!(std::fs::read(path).unwrap(), source);
}

/// Opens `path` in a fresh worker and renders page 0 with `changes`, as the
/// assistant's render does, returning the image and how long it took.
fn render_with(path: &std::path::Path, changes: Changes) -> (kinetic_pdf::protocol::AssistantImage, std::time::Duration) {
    let (tx, rx, wanted) = common::start_worker();
    wanted.lock().unwrap().moving = true;
    tx.send(Request::Open { generation: 1, path: path.to_owned() }).unwrap();
    let file = loop {
        match common::next_reply(&rx) {
            Reply::Opened { snapshot, .. } => break snapshot.file(),
            Reply::OpenFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    };
    let started = std::time::Instant::now();
    let job = AssistantRender { id: 1, generation: 1, file, page: 0, turns: 0, blank: None, region: None, dpi: Some(72.), changes, cancelled: Arc::new(AtomicBool::new(false)) };
    tx.send(Request::AssistantRender(Box::new(job))).unwrap();
    loop {
        if let Reply::AssistantRendered { result, .. } = common::next_reply(&rx) {
            return (result.unwrap(), started.elapsed());
        }
    }
}

/// An unsaved area measurement, filled blue, on page 0.
fn unsaved_area() -> Changes {
    use markup_model::{Geometry, Markup, MarkupKind, Pt};
    let outline = vec![Pt::new(150., 150.), Pt::new(250., 150.), Pt::new(250., 250.), Pt::new(150., 250.)];
    let mut area = Markup::new(0, MarkupKind::Area, Geometry::Polygon { pts: outline, holes: Vec::new() });
    area.style.fill = Some([0., 0., 1.]);
    area.style.fill_opacity = 1.;
    let mut changes = Changes::default();
    changes.measures.written.push(area);
    changes
}

#[test]
fn an_unsaved_area_measurement_is_drawn_and_never_saved() {
    worker::bind().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sheet.pdf");
    let source = common::build_pdf_cropped(&[90], &[Some([36.0, 30.0, 580.0, 750.0])], &[]);
    std::fs::write(&path, &source).unwrap();
    let (image, _) = render_with(&path, unsaved_area());
    let mut png = png::Decoder::new(Cursor::new(image.png)).read_info().unwrap();
    let mut rgb = vec![0; png.output_buffer_size().unwrap()];
    let info = png.next_frame(&mut rgb).unwrap();
    let sample = |point| {
        let [x, y] = project(image.plan.pdf_to_pixel, point).map(|v| v.floor() as usize);
        let at = (y * info.width as usize + x) * 3;
        <[u8; 3]>::try_from(&rgb[at..at + 3]).unwrap()
    };
    let inside = sample([230., 170.]);
    assert!(inside[2] > 200 && inside[0] < 60 && inside[1] < 60, "inside the area: {inside:?}");
    assert_eq!(sample([300., 300.]), [255; 3], "outside it");
    assert_eq!(std::fs::read(path).unwrap(), source, "the file on disk is untouched");
}

/// What drawing unsaved markups costs on a large file:
/// `KINETIC_RENDER_SAMPLE=<path to a PDF> cargo test --locked --test assistant_render -- --ignored --nocapture`.
#[test]
#[ignore]
fn timing_of_a_render_with_unsaved_markups() {
    worker::bind().unwrap();
    let path = std::path::PathBuf::from(std::env::var("KINETIC_RENDER_SAMPLE").expect("set KINETIC_RENDER_SAMPLE"));
    let size = std::fs::metadata(&path).unwrap().len() >> 20;
    let (_, plain) = render_with(&path, Changes::default());
    let (_, unsaved) = render_with(&path, unsaved_area());
    println!("{size} MB: render {plain:?}; with an unsaved area measurement {unsaved:?}");
}
