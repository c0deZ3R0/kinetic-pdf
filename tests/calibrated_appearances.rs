//! Calibrated appearances - regression coverage for issue #16.
//!
//! Saves measurements through the session and worker, then reads the text
//! drawn by their normal PDF appearances rather than annotation metadata.
//!
//! PATH: tests/calibrated_appearances.rs
//! CONSUMED BY: Cargo integration test runner

mod common;

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};

use common::{build_pdf, next_reply, start_worker};
use kinetic_pdf::model::{Reply, Request};
use kinetic_pdf::session::{Command, Session};
use markup_model::units::{LengthUnit, Precision};
use markup_model::{Geometry, Markup, MarkupId, MarkupKind, Pt, Rect, Scale, ScaleId};
use pdf_content::lopdf::{content::Content, decode_text_string, Document};

fn open_session(tx: &Sender<Request>, rx: &Receiver<Reply>, generation: u64, path: &Path) -> Session {
    tx.send(Request::Open { generation, path: path.to_path_buf() }).unwrap();
    loop {
        match next_reply(rx) {
            Reply::Opened { generation: g, .. } if g == generation => break,
            Reply::OpenFailed { generation: g, error } if g == generation => panic!("open failed: {error}"),
            _ => {}
        }
    }
    tx.send(Request::ReadMeasurements { generation }).unwrap();
    loop {
        match next_reply(rx) {
            Reply::Measured { generation: g, measurements, .. } if g == generation => {
                let mut session = Session::default();
                session.load_scales(measurements.scales);
                session.load_measures(measurements.markups);
                return session;
            }
            Reply::MeasureFailed { generation: g, error, .. } if g == generation => panic!("measurement read failed: {error}"),
            _ => {}
        }
    }
}

fn save(tx: &Sender<Request>, rx: &Receiver<Reply>, generation: u64, session: &mut Session) {
    let changes = session.begin_save("tester".into()).expect("pending session edits");
    tx.send(Request::Save { generation, changes, arrangement: None, new_pages: Vec::new() }).unwrap();
    loop {
        match next_reply(rx) {
            Reply::Saved { generation: g, pages, highlights, markups, .. } if g == generation => {
                assert!(session.saved(&pages, highlights, markups));
                assert!(!session.is_dirty());
                return;
            }
            Reply::SaveFailed { generation: g, error } if g == generation => panic!("save failed: {error}"),
            _ => {}
        }
    }
}

fn length(page: u32) -> Markup {
    Markup::new(page, MarkupKind::Length, Geometry::Line { a: Pt::new(100.0, 100.0), b: Pt::new(172.0, 100.0) })
}

fn assert_appearance(doc: &Document, page: u32, id: MarkupId, expected: &str) {
    let page_id = doc.get_pages()[&(page + 1)];
    let annots = doc.get_page_annotations(page_id).unwrap();
    let [annot] = annots.as_slice() else { panic!("page {page}: expected exactly one annotation") };
    assert_eq!(decode_text_string(annot.get(b"NM").unwrap()).unwrap(), id.to_nm());
    let ap = doc.dereference(annot.get(b"AP").unwrap()).unwrap().1.as_dict().unwrap();
    let normal = doc.dereference(ap.get(b"N").unwrap()).unwrap().1.as_stream().unwrap();
    let content = Content::decode(&normal.get_plain_content().unwrap()).unwrap();
    // These labels use only ASCII, so their WinAnsi character codes are the
    // expected text bytes. Read Tj operands, not /Contents or /Measure.
    let labels: Vec<_> = content.operations.iter().filter(|op| op.operator == "Tj")
        .map(|op| std::str::from_utf8(op.operands[0].as_str().unwrap()).unwrap()).collect();
    assert_eq!(labels, [expected], "page {page}: text drawn by /AP/N");
}

#[test]
fn session_save_draws_length_labels_using_the_saved_page_calibration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calibrated.pdf");
    std::fs::write(&path, build_pdf(2, &[])).unwrap();
    let (tx, rx, _wanted) = start_worker();

    let mut session = open_session(&tx, &rx, 1, &path);
    let mut scales = session.scales().clone();
    let scale_id = ScaleId::new();
    let mut scale = Scale::from_ratio(scale_id, 100.0).unwrap();
    scale.display.length = LengthUnit::Foot;
    scale.precision = Precision::Decimals(3);
    scales.set_scale(scale);
    scales.set_page_scale(0, Rect::from_corners(Pt::new(0.0, 0.0), Pt::new(612.0, 792.0)), scale_id);
    session.apply(Command::SetScales(scales));
    save(&tx, &rx, 1, &mut session);

    // Reopen so the new measurements use a calibration already in the file,
    // with no pending scale edits in the session that saves them.
    let mut session = open_session(&tx, &rx, 2, &path);
    let scale = session.scales().scale(session.scales().page_default(0).unwrap().scale).unwrap();
    assert_eq!((scale.display.length, scale.precision), (LengthUnit::Foot, Precision::Decimals(3)));
    assert!(session.scales().viewports(1).is_empty());
    assert!(!session.is_dirty());

    let calibrated = length(0);
    let uncalibrated = length(1);
    let (calibrated_id, uncalibrated_id) = (calibrated.id, uncalibrated.id);
    session.apply(Command::AddMeasure(Box::new(calibrated)));
    session.apply(Command::AddMeasure(Box::new(uncalibrated)));
    save(&tx, &rx, 2, &mut session);

    let doc = Document::load(&path).unwrap();
    assert_appearance(&doc, 1, uncalibrated_id, "uncalibrated");
    // 72 pt is one inch on paper: 100 inches at 1:100, or 8.333 ft.
    assert_appearance(&doc, 0, calibrated_id, "8.333 ft");

    // Recalibration alone should refresh the already-saved line's appearance,
    // even though there are no edits to the measurement itself.
    let mut scales = session.scales().clone();
    let id = scales.page_default(0).unwrap().scale;
    let mut scale = scales.scale(id).unwrap().clone();
    scale.metres_per_point_x *= 2.0;
    scale.metres_per_point_y *= 2.0;
    scale.precision = Precision::Decimals(4);
    scales.set_scale(scale);
    session.apply(Command::SetScales(scales));
    save(&tx, &rx, 2, &mut session);

    let doc = Document::load(&path).unwrap();
    assert_appearance(&doc, 0, calibrated_id, "16.6667 ft");
    assert_appearance(&doc, 1, uncalibrated_id, "uncalibrated");
}
