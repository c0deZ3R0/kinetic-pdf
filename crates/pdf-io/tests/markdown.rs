//! Verify selectable Markdown page content, editable source and search-layer replacement.
//!
//! PATH: crates/pdf-io/tests/markdown.rs
//! CONSUMED BY: pdf-io integration test runner.

use pdf_content::lopdf::Document;
use pdf_io::markdown::Page;

#[test]
fn native_text_survives_revisions_once_and_retains_exact_source() {
    let page = Page::new("# Original\n\nUnchanged", [595., 842.], 48.).unwrap();
    let source = "# Revised\r\n\r\n**Unchanged** (café)\r\n";
    let edited = page.revised(source).unwrap();
    assert!(edited.bytes().starts_with(page.bytes()));
    let saved = edited.revised(source).unwrap();
    assert!(saved.bytes().starts_with(edited.bytes()));
    let doc = Document::load_mem(saved.bytes()).unwrap();
    let id = doc.get_pages()[&1];
    assert!(!doc.get_dictionary(id).unwrap().has(b"Annots"));
    let streams = doc.get_page_contents(id);
    assert_eq!(streams.len(), 1);
    let stream = doc.get_object(streams[0]).unwrap().as_stream().unwrap();
    let metadata = stream.dict.get(b"KPDFMarkdown").unwrap().as_dict().unwrap();
    assert_eq!(metadata.get(b"Source").unwrap().as_str().unwrap(), source.as_bytes());
    let extracted = doc.extract_text(&[1]).unwrap();
    assert!(!extracted.contains("Original"));
    for word in ["Revised", "Unchanged", "café"] { assert_eq!(extracted.matches(word).count(), 1, "{extracted:?}"); }
}

#[test]
fn editable_markdown_preserves_page_content_and_replaces_only_its_own_search_layer() {
    use markup_model::{Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
    use pdf_io::write::{Changes, Removal};
    let source = "## Café\r\n\r\n- **First** item";
    let mut m = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts: vec![
        Pt::new(30., 30.), Pt::new(310., 30.), Pt::new(310., 160.), Pt::new(30., 160.),
    ], holes: vec![] });
    m.extras.text = Some(TextBox::markdown(source));
    let scales = ScaleStore::default();
    let base = pdf_content::fixtures::blank_page_pdf(600, 800);
    let bytes = pdf_io::append(base, &scales, &Changes { markups: &[&m], ..Default::default() }, 0).unwrap();
    let doc = Document::load_mem(&bytes).unwrap();
    let mut back = pdf_io::read(&doc).markups.pop().unwrap();
    assert_eq!(back.extras.text, m.extras.text);
    let id = doc.get_pages()[&1];
    let original = doc.get_page_contents(id);
    assert_eq!(original.len(), 2);
    let gone = [Removal { page: 0, nm: m.id.to_nm() }];
    back.extras.text = Some(TextBox::markdown("## Replacement"));
    let edited = pdf_io::append(bytes, &scales, &Changes { markups: &[&back], removed: &gone, ..Default::default() }, 1).unwrap();
    let doc = Document::load_mem(&edited).unwrap();
    let current = doc.get_page_contents(id);
    assert_eq!(current.len(), 2);
    assert_eq!(current[0], original[0]);
    assert_ne!(current[1], original[1]);
    assert_eq!(pdf_io::read(&doc).markups[0].extras.text, back.extras.text);
    let removed = pdf_io::append(edited, &scales, &Changes { removed: &gone, ..Default::default() }, 2).unwrap();
    let doc = Document::load_mem(&removed).unwrap();
    assert_eq!(doc.get_page_contents(id), &original[..1]);
    assert!(doc.extract_text(&[1]).unwrap().contains("Site plan"));
}

#[test]
fn oversize_and_invalid_frames_never_silently_clip_content() {
    for (size, margin) in [([100., 100.], 51.), ([100., 100.], -1.), ([f32::NAN, 100.], 0.), ([100., 100.], f32::INFINITY)] {
        assert!(Page::new("word", size, margin).is_err());
    }
    let page = Page::new("Keep", [100., 100.], 10.).unwrap();
    assert!(page.revised(&"A paragraph.\n\n".repeat(40)).is_err());
    assert!(Document::load_mem(page.bytes()).unwrap().extract_text(&[1]).unwrap().contains("Keep"));
}
