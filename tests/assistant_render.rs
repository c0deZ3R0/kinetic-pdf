//! Assistant raster integration tests against the bundled PDFium.
//!
//! PATH: tests/assistant_render.rs
//! CONSUMED BY: cargo test

mod common;

use kinetic_pdf::{annots, worker};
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
