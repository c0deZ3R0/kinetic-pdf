//! Verify selectable Markdown content, story links, editable source, themes and search-layer replacement.
//!
//! PATH: crates/pdf-io/tests/markdown.rs
//! CONSUMED BY: pdf-io integration test runner.

use pdf_content::lopdf::Document;
use pdf_io::markdown::Page;

#[test]
fn scratchpad_source_survives_without_page_growth_print_flag_or_owned_search() {
    use markup_model::{Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
    let original = Page::new("Visible text", [400., 600.], 30.).unwrap();
    let pts = vec![Pt::new(-200., 100.), Pt::new(-40.,100.), Pt::new(-40.,200.), Pt::new(-200.,200.)];
    let mut note = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
    note.extras.text = Some(TextBox::markdown("Working note"));
    let changes = pdf_io::write::Changes { markups: &[&note], viewport_pages: &[], removed: &[], layers: None };
    let saved = pdf_io::append(original.bytes().to_vec(), &ScaleStore::default(), &changes, 1).unwrap();
    let doc = Document::load_mem(&saved).unwrap();
    let page = doc.get_pages()[&1];
    let dict = doc.get_dictionary(page).unwrap();
    assert_eq!(pdf_io::values::numbers(&doc, dict.get(b"MediaBox").unwrap()).unwrap(), vec![0.,0.,400.,600.]);
    let annotations = doc.get_page_annotations(page).unwrap();
    assert_eq!(annotations.len(), 1);
    assert_eq!(annotations[0].get(b"F").unwrap().as_i64().unwrap(), 2);
    assert_eq!(doc.get_page_contents(page).len(), 1);
    let read = pdf_io::read(&doc);
    assert_eq!(read.markups[0].extras.text.as_ref().unwrap().text(), "Working note");
    assert_eq!(read.markups[0].geometry, note.geometry);
}

#[test]
fn tables_emit_selectable_cells_and_native_grid_paths() {
    let page = Page::new("| Task | Hours |\n| --- | ---: |\n| Survey | 142 |\n| Inspect | 236 |", [420., 360.], 24.).unwrap();
    let doc = Document::load_mem(page.bytes()).unwrap();
    let text = doc.extract_text(&[1]).unwrap();
    for token in ["Task", "Hours", "Survey", "142", "Inspect", "236"] { assert_eq!(text.matches(token).count(), 1, "{text:?}"); }
    let bytes = doc.get_page_content(doc.get_pages()[&1]);
    let content = String::from_utf8_lossy(&bytes);
    assert_eq!(content.matches(" re B").count(), 2);
    assert_eq!(content.matches(" re S").count(), 4);
}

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
    let mut text = TextBox::markdown(source);
    text.markdown_theme = Some(Box::new(markup_model::text::MarkdownTheme {
        name: "Site report".into(), css: "h2 { font-size: 28pt; color: #113355 }".into(), document: true, inherited: None,
    }));
    m.extras.text = Some(text);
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
    let text = back.extras.text.as_ref().unwrap().retyped("## Replacement");
    let laid = text_layout::layout(&text, 270., 120., text_layout::catalogue());
    assert_eq!(laid.lines[0].words[0].size, 28.);
    assert_eq!(laid.lines[0].words[0].colour[2], 85. / 255.);
    back.extras.text = Some(text);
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
fn linked_columns_round_trip_source_once_and_replace_search_on_both_pages() {
    use markup_model::{story, Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
    use pdf_content::lopdf::Object;
    use pdf_io::write::{Changes, Removal};
    let mut doc = Document::load_mem(&pdf_content::fixtures::blank_page_pdf(600, 800)).unwrap();
    let first = doc.get_pages()[&1];
    let parent = doc.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let second = doc.add_object(doc.get_object(first).unwrap().clone());
    let pages = doc.get_dictionary_mut(parent).unwrap();
    pages.set("Count", 2);
    pages.set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let mut chain = Vec::new();
    for (page, x, width) in [(0, 30., 170.), (0, 245., 170.), (1, 30., 480.)] {
        let pts = vec![Pt::new(x, 610.), Pt::new(x+width, 610.), Pt::new(x+width, 700.), Pt::new(x, 700.)];
        let mut m = Markup::new(page, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
        m.extras.text = Some(TextBox::markdown(""));
        chain.push(m);
    }
    let ids: Vec<_> = chain.iter().map(|m| m.id).collect();
    let mut removed = Vec::new();
    for (revision, title) in ["First", "Second", "Third"].into_iter().enumerate() {
        let source = format!("{title} column\n\nAlpha\n\nBravo\n\nCharlie\n\nDelta\n\n<!-- pagebreak -->\n\n{title} sheet");
        chain[0].extras.text = Some(TextBox::markdown(&source));
        story::bind(&mut chain).unwrap();
        let refs = chain.iter().rev().collect::<Vec<_>>();
        bytes = pdf_io::append(bytes, &ScaleStore::default(), &Changes { markups: &refs, removed: &removed, ..Default::default() }, revision as i64).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        let mut read = pdf_io::read(&doc).markups;
        read.sort_by_key(|m| story::link(m).unwrap().index);
        assert_eq!(read.iter().map(|m| m.id).collect::<Vec<_>>(), ids);
        assert_eq!(story::words(&read[0]).unwrap().text(), source);
        assert!(read[1..].iter().all(|m| story::words(m).unwrap().text().is_empty()));
        for (before, after) in chain.iter().zip(&read) {
            let fragment = |m: &Markup| {
                let laid = text_layout::markdown::linked(story::words(m).unwrap()).unwrap();
                assert!(!laid.overflow);
                laid.lines.iter().flat_map(|l| &l.words).map(|w| w.text.as_str()).collect::<String>()
            };
            assert_eq!(fragment(before), fragment(after));
            assert!(!fragment(after).is_empty());
        }
        // One unchanged original stream plus one owned invocation per nonempty column.
        for (number, page) in doc.get_pages() {
            let contents = doc.get_page_contents(page);
            let expected: Vec<_> = read.iter().filter(|m| m.page + 1 == number).map(|m| m.id.to_nm()).collect();
            assert_eq!(contents.len(), 1 + expected.len());
            for (id, owner) in contents[1..].iter().zip(expected) {
                let stream = doc.get_object(*id).unwrap().as_stream().unwrap();
                let name = stream.dict.get(b"KPDFSearchOwner").unwrap().as_str().unwrap();
                assert!(name == owner.as_bytes() || name[2..] == owner.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>());
            }
        }
        removed = read.iter().map(|m| Removal { page: m.page, nm: m.id.to_nm() }).collect();
        chain = read;
    }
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
