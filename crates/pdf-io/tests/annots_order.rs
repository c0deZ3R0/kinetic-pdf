//! Checks that `append_stacked` puts Kinetic's own annotations in `/Annots`
//! back to front as the window stacks them, in the slots they already hold,
//! leaving foreign annotations and repeated names where they are.
//!
//! PATH: crates/pdf-io/tests/annots_order.rs
//! CONSUMED BY: cargo test -p pdf-io --test annots_order

use markup_model::{Geometry, LayerId, LayerStack, Markup, MarkupKind, MarkupStore, Place, Pt, ScaleStore, ZOrder};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::{dictionary, Document, Object};
use pdf_io::write::{Changes, Removal};

/// The model's spacing between neighbouring ranks.
const STRIDE: i64 = 1024;

/// A line `z` strides up the stack; a fraction falls between neighbours.
fn line(z: f64) -> Markup {
    let mut m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(10. + z, 10.), b: Pt::new(90., 90. - z) });
    m.extras.z = ZOrder((z * STRIDE as f64) as i64);
    m
}

fn on(layer: LayerId, z: f64) -> Markup {
    let mut m = line(z);
    m.layer = layer;
    m
}

/// Each `/Annots` entry's /NM, front of the file first.
fn names(bytes: &[u8]) -> Vec<String> {
    let doc = Document::load_mem(bytes).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let entries = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap();
    entries.iter().map(|e| {
        let dict = doc.dereference(e).unwrap().1.as_dict().unwrap();
        pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap()
    }).collect()
}

/// The window's order once the file is opened again.
fn reopened(bytes: &[u8]) -> Vec<String> {
    let read = pdf_io::read(&Document::load_mem(bytes).unwrap());
    let store = MarkupStore::bulk(read.markups, &read.scales);
    store.stacked(0, &read.layers).iter().map(|m| m.id.to_nm()).collect()
}

/// `bytes` with a foreign annotation put into `/Annots` at `at`.
fn with_foreign(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut doc = Document::load_mem(bytes).unwrap();
    let page = doc.get_pages()[&1];
    let foreign = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "Rect" => vec![5.into(), 5.into(), 12.into(), 12.into()],
        "NM" => Object::string_literal("foreign"),
    });
    let dict = doc.get_dictionary_mut(page).unwrap();
    let entries = dict.get_mut(b"Annots").unwrap().as_array_mut().unwrap();
    entries.insert(at, Object::Reference(foreign));
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn stacked(bytes: Vec<u8>, changes: &Changes) -> Vec<u8> {
    pdf_io::write::append_stacked(bytes, &ScaleStore::default(), changes, 1).unwrap()
}

#[test]
fn new_markups_go_back_to_front_whatever_order_they_are_given_in() {
    let (a, b, c) = (line(0.), line(1.), line(2.));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&c, &a, &b], ..Default::default() });
    let expected = [a.id.to_nm(), b.id.to_nm(), c.id.to_nm()];
    assert_eq!(names(&bytes), expected);
    assert_eq!(reopened(&bytes), expected, "and the window agrees after reopening");

    // Plain `append` keeps its order: other writers are unchanged.
    let plain = pdf_io::append(blank_page_pdf(100, 100), &ScaleStore::default(), &Changes { markups: &[&c, &a, &b], ..Default::default() }, 1).unwrap();
    assert_eq!(names(&plain), [c.id.to_nm(), a.id.to_nm(), b.id.to_nm()]);
}

#[test]
fn a_page_written_again_is_restacked_and_foreign_annotations_keep_their_slots() {
    let (a, b, c) = (line(0.), line(1.), line(2.));
    // A file holding them front to back, with someone else's note between.
    let wrong = pdf_io::append(blank_page_pdf(100, 100), &ScaleStore::default(), &Changes { markups: &[&c, &b, &a], ..Default::default() }, 1).unwrap();
    let wrong = with_foreign(&wrong, 1);
    assert_eq!(names(&wrong), [c.id.to_nm(), "foreign".into(), b.id.to_nm(), a.id.to_nm()]);

    let d = line(1.5);
    let bytes = stacked(wrong, &Changes { markups: &[&d], ..Default::default() });
    assert_eq!(names(&bytes), [a.id.to_nm(), "foreign".into(), b.id.to_nm(), d.id.to_nm(), c.id.to_nm()]);
}

#[test]
fn an_edited_markup_keeps_its_place_in_the_stack() {
    let (mut a, b, c) = (line(0.), line(1.), line(2.));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&a, &b, &c], ..Default::default() });
    let bytes = with_foreign(&bytes, 3);
    a.meta.author = "Changed".into();
    let removed = [Removal { page: 0, nm: a.id.to_nm() }];
    let bytes = stacked(bytes, &Changes { markups: &[&a], removed: &removed, ..Default::default() });
    assert_eq!(names(&bytes), [a.id.to_nm(), b.id.to_nm(), c.id.to_nm(), "foreign".into()]);

    // Brought to the front, it is written in front.
    a.extras.z = ZOrder(3 * STRIDE);
    let bytes = stacked(bytes, &Changes { markups: &[&a], removed: &removed, ..Default::default() });
    assert_eq!(names(&bytes), [b.id.to_nm(), c.id.to_nm(), a.id.to_nm(), "foreign".into()]);
    assert_eq!(reopened(&bytes), [b.id.to_nm(), c.id.to_nm(), a.id.to_nm()]);
}

#[test]
fn a_name_the_page_repeats_stays_where_it_is() {
    let (x, y) = (line(5.), line(0.));
    let bytes = pdf_io::append(blank_page_pdf(100, 100), &ScaleStore::default(), &Changes { markups: &[&x, &y, &x], ..Default::default() }, 1).unwrap();
    let n = line(-1.);
    let bytes = stacked(bytes, &Changes { markups: &[&n], ..Default::default() });
    // Only y and n are unambiguous: they trade slots 1 and 3.
    assert_eq!(names(&bytes), [x.id.to_nm(), n.id.to_nm(), x.id.to_nm(), y.id.to_nm()]);
}

#[test]
fn reordering_layers_alone_restacks_the_page() {
    let mut stack = LayerStack::default();
    let (walls, notes) = (stack.add("Walls"), stack.add("Notes"));
    // Higher z on the back layer: the layer decides first.
    let (wall, note) = (on(walls, 9.), on(notes, 0.));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&note, &wall], layers: Some(&stack), ..Default::default() });
    let back_first = |stack: &LayerStack| if stack.rank(walls) < stack.rank(notes) { [wall.id.to_nm(), note.id.to_nm()] } else { [note.id.to_nm(), wall.id.to_nm()] };
    assert_eq!(names(&bytes), back_first(&stack));

    assert!(stack.place(walls, Place::Above(notes)) || stack.place(walls, Place::Below(notes)));
    let before = names(&bytes);
    let bytes = stacked(bytes, &Changes { layers: Some(&stack), ..Default::default() });
    assert_eq!(names(&bytes), back_first(&stack));
    assert_ne!(names(&bytes), before, "the layers did change places");
    assert_eq!(reopened(&bytes), back_first(&stack));

    // Writing the same layers again changes no page.
    let again = stacked(bytes.clone(), &Changes { layers: Some(&stack), ..Default::default() });
    let doc = Document::load_mem(&again).unwrap();
    let page = doc.get_pages()[&1];
    let previous = Document::load_mem(&bytes).unwrap();
    assert_eq!(doc.get_object(page).unwrap(), previous.get_object(page).unwrap());
}

#[test]
fn hidden_layers_and_the_default_layer_stack_by_rank() {
    let mut stack = LayerStack::default();
    let hidden = stack.add("Hidden");
    stack.set_visible(hidden, false);
    let (base, top) = (on(LayerId::DEFAULT, 4.), on(hidden, -4.));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&top, &base], layers: Some(&stack), ..Default::default() });
    let mut expected = [base.id.to_nm(), top.id.to_nm()];
    if stack.rank(hidden) < stack.rank(LayerId::DEFAULT) { expected.reverse(); }
    assert_eq!(names(&bytes), expected);
}
