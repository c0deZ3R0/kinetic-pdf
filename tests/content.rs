//! An erase made through automation, saved and reopened: the region the
//! content control gives the session (a box's four corners on the page) is
//! written into the page by the worker's save, and the file read back has
//! lost the drawing there and kept the rest.
//!
//! One test to a file: the worker is the only thing in a test process that
//! may load pdfium. See tests/common/mod.rs.
//!
//! PATH: tests/content.rs
//! CONSUMED BY: cargo test
mod common;

use std::time::{Duration, Instant};

use common::{next_reply, scratch_dir, start_worker};
use kinetic_pdf::document::Snapshot;
use kinetic_pdf::model::{Changes, Erasure, Reply, Request};
use kinetic_pdf::vectors::{self, Lookup, PageVectors};
use pdf_content::lopdf::{dictionary, Document, Object, Stream};

/// A page with a red square and a blue bar.
fn drawing() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let content = doc.add_object(Stream::new(dictionary! {}, b"1 0 0 rg 100 100 100 100 re f 0 0 1 rg 300 500 200 20 re f".to_vec()));
    let pages = doc.new_object_id();
    let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => content, "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()] });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1 }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn vectors_of(bytes: Vec<u8>) -> std::sync::Arc<PageVectors> {
    let snapshot = Snapshot::new(bytes);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match snapshot.page_vectors(0) {
            Lookup::Ready(page) => return page,
            Lookup::Failed(why) => panic!("{why}"),
            Lookup::Reading => {
                assert!(Instant::now() < deadline, "never read");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn colours(page: &PageVectors) -> Vec<String> {
    page.shapes.iter().filter_map(|s| s.path.fill.as_ref()?.colour.map(vectors::hex)).collect()
}

#[test]
fn an_erase_from_automation_persists_through_save_and_reopen() {
    let dir = scratch_dir("content-erase");
    let path = dir.join("drawing.pdf");
    std::fs::write(&path, drawing()).unwrap();
    assert_eq!(colours(&vectors_of(drawing())), ["#ff0000", "#0000ff"]);

    let (tx, rx, _) = start_worker();
    tx.send(Request::Open { generation: 1, path: path.clone() }).unwrap();
    loop {
        match next_reply(&rx) {
            Reply::Opened { .. } => break,
            Reply::OpenFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    }
    // As `content erase` with the rect 90..210 gives the session.
    let region = vec![[90.0, 210.0], [210.0, 210.0], [210.0, 90.0], [90.0, 90.0]];
    let changes = Changes { erasures: vec![Erasure { page: 0, region, layer: None }], ..Changes::default() };
    tx.send(Request::Save { generation: 1, changes, arrangement: None, new_pages: Vec::new() }).unwrap();
    loop {
        match next_reply(&rx) {
            Reply::Saved { .. } => break,
            Reply::SaveFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    }
    let saved = vectors_of(std::fs::read(&path).unwrap());
    assert_eq!(colours(&saved), ["#0000ff"], "the red square is gone from the page; the bar stays");
}
