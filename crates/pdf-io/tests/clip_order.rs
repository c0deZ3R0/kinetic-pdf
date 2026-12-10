//! Check slot-preserving incremental clip replacement without a PDF renderer.
//!
//! PATH: crates/pdf-io/tests/clip_order.rs
//! CONSUMED BY: cargo test -p pdf-io --test clip_order

use markup_model::{ClipArt, Geometry, Markup, MarkupKind, Pt, ScaleStore};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::{dictionary, Document, Object};
use pdf_io::write::{Changes, Removal};

fn clip(author: &str) -> Markup {
    let art = ClipArt::new(blank_page_pdf(20, 20), [20., 20.]);
    let pts = art.corners(Pt::new(40., 40.), Pt::new(1., 0.), Pt::new(0., 1.), 1.);
    let mut m = Markup::new(0, MarkupKind::Clip, Geometry::Polygon { pts, holes: vec![] });
    m.extras.clip = Some(art);
    m.meta.author = author.into();
    m
}

fn array(doc: &Document) -> (&Object, &[Object]) {
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let object = page.get(b"Annots").unwrap();
    (object, doc.dereference(object).unwrap().1.as_array().unwrap())
}

fn nm(doc: &Document, entry: &Object) -> String {
    let dict = doc.dereference(entry).unwrap().1.as_dict().unwrap();
    pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap()
}

fn removal(m: &Markup) -> Removal {
    Removal { page: m.page, nm: m.id.to_nm() }
}

#[test]
fn clips_replace_their_own_slots_and_new_clips_append_for_both_array_forms() {
    for indirect in [false, true] {
        let (mut back, mut front, gone, added) = (clip("Back"), clip("Front"), clip("Remove"), clip("New"));
        let scales = ScaleStore::default();
        let bytes = pdf_io::append(blank_page_pdf(100, 100), &scales, &Changes {
            markups: &[&back, &front, &gone], ..Default::default()
        }, 0).unwrap();
        let mut doc = Document::load_mem(&bytes).unwrap();
        let page = doc.get_pages()[&1];
        let foreign = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "Rect" => vec![5.into(), 5.into(), 12.into(), 12.into()],
            "NM" => Object::string_literal("foreign"), "Contents" => Object::string_literal("unrelated"),
        });
        let mut entries = array(&doc).1.to_vec();
        entries.insert(1, Object::Reference(foreign));
        let object = if indirect { Object::Reference(doc.add_object(Object::Array(entries))) } else { Object::Array(entries) };
        let array_ref = object.as_reference().ok();
        doc.get_dictionary_mut(page).unwrap().set("Annots", object);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let before = Document::load_mem(&bytes).unwrap();

        back.meta.author = "Changed back".into();
        front.meta.author = "Changed front".into();
        let saved = pdf_io::append(bytes.clone(), &scales, &Changes {
            // Input order doesn't decide where replacements land.
            markups: &[&front, &added, &back], removed: &[removal(&back), removal(&gone), removal(&front)], ..Default::default()
        }, 1).unwrap();
        assert!(saved.len() > bytes.len() && saved.starts_with(&bytes));
        let saved = Document::load_mem(&saved).unwrap();
        let (object, entries) = array(&saved);
        assert_eq!(object.as_reference().ok(), array_ref);
        let names: Vec<_> = entries.iter().map(|entry| nm(&saved, entry)).collect();
        assert_eq!(names, [back.id.to_nm(), "foreign".into(), front.id.to_nm(), added.id.to_nm()]);
        assert_eq!(entries[1], Object::Reference(foreign));
        assert_eq!(saved.get_object(foreign).unwrap(), before.get_object(foreign).unwrap());
        let loaded = pdf_io::read(&saved);
        for expected in [&back, &front, &added] {
            let clip = loaded.markups.iter().find(|m| m.id == expected.id).unwrap();
            assert_eq!(clip.meta.author, expected.meta.author);
        }
    }
}

#[test]
fn ambiguous_duplicate_name_does_not_choose_a_replacement_slot() {
    let (mut back, front) = (clip("Back"), clip("Front"));
    let scales = ScaleStore::default();
    let original = pdf_io::append(blank_page_pdf(100, 100), &scales, &Changes {
        markups: &[&back, &front, &back], ..Default::default()
    }, 0).unwrap();
    back.meta.author = "Changed".into();
    let saved = pdf_io::append(original, &scales, &Changes {
        markups: &[&back], removed: &[removal(&back)], ..Default::default()
    }, 1).unwrap();
    let doc = Document::load_mem(&saved).unwrap();
    let names: Vec<_> = array(&doc).1.iter().map(|entry| nm(&doc, entry)).collect();
    assert_eq!(names, [front.id.to_nm(), back.id.to_nm()], "ambiguous slots retain the old remove-then-append behavior");
}
