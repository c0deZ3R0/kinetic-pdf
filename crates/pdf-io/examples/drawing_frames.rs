//! Two-sheet review of continuous off-paper artwork, live views and a Markdown embed.
//!
//! PATH: crates/pdf-io/examples/drawing_frames.rs
//! CONSUMED BY: developers checking scratchpad visibility, linked views and PDF publication.

use gpu_lines::{clip_page, ClipOptions, ClipOverlay, Matrix};
use markup_model::{frames, ClipArt, Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
use pdf_content::lopdf::{dictionary, Document, Object};
use pdf_io::write::Changes;
use std::io::Write;
use std::sync::Arc;

fn rectangle(kind: MarkupKind, x: f64, y: f64, width: f64, height: f64) -> Markup {
    let pts = vec![Pt::new(x, y), Pt::new(x + width, y), Pt::new(x + width, y + height), Pt::new(x, y + height)];
    Markup::new(0, kind, Geometry::Polygon { pts, holes: Vec::new() })
}

fn main() {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let kids = (0..2).map(|_| {
        let id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 520.into(), 690.into()],
            "Resources" => dictionary! {},
        });
        Object::Reference(id)
    }).collect::<Vec<_>>();
    doc.set_object(pages, dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => kids });
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut source = rectangle(MarkupKind::Box, -265., 440., 230., 140.);
    frames::define(&mut source, "Courtyard").unwrap();
    let mut shapes = Vec::new();
    for (kind, x, y, w, h, fill) in [
        (MarkupKind::Box, -252., 452., 204., 116., [0.85, 0.91, 0.95]),
        (MarkupKind::Box, -242., 463., 76., 94., [0.06, 0.23, 0.41]),
        (MarkupKind::Ellipse, -151., 480., 60., 60., [0.10, 0.58, 0.54]),
        (MarkupKind::Box, -80., 463., 20., 94., [0.96, 0.56, 0.16]),
    ] {
        let mut m = rectangle(kind, x, y, w, h);
        m.style.fill = Some(fill);
        m.style.fill_opacity = 1.;
        m.style.stroke = fill;
        shapes.push(m);
    }
    let overlays = shapes.iter().map(|m| {
        let appearance = pdf_io::appearance::appearance(m, None);
        ClipOverlay::Content { content: appearance.content, resources: appearance.resources, patterns: Vec::new() }
    }).collect::<Vec<_>>();
    let capture = clip_page(&doc, 1, Matrix([1., 0., 0., 1., 265., -440.]), [230., 140.], &ClipOptions { overlays: &overlays, ..Default::default() }).unwrap();
    let art = ClipArt::new(capture.pdf, [230., 140.]);
    let mut view = rectangle(MarkupKind::Clip, 300., 510., 184., 112.);
    view.extras.clip = Some(art.clone());
    frames::link(&mut view, source.id);
    let mut report = rectangle(MarkupKind::Text, 34., 30., 452., 440.);
    report.style.width = 0.;
    report.extras.text = Some(TextBox::markdown("## Embedded detail\n\n![[#frame=Courtyard]]\n\n| Element | Location |\n| :--- | ---: |\n| Original | Left of paper |\n| Live view | Upper right |"));
    report.extras.embedded_frames = Some(Arc::new([("Courtyard".to_owned(), art)].into()));
    let mut title = rectangle(MarkupKind::Text, 34., 488., 245., 174.);
    title.style.width = 0.;
    title.extras.text = Some(TextBox::markdown("# Courtyard\n\nZoom to **50%**. Move the teal circle to the left of the paper. Both views should follow.\n\nTry **View → Side by side**."));
    let mut second = rectangle(MarkupKind::Text, 34., 450., 450., 200.);
    second.page = 1;
    second.style.width = 0.;
    second.extras.text = Some(TextBox::markdown("# Second sheet\n\nDraw a rectangle, then right-click its border and choose **Define or place drawing frame…**. Click **Courtyard** to place another live view."));
    // These controls must remain unbroken across the gap and beyond the
    // last sheet, but neither should be visible in ordinary PDF readers.
    for (page, y, fill) in [(0, -190., [0.10, 0.58, 0.54]), (1, -260., [0.96, 0.56, 0.16])] {
        let mut strip = rectangle(MarkupKind::Box, -265., y, 230., 330.);
        strip.page = page;
        strip.style.fill = Some(fill);
        strip.style.stroke = fill;
        strip.style.fill_opacity = 0.40;
        strip.style.width = 3.;
        shapes.push(strip);
    }
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let mut markups = vec![&source, &title, &view, &report, &second];
    markups.extend(&shapes);
    let changes = Changes { markups: &markups, removed: &[], viewport_pages: &[], layers: None };
    let bytes = pdf_io::append(bytes, &ScaleStore::default(), &changes, 1).unwrap();
    std::io::stdout().write_all(&bytes).unwrap();
}
