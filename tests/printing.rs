//! Print planning, rendered previews and opt-in Windows driver checks, including measurement labels.
//! PATH: tests/printing.rs
//! CONSUMED BY: Cargo integration tests.
mod common;
use common::{build_pdf_rotated, Spec};
use kinetic_pdf::{printing::*, worker};
use std::sync::{atomic::AtomicBool, Arc};

fn fake_printer() -> Printer {
    Printer {
        name: "Preview".into(),
        mode: vec![],
        papers: vec![Paper { id: 9, name: "A4".into(), mm: [210., 297.] }],
        default_paper: 9,
        landscape: false,
        colour: true,
        duplex: true,
        default_colour: Colour::Colour,
        default_duplex: Duplex::Single,
    }
}

#[test]
fn preview_reflects_markups_colour_layout_and_clipping() {
    let pdfium = worker::bind().unwrap();
    let bytes = build_pdf_rotated(&[0, 90], &[Spec::plain(0, "markup")]);
    let stripped = without_markups(&bytes).unwrap();
    let original = pdf_content::lopdf::Document::load_mem(&bytes).unwrap();
    let clean = pdf_content::lopdf::Document::load_mem(&stripped).unwrap();
    let first = *original.get_pages().values().next().unwrap();
    assert_eq!(original.get_dictionary(first).unwrap().get(b"Annots").unwrap().as_array().unwrap().len(), 1);
    let first = *clean.get_pages().values().next().unwrap();
    assert!(clean.get_dictionary(first).unwrap().get(b"Annots").unwrap().as_array().unwrap().is_empty());
    let marked = pdfium.load_pdf_from_byte_vec(bytes, None).unwrap();
    let document = pdfium.load_pdf_from_byte_vec(stripped, None).unwrap();
    let mut config = Configured {
        printer: fake_printer(),
        metrics: Metrics { paper: [595., 842.], printable: [12., 12., 571., 818.], dpi: [300, 300] },
        options: Options::default(),
    };
    let (marked_image, _) = preview(&marked, &[0], &config).unwrap();
    let (clean_image, _) = preview(&document, &[0], &config).unwrap();
    assert_ne!(marked_image.pixels, clean_image.pixels, "hiding markups changes the preview");
    config.options.pages_per_sheet = 2;
    config.options.colour = Colour::Grayscale;
    let (grey, positions) = preview(&marked, &[0, 1], &config).unwrap();
    assert_eq!(positions.len(), 2);
    assert!(grey.pixels.iter().all(|p| p.r() == p.g() && p.g() == p.b()));
    config.options.colour = Colour::BlackWhite;
    let (mono, _) = preview(&marked, &[0, 1], &config).unwrap();
    assert!(mono.pixels.iter().all(|p| p.r() == p.g() && p.g() == p.b() && (p.r() == 0 || p.r() == 255)));
    config.options.pages_per_sheet = 1;
    config.options.scaling = Scaling::Actual;
    config.options.auto_rotate = false;
    let (_, positions) = preview(&marked, &[1], &config).unwrap();
    assert!(positions[0].rect[0] < positions[0].clip[0], "actual-size landscape page clips on portrait paper");
}

// Compare the worker's unsaved measurement against an already-baked reference. The
// third page image has identical geometry but the fallback label: this also catches
// a print pipeline that simply omits labels or skips annotations altogether.
fn compare_print_labels(driver: Option<Printer>) {
    use kinetic_pdf::{arrange::Sheet, model::{Reply, Request}, session::{Command, Session}};
    use markup_model::{Geometry, Markup, MarkupKind, Pt, Rect, Scale, ScaleId, ScaleStore};
    use pdf_io::write::Changes;

    let dir = tempfile::tempdir().unwrap();
    let blank = common::build_pdf(1, &[]);
    let mut scales = ScaleStore::default();
    let scale = Scale::from_ratio(ScaleId::new(), 100.).unwrap();
    scales.set_page_scale(0, Rect::from_corners(Pt::new(0., 0.), Pt::new(612., 792.)), scale.id);
    scales.set_scale(scale);
    let line = Markup::new(0, MarkupKind::Length, Geometry::Line { a: Pt::new(120., 300.), b: Pt::new(192., 300.) });
    let calibrated = pdf_io::append(blank.clone(), &scales, &Changes { viewport_pages: &[0], ..Default::default() }, 0).unwrap();
    let reference = pdf_io::append(calibrated.clone(), &scales, &Changes { markups: &[&line], ..Default::default() }, 0).unwrap();
    let (tx, rx, _, ctx) = common::start_worker_with_context();
    let mut images = Vec::new();
    for (i, bytes) in [reference, calibrated, blank].into_iter().enumerate() {
        let generation = i as u64 + 1;
        let path = dir.path().join(format!("source-{i}.pdf"));
        std::fs::write(&path, bytes).unwrap();
        common::open_and_read_all(&tx, &rx, generation, path);
        let mut session = Session::default();
        if i == 1 { session.load_scales(scales.clone()); }
        if i != 0 { session.apply(Command::AddMeasure(Box::new(line.clone()))); }
        let snapshot = Arc::new(Snapshot { id: generation, changes: session.changes("tester".into()), arrangement: vec![Sheet::of_page(0)], new_pages: vec![] });
        let pixels = if let Some(printer) = &driver {
            let path = dir.path().join(format!("printed-{i}.pdf"));
            let job = Job { printer: printer.clone(), options: Options { paper: printer.default_paper, ..Options::default() }, pages: vec![0], cancelled: Arc::new(AtomicBool::new(false)), output: Some(path.clone()) };
            tx.send(Request::Print { generation, snapshot, job }).unwrap();
            loop {
                if let Reply::Printed { result, .. } = common::next_reply(&rx) { assert!(result.unwrap()); break; }
            }
            let pdfium = worker::bind().unwrap();
            let printed = (0..100).find_map(|_| {
                let doc = pdfium.load_pdf_from_file(&path, None).ok().filter(|doc| doc.pages().len() == 1);
                if doc.is_none() { std::thread::sleep(std::time::Duration::from_millis(100)); }
                doc
            }).expect("driver produced the printed PDF");
            render_page(&printed.pages().get(0).unwrap(), [612, 792], false, Colour::Colour).unwrap()
        } else {
            let configured = Configured { printer: fake_printer(), metrics: Metrics { paper: [612., 792.], printable: [0., 0., 612., 792.], dpi: [300, 300] }, options: Options::default() };
            tx.send(Request::PrintPreview { generation, snapshot, configured, pages: vec![0], serial: 1 }).unwrap();
            loop {
                if let Reply::PrintPreview { result, .. } = common::next_reply(&rx) {
                    let texture = result.unwrap().0;
                    break common::take_pixels(&ctx)[&texture.id()].1.iter().flat_map(|pixel| pixel.to_array()).collect();
                }
            }
        };
        images.push(pixels);
    }
    assert!(images[0] == images[1], "print must render the unsaved label exactly like the calibrated reference");
    assert!(images[1] != images[2], "the genuinely uncalibrated line must render a different label");
}

#[test]
fn preview_keeps_calibrated_labels_on_unsaved_measurements() { compare_print_labels(None); }

#[cfg(windows)]
#[test]
#[ignore = "Exercises the installed Microsoft Print to PDF driver, writing only temporary PDFs"]
fn printed_pdf_keeps_calibrated_labels_on_unsaved_measurements() {
    compare_print_labels(Some(load_printer("Microsoft Print to PDF").unwrap()));
}

#[cfg(windows)]
#[test]
#[ignore = "Exercises the installed Microsoft Print to PDF driver, writing only temporary PDFs"]
fn windows_pdf_driver_prints_vector_and_banded_image_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let pdfium = worker::bind().unwrap();
    let (names, _) = printers().unwrap();
    let name = names
        .iter()
        .find(|n| n.as_str() == "Microsoft Print to PDF")
        .expect("Microsoft Print to PDF must be installed");
    let printer = load_printer(name).unwrap();
    let paper = printer.papers.iter().find(|p| p.name.to_lowercase().contains("a4")).unwrap_or(&printer.papers[0]).id;
    let bytes = build_pdf_rotated(&[0, 90], &[Spec::plain(0, "test annotation")]);
    for (name, as_image, colour) in [
        ("vector", false, Colour::Colour),
        ("grayscale", true, Colour::Grayscale),
        ("monochrome", true, Colour::BlackWhite),
    ] {
        let path = dir.path().join(format!("{name}.pdf"));
        let options = Options { paper, as_image, orientation: Orientation::Auto, colour, ..Options::default() };
        let configured = configure(&printer, &options, [612., 792.]).unwrap();
        assert!(configured.metrics.paper[0] > 0. && configured.metrics.printable[2] > 0.);
        let job = Job {
            printer: printer.clone(),
            options,
            pages: vec![0, 1],
            cancelled: Arc::new(AtomicBool::new(false)),
            output: Some(path.clone()),
        };
        assert!(spool(pdfium, &bytes, &job, |_, _| {}).unwrap());
        let result = (0..100)
            .find_map(|_| match pdf_content::lopdf::Document::load(&path) {
                Ok(doc) if doc.get_pages().len() == 2 => Some(doc),
                _ => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    None
                }
            })
            .expect("The PDF driver finishes writing the output");
        assert_eq!(result.get_pages().len(), 2);
        let second = *result.get_pages().get(&2).unwrap();
        let media = result.get_dictionary(second).unwrap().get(b"MediaBox").unwrap().as_array().unwrap();
        assert!(media[2].as_float().unwrap() > media[3].as_float().unwrap(), "automatic landscape survives ResetDC");
        let printed = pdfium.load_pdf_from_file(&path, None).unwrap();
        for page in 0..2 {
            let image = render_page(&printed.pages().get(page).unwrap(), [400, 600], false, Colour::Colour).unwrap();
            assert!(image.chunks_exact(4).any(|p| p[0] < 200), "page {page} contains printed content");
        }
    }
    let cancelled = Arc::new(AtomicBool::new(true));
    let job = Job {
        printer,
        options: Options { paper, ..Options::default() },
        pages: vec![0],
        cancelled,
        output: Some(dir.path().join("cancelled.pdf")),
    };
    assert!(!spool(pdfium, &bytes, &job, |_, _| {}).unwrap());
    assert!(!dir.path().join("cancelled.pdf").exists());
}
