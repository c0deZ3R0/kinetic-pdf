//! Z order persistence - exact integer ranks in /KPDF beside older files' real /Z.
//!
//! Checks that ranks read back exactly (including past 2^53), that a file
//! with only fractional or whole-number /Z reads in the order it always did,
//! that rewriting part of such a page keeps one consistent order, and that a
//! later /Z from an older version outranks a stale /ZOrder.
//!
//! PATH: crates/pdf-io/tests/zorder.rs
//! CONSUMED BY: cargo test -p pdf-io --test zorder

use markup_model::{Geometry, Markup, MarkupKind, MarkupStore, Pt, ScaleStore, ZOrder};
use pdf_content::fixtures::blank_page_pdf;
use pdf_content::lopdf::{Document, Object};
use pdf_io::write::{Changes, Removal};
use pdf_io::zorder::legacy;

const STRIDE: i64 = 1024;

fn line(z: i64) -> Markup {
    let mut m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(10., 10.), b: Pt::new(90., 90.) });
    m.extras.z = ZOrder(z);
    m
}

fn stacked(bytes: Vec<u8>, changes: &Changes) -> Vec<u8> {
    pdf_io::write::append_stacked(bytes, &ScaleStore::default(), changes, 1).unwrap()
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

fn read(bytes: &[u8]) -> Vec<Markup> {
    let read = pdf_io::read(&Document::load_mem(bytes).unwrap());
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    read.markups
}

/// The window's order once the file is opened again.
fn reopened(bytes: &[u8]) -> Vec<String> {
    let read = pdf_io::read(&Document::load_mem(bytes).unwrap());
    let store = MarkupStore::bulk(read.markups, &read.scales);
    store.stacked(0, &read.layers).iter().map(|m| m.id.to_nm()).collect()
}

fn rank_of(markups: &[Markup], m: &Markup) -> i64 {
    markups.iter().find(|r| r.id == m.id).unwrap().extras.z.0
}

/// `bytes` with each named annotation's /KPDF changed by `change`, saved as a
/// whole new file (as another writer might).
fn patched(bytes: &[u8], mut change: impl FnMut(&str, &mut pdf_content::lopdf::Dictionary)) -> Vec<u8> {
    let mut doc = Document::load_mem(bytes).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let ids: Vec<_> = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap().iter().map(|e| e.as_reference().unwrap()).collect();
    for id in ids {
        let dict = doc.get_dictionary_mut(id).unwrap();
        let nm = pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap();
        change(&nm, dict.get_mut(b"KPDF").unwrap().as_dict_mut().unwrap());
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// The /KPDF value of `key` as the file holds it, for the annotation named `nm`.
fn raw(bytes: &[u8], nm: &str, key: &[u8]) -> Option<Object> {
    let doc = Document::load_mem(bytes).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let entries = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap();
    entries.iter().find_map(|e| {
        let dict = doc.dereference(e).unwrap().1.as_dict().unwrap();
        (pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap() == nm).then(|| {
            dict.get(b"KPDF").unwrap().as_dict().unwrap().get(key).ok().cloned()
        })
    }).flatten()
}

/// A page as an older version left it: only real /Z, with `z` for each.
fn legacy_page(markups: &[(&Markup, f32)]) -> Vec<u8> {
    let refs: Vec<&Markup> = markups.iter().map(|(m, _)| *m).collect();
    let bytes = pdf_io::append(blank_page_pdf(100, 100), &ScaleStore::default(), &Changes { markups: &refs, ..Default::default() }, 1).unwrap();
    patched(&bytes, |nm, kpdf| {
        kpdf.remove(b"ZOrder");
        kpdf.remove(b"Z");
        let (_, z) = markups.iter().find(|(m, _)| m.id.to_nm() == nm).unwrap();
        if *z != 0.0 {
            kpdf.set("Z", Object::Real(*z));
        }
    })
}

#[test]
fn an_older_files_fractional_and_whole_z_read_exactly_and_in_order() {
    let (a, b, c, d, e) = (line(0), line(0), line(0), line(0), line(0));
    let reals = [(&a, -2.5f32), (&b, 0.0), (&c, 0.25), (&d, 0.5), (&e, 3.0)];
    // Written front to back, so the file's order isn't the answer.
    let reversed: Vec<_> = reals.iter().rev().copied().collect();
    let bytes = legacy_page(&reversed);
    // lopdf writes a whole-number real without a point: it comes back an integer.
    assert_eq!(raw(&bytes, &e.id.to_nm(), b"Z"), Some(Object::Integer(3)));
    assert_eq!(raw(&bytes, &c.id.to_nm(), b"Z"), Some(Object::Real(0.25)));

    let back = read(&bytes);
    for (m, z) in reals {
        assert_eq!(rank_of(&back, m), legacy(z), "{z}");
    }
    let expected: Vec<String> = [&a, &b, &c, &d, &e].iter().map(|m| m.id.to_nm()).collect();
    assert_eq!(reopened(&bytes), expected);
}

#[test]
fn rewriting_part_of_an_older_page_keeps_one_order() {
    let (a, b, c) = (line(0), line(0), line(0));
    let bytes = legacy_page(&[(&c, 0.75), (&b, 0.5), (&a, 0.25)]);
    let back = read(&bytes);

    // Edit b alone, as read: only it gains /ZOrder; a and c keep their old /Z.
    let mut b2 = back.iter().find(|m| m.id == b.id).unwrap().clone();
    b2.meta.author = "Edited".into();
    let removed = [Removal { page: 0, nm: b.id.to_nm() }];
    let bytes = stacked(bytes, &Changes { markups: &[&b2], removed: &removed, ..Default::default() });
    let expected = [a.id.to_nm(), b.id.to_nm(), c.id.to_nm()];
    assert_eq!(names(&bytes), expected);
    assert_eq!(reopened(&bytes), expected);
    assert_eq!(raw(&bytes, &a.id.to_nm(), b"ZOrder"), None, "a was not rewritten");
    assert!(raw(&bytes, &b.id.to_nm(), b"ZOrder").is_some());
    let back = read(&bytes);
    assert_eq!([rank_of(&back, &a), rank_of(&back, &b), rank_of(&back, &c)], [legacy(0.25), legacy(0.5), legacy(0.75)]);

    // A new markup between two old ones, at a rank no real maps to.
    let (za, zb) = (legacy(0.25), legacy(0.5));
    let between = line(za + (zb - za) / 2 + 1);
    let bytes = stacked(bytes, &Changes { markups: &[&between], ..Default::default() });
    let expected = [a.id.to_nm(), between.id.to_nm(), b.id.to_nm(), c.id.to_nm()];
    assert_eq!(names(&bytes), expected);
    assert_eq!(reopened(&bytes), expected);
    assert_eq!(rank_of(&read(&bytes), &between), between.extras.z.0);
}

#[test]
fn an_older_versions_later_z_outranks_a_stale_rank() {
    let (a, b, c) = (line(STRIDE), line(2 * STRIDE + STRIDE / 2), line(3 * STRIDE));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&c, &a, &b], ..Default::default() });
    assert_eq!(reopened(&bytes), [a.id.to_nm(), b.id.to_nm(), c.id.to_nm()]);

    // A version that knows only /Z keeps /ZOrder as an unknown key, but writes
    // its own /Z: here it brings a to the front (its max + 1) and sends c to 0.
    let bytes = patched(&bytes, |nm, kpdf| {
        if nm == a.id.to_nm() {
            kpdf.set("Z", Object::Real(1.0));
        } else if nm == c.id.to_nm() {
            kpdf.remove(b"Z");
        }
    });
    let back = read(&bytes);
    assert_eq!(rank_of(&back, &a), legacy(1.0));
    assert_eq!(rank_of(&back, &b), b.extras.z.0, "untouched, still exact");
    assert_eq!(rank_of(&back, &c), 0);
    let expected = [c.id.to_nm(), b.id.to_nm(), a.id.to_nm()];
    assert_eq!(reopened(&bytes), expected);
    // Writing the page again orders it the same way.
    let n = line(STRIDE);
    let bytes = stacked(bytes, &Changes { markups: &[&n], ..Default::default() });
    assert_eq!(names(&bytes), [c.id.to_nm(), n.id.to_nm(), b.id.to_nm(), a.id.to_nm()]);
}

#[test]
fn older_readers_see_the_same_order_in_z() {
    let ranks = [-3 * STRIDE, -STRIDE / 2, 0, STRIDE / 2, STRIDE, 7 * STRIDE + 3, 1 << 30, (1 << 40) + 5, (1 << 53) + 1];
    let markups: Vec<Markup> = ranks.iter().map(|&z| line(z)).collect();
    let refs: Vec<&Markup> = markups.iter().rev().collect();
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &refs, ..Default::default() });
    // What a version reading only /Z sees: never out of order.
    let old: Vec<f32> = markups.iter().map(|m| match raw(&bytes, &m.id.to_nm(), b"Z") {
        None => 0.0,
        Some(Object::Real(r)) => r,
        Some(Object::Integer(i)) => i as f32,
        Some(other) => panic!("{other:?}"),
    }).collect();
    assert!(old.windows(2).all(|w| w[0] <= w[1]), "{old:?}");
    // And on the stride, exactly the rank.
    assert_eq!(legacy(old[4]), STRIDE);
    assert_eq!(legacy(old[0]), -3 * STRIDE);
    // Ranks that fit 32 bits are plain integers; 0 writes neither key.
    assert_eq!(raw(&bytes, &markups[4].id.to_nm(), b"ZOrder"), Some(Object::Integer(STRIDE)));
    assert_eq!(raw(&bytes, &markups[2].id.to_nm(), b"ZOrder"), None);
    assert_eq!(raw(&bytes, &markups[2].id.to_nm(), b"Z"), None);
    for m in &markups {
        assert_eq!(rank_of(&read(&bytes), m), m.extras.z.0);
    }
}

#[test]
fn ranks_past_2_pow_53_are_exact_and_ordered() {
    let base = 1i64 << 53;
    let (a, c) = (line(base + 1), line(base + 3));
    let (low, high) = (line(i64::MIN + 1), line(i64::MAX));
    let bytes = stacked(blank_page_pdf(100, 100), &Changes { markups: &[&high, &c, &a, &low], ..Default::default() });
    assert_eq!(names(&bytes), [low.id.to_nm(), a.id.to_nm(), c.id.to_nm(), high.id.to_nm()]);
    let back = read(&bytes);
    for m in [&a, &c, &low, &high] {
        assert_eq!(rank_of(&back, m), m.extras.z.0);
    }
    // Too large for 32 bits, which PDFium can't keep as an integer: decimal text.
    assert!(matches!(raw(&bytes, &a.id.to_nm(), b"ZOrder"), Some(Object::String(..))));

    // A neighbour no f64 tells apart from a or c goes between them.
    let b = line(base + 2);
    let bytes = stacked(bytes, &Changes { markups: &[&b], ..Default::default() });
    let expected = [low.id.to_nm(), a.id.to_nm(), b.id.to_nm(), c.id.to_nm(), high.id.to_nm()];
    assert_eq!(names(&bytes), expected);
    assert_eq!(reopened(&bytes), expected);
    assert_eq!(rank_of(&read(&bytes), &b), base + 2);
}
