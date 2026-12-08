//! Assistant page render - rasterize one immutable revision with live highlights.
//!
//! PATH: src/worker/assistant.rs
//! CONSUMED BY: PDF worker. The temporary native document is never saved.

use std::sync::{Arc, atomic::Ordering};

use pdfium_render::prelude::{PdfPageIndex, Pdfium};

use crate::annots;
use crate::control::{Error, ErrorCode};
use crate::protocol::{AssistantImage, AssistantRender};
use crate::raster::assistant::{Plan, project, rect};

fn failed(message: impl ToString) -> Error { Error::new(ErrorCode::Failed, message.to_string()) }

impl AssistantRender {
    pub(super) fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::Relaxed) }

    fn check_cancelled(&self) -> Result<(), Error> {
        if self.is_cancelled() { Err(Error::new(ErrorCode::Cancelled, "Render was cancelled")) } else { Ok(()) }
    }
}

pub(super) fn render(pdfium: &Pdfium, bytes: &[u8], job: &AssistantRender) -> Result<AssistantImage, Error> {
    job.check_cancelled()?;
    let (plan, rgb) = if let Some(blank) = job.blank {
        let plan = Plan::new(blank, job.turns, job.region, job.dpi)?;
        let rgb = blank_with_highlights(&plan, job)?;
        (plan, rgb)
    } else {
        // Borrow the snapshot, not a full copy of a potentially huge PDF.
        let doc = pdfium.load_pdf_from_byte_slice(bytes, None).map_err(failed)?;
        let index = PdfPageIndex::try_from(job.page).map_err(failed)?;
        let mut page = doc.pages().get(index).map_err(failed)?;
        let plan = Plan::new(annots::page_geometry(&page), job.turns, job.region, job.dpi)?;
        job.check_cancelled()?;
        annots::apply_page(&mut page, job.page, &job.highlights, chrono::Utc::now()).map_err(failed)?;
        let rendered = annots::render_region_in_steps(&page, plan.native_full, plan.native_region, true, |_| !job.is_cancelled()).map_err(failed)?;
        job.check_cancelled()?;
        let (size, rgba) = rendered.ok_or_else(|| failed("PDFium did not finish the image"))?;
        let [_, _, w, h] = plan.native_region;
        if size != [w as usize, h as usize] { return Err(failed("PDFium returned an unexpected raster size")); }
        let rgb = plan.rgb(&rgba, job.turns).ok_or_else(|| failed("PDFium returned an unexpected pixel buffer"))?;
        (plan, rgb)
    };
    job.check_cancelled()?;
    let png = encode(plan.size, &rgb).map_err(failed)?;
    job.check_cancelled()?;
    Ok(AssistantImage { plan, png: Arc::from(png) })
}

fn encode([w, h]: [u32; 2], rgb: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgb)?;
    writer.finish()?;
    Ok(bytes)
}

/// A blank has no native page yet. Multiply its live highlights onto paper in
/// output orientation, without inventing any annotations in the file.
fn blank_with_highlights(plan: &Plan, job: &AssistantRender) -> Result<Vec<u8>, Error> {
    let [w, h] = plan.size.map(|n| n as usize);
    let mut rgb = vec![255; w * h * 3];
    let edge = |v: f64, full: usize| (v - 0.5).ceil().clamp(0.0, full as f64) as usize;
    for add in &job.highlights.adds {
        for q in &add.quads {
            job.check_cancelled()?;
            let [l, t, r, b] = rect(
                project(plan.pdf_to_pixel, [f64::from(q.left), f64::from(q.bottom)]),
                project(plan.pdf_to_pixel, [f64::from(q.right), f64::from(q.top)]),
            );
            let (left, right) = (edge(l, w), edge(r, w));
            for y in edge(t, h)..edge(b, h) {
                for p in rgb[(y * w + left) * 3..(y * w + right) * 3].chunks_exact_mut(3) {
                    for (v, c) in p.iter_mut().zip(add.color) {
                        *v = (f32::from(*v) * c.clamp(0.0, 1.0)).round() as u8;
                    }
                }
            }
        }
    }
    Ok(rgb)
}
