//! Print stacking - markups print and save in the order the window draws them.
//!
//! Builds a legend like the one reported (a filled panel, a filled title band
//! over it, three text boxes and three lines) through `Session` commands and
//! writes it with the save plan, `Session::changes` then `annots::save`, which
//! is what saves, print previews and printing use. Each output is checked
//! three ways: Kinetic's annotations sit in `/Annots` back to front as
//! `MarkupStore::stacked` orders them, a foreign annotation keeps its index,
//! and PDFium's render shows the text and lines over the fills. Repeated after
//! edits to saved markups, after a save and reopen, and across layers.
//!
//! PATH: tests/print_stacking.rs
//! CONSUMED BY: cargo test --test print_stacking

mod common;

use kinetic_pdf::session::{Command, Session};
use kinetic_pdf::{annots, layering, worker};
use markup_model::{Geometry, HAlign, LayerId, Markup, MarkupId, MarkupKind, Pt, RunFormat, ScaleStore, TextBox, ZOrder};
use pdf_content::lopdf::{decode_text_string, dictionary, Document, Object};

const AUTHOR: &str = "tester";
/// The model's spacing between neighbouring ranks.
const STRIDE: i64 = 1024;

/// The rank `z` strides up the stack.
fn rank(z: f64) -> ZOrder {
    ZOrder((z * STRIDE as f64) as i64)
}
/// Output pixels per PDF point.
const SCALE: f32 = 2.0;
const PAGE_HEIGHT: f64 = 792.0;

const PANEL: [f32; 3] = [0.6, 0.8, 1.0];
const PANEL_EDITED: [f32; 3] = [0.7, 1.0, 0.7];
const BAND: [f32; 3] = [1.0, 0.8, 0.3];
const EDGE: [f32; 3] = [0.2, 0.2, 0.2];
/// Points only the panel covers, and only the band (over the panel).
const PANEL_ONLY: [f64; 2] = [545.0, 165.0];
const BAND_ONLY: [f64; 2] = [555.0, 330.0];
/// Where the foreign link sits in `/Annots` in the reopened file.
const FOREIGN_AT: usize = 4;

/// The reported legend, as markups on page 0 of a letter page.
struct Legend {
    panel: MarkupId,
    band: MarkupId,
    title: MarkupId,
    labels: [MarkupId; 2],
    lines: [MarkupId; 3],
    /// In the order they are made, which is deliberately not the order the
    /// window draws them in (their `z`, back to front).
    markups: Vec<Markup>,
}

fn boxed(kind: MarkupKind, [l, b, r, t]: [f64; 4]) -> Markup {
    Markup::new(0, kind, Geometry::Polygon { pts: vec![Pt::new(l, b), Pt::new(r, b), Pt::new(r, t), Pt::new(l, t)], holes: vec![] })
}

fn fill(corners: [f64; 4], colour: [f32; 3], z: f64) -> Markup {
    let mut m = boxed(MarkupKind::Box, corners);
    m.style.fill = Some(colour);
    m.style.fill_opacity = 1.0;
    m.style.stroke = EDGE;
    m.style.width = 1.0;
    m.extras.z = rank(z);
    m
}

fn text(corners: [f64; 4], words: &str, z: f64) -> Markup {
    let mut m = boxed(MarkupKind::Text, corners);
    m.extras.text = Some(TextBox::plain(words, &RunFormat::default(), HAlign::Left));
    // No border, so only the words differ from what's behind the box.
    m.style.width = 0.0;
    m.extras.z = rank(z);
    m
}

fn line(y: f64, colour: [f32; 3], z: f64) -> Markup {
    let mut m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(315.0, y), b: Pt::new(365.0, y) });
    m.style.stroke = colour;
    m.style.width = 3.0;
    m.extras.z = rank(z);
    m
}

impl Legend {
    fn new() -> Legend {
        let markups = vec![
            line(290.0, [0.85, 0.1, 0.1], 6.0),
            text([380.0, 280.0, 550.0, 300.0], "Boundary", 2.0),
            fill([300.0, 310.0, 560.0, 350.0], BAND, 1.0),
            line(250.0, [0.1, 0.6, 0.1], 3.0),
            text([310.0, 316.0, 540.0, 346.0], "LEGEND", 7.0),
            fill([300.0, 150.0, 560.0, 350.0], PANEL, 0.0),
            text([380.0, 240.0, 550.0, 260.0], "Drainage", 5.0),
            line(210.0, [0.1, 0.1, 0.1], 4.0),
        ];
        let id: Vec<MarkupId> = markups.iter().map(|m| m.id).collect();
        Legend { panel: id[5], band: id[2], title: id[4], labels: [id[1], id[6]], lines: [id[0], id[3], id[7]], markups }
    }

    fn set(&mut self, id: MarkupId, change: impl FnOnce(&mut Markup)) {
        change(self.markups.iter_mut().find(|m| m.id == id).unwrap());
    }

    /// The IDs by `z`, back first: the window's order when all are on one layer.
    fn by_z(&self) -> Vec<MarkupId> {
        let mut sorted: Vec<&Markup> = self.markups.iter().collect();
        sorted.sort_by(|a, b| a.extras.z.cmp(&b.extras.z));
        sorted.iter().map(|m| m.id).collect()
    }

    /// Puts each on the page with the `z` it has. `ChangeMeasure` is the
    /// command restacking ends in; `AddMeasure` would put each in front.
    fn add_to(&self, session: &mut Session) {
        for m in &self.markups {
            session.apply(Command::ChangeMeasure(Box::new(m.clone())));
        }
    }
}

fn save_doc(doc: &mut Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// One letter page of text whose `/Annots` holds a link another program
/// wrote: no /NM, nothing of Kinetic's.
fn source() -> Vec<u8> {
    let mut doc = Document::load_mem(&common::build_pdf(1, &[])).unwrap();
    let link = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![Object::Integer(20), Object::Integer(20), Object::Integer(120), Object::Integer(40)],
        "Border" => vec![Object::Integer(0), Object::Integer(0), Object::Integer(0)],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/") },
    });
    let page = doc.get_pages()[&1];
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(link)]);
    save_doc(&mut doc)
}

fn annots_of(doc: &Document) -> Vec<Object> {
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap().clone()
}

/// Kinetic's markups in `/Annots` order, and the indices of everything else.
fn annotations(doc: &Document) -> (Vec<MarkupId>, Vec<usize>) {
    let (mut ours, mut foreign) = (Vec::new(), Vec::new());
    for (i, entry) in annots_of(doc).iter().enumerate() {
        let dict = doc.dereference(entry).unwrap().1.as_dict().unwrap();
        let nm = dict.get(b"NM").ok().and_then(|nm| decode_text_string(nm).ok());
        match nm.as_deref().and_then(MarkupId::from_nm) {
            Some(id) => ours.push(id),
            None => foreign.push(i),
        }
    }
    (ours, foreign)
}

/// What print preview and printing draw from: the unsaved plan written over
/// `file` as `annots::save` writes it, without saving.
fn printed(session: &Session, file: &[u8]) -> Vec<u8> {
    annots::save(worker::bind().unwrap(), file, &session.changes(AUTHOR.into())).unwrap().bytes
}

/// A save as the app makes one: `begin_save`, `annots::save`, then `saved`
/// with what pdfium reads back of the older kinds (none here). The new file.
fn save(session: &mut Session, file: &[u8]) -> Vec<u8> {
    let changes = session.begin_save(AUTHOR.into()).expect("something to save");
    let saved = annots::save(worker::bind().unwrap(), file, &changes).unwrap();
    let pages: Vec<usize> = saved.redrawn.iter().copied().collect();
    assert!(session.saved(&pages, Vec::new(), Vec::new()), "the save matches what was written");
    assert!(!session.is_dirty());
    saved.bytes
}

/// A fresh session holding what `bytes` holds, read as opening a file does.
fn reopen(bytes: &[u8]) -> Session {
    let read = pdf_io::read(&Document::load_mem(bytes).unwrap());
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    let mut session = Session::default();
    session.load_scales(read.scales);
    session.load_layers(read.layers);
    session.load_measures(read.markups);
    session
}

fn edit(session: &mut Session, id: MarkupId, change: impl FnOnce(&mut Markup)) {
    let mut m = session.measures().get(id).unwrap().clone();
    change(&mut m);
    session.apply(Command::ChangeMeasure(Box::new(m)));
    assert!(session.is_dirty());
}

fn moved(m: &mut Markup, dx: f64, dy: f64) {
    let Geometry::Polygon { pts, .. } = &mut m.geometry else { panic!("a box") };
    for p in pts {
        *p = Pt::new(p.x + dx, p.y + dy);
    }
}

fn window_order(session: &Session) -> Vec<MarkupId> {
    session.measures().stacked(0, session.layers()).iter().map(|m| m.id).collect()
}

/// Page 0 as PDFium draws it with its annotations, as printing does.
struct Render {
    width: usize,
    rgba: Vec<u8>,
}

impl Render {
    fn of(bytes: &[u8]) -> Render {
        let pdfium = worker::bind().unwrap();
        let doc = pdfium.load_pdf_from_byte_slice(bytes, None).unwrap();
        let ([width, _], rgba) = annots::render_page(&doc, 0, SCALE).unwrap();
        Render { width, rgba }
    }

    fn pixel(&self, column: usize, row: usize) -> [u8; 3] {
        let i = 4 * (row * self.width + column);
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2]]
    }

    fn at(&self, [x, y]: [f64; 2]) -> [u8; 3] {
        let s = f64::from(SCALE);
        self.pixel((x * s) as usize, ((PAGE_HEIGHT - y) * s) as usize)
    }
}

fn rgb(colour: [f32; 3]) -> [u8; 3] {
    colour.map(|v| (v * 255.0).round() as u8)
}

fn near(a: [u8; 3], b: [u8; 3], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tolerance)
}

fn bounds(m: &Markup) -> [f64; 4] {
    let Geometry::Polygon { pts, .. } = &m.geometry else { panic!("a box") };
    pts.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |[l, b, r, t], p| [l.min(p.x), b.min(p.y), r.max(p.x), t.max(p.y)])
}

/// Checks `bytes`, written from `session`'s plan, against the window: the
/// order of `/Annots`, the foreign link's slot, and what PDFium draws.
fn assert_prints_like_window(bytes: &[u8], session: &Session, foreign_at: usize, when: &str) {
    let doc = Document::load_mem(bytes).unwrap();
    let (ours, foreign) = annotations(&doc);
    assert_eq!(foreign, [foreign_at], "{when}: the foreign link keeps its slot in /Annots");
    assert_eq!(ours, window_order(session), "{when}: Kinetic's annotations in /Annots, back to front as the window draws them");

    let render = Render::of(bytes);
    let stacked = session.measures().stacked(0, session.layers());
    // The colour the frontmost fill gives a point, as the window shows it.
    let fill_at = |[x, y]: [f64; 2]| {
        let covering = stacked.iter().filter(|m| m.kind == MarkupKind::Box && m.style.fill.is_some()).filter(|m| {
            let [l, b, r, t] = bounds(m);
            (l..=r).contains(&x) && (b..=t).contains(&y)
        });
        covering.last().map_or([255; 3], |m| rgb(m.style.fill.unwrap()))
    };
    for point in [PANEL_ONLY, BAND_ONLY] {
        let (got, want) = (render.at(point), fill_at(point));
        assert!(near(got, want, 3), "{when}: fill at {point:?} is {got:?}, not {want:?}");
    }
    for m in stacked.iter().filter(|m| m.kind == MarkupKind::Line) {
        let Geometry::Line { a, b } = &m.geometry else { panic!("a line") };
        let middle = [(a.x + b.x) / 2.0, (a.y + b.y) / 2.0];
        let (got, want) = (render.at(middle), rgb(m.style.stroke));
        assert!(near(got, want, 40), "{when}: line at {middle:?} drew {got:?}, not its {want:?}: something covers it");
    }
    for m in stacked.iter().filter(|m| m.kind == MarkupKind::Text) {
        let [l, b, r, t] = bounds(m);
        let behind = fill_at([(l + r) / 2.0, (b + t) / 2.0]);
        let s = f64::from(SCALE);
        let (columns, rows) = (((l + 1.0) * s) as usize..((r - 1.0) * s) as usize, ((PAGE_HEIGHT - t + 1.0) * s) as usize..((PAGE_HEIGHT - b - 1.0) * s) as usize);
        let inked = rows
            .flat_map(|row| columns.clone().map(move |column| (column, row)))
            .filter(|&(column, row)| {
                let p = render.pixel(column, row);
                p.iter().zip(behind).map(|(x, y)| u32::from(x.abs_diff(y))).sum::<u32>() > 90
            })
            .count();
        let words = m.extras.text.as_ref().unwrap().text();
        assert!(inked >= 20, "{when}: text box {words:?} shows only {inked} pixels of ink over {behind:?}: a fill covers it");
    }
}

#[test]
fn repeated_moves_survive_incremental_saves_and_reopens() {
    let mut session = Session::default();
    let mut file = source();
    let mut expected = Vec::new();
    for y in [200., 220., 240., 260.] {
        let m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(10., y), b: Pt::new(90., y) });
        expected.push(m.id);
        session.apply(Command::AddMeasure(Box::new(m)));
    }
    // Repeatedly halve the same gap above a non-zero rank. Cross several
    // rebalances, also saving when the gap is down to one integer.
    for step in 1..=60 {
        let command = layering::restack(&session, &[expected[3]], markup_model::Restack::Backward).unwrap();
        session.apply(command);
        expected.swap(2, 3);
        assert_eq!(window_order(&session), expected);
        if step % 5 == 0 {
            file = save(&mut session, &file);
            assert_eq!(annotations(&Document::load_mem(&file).unwrap()), (expected.clone(), vec![0]));
            let before: Vec<_> = expected.iter().map(|id| session.measures().get(*id).unwrap().extras.z).collect();
            session = reopen(&file);
            assert!(!session.is_dirty());
            assert_eq!(window_order(&session), expected);
            for (id, rank) in expected.iter().zip(before) {
                assert_eq!(session.measures().get(*id).unwrap().extras.z, rank);
            }
        }
    }
}

#[test]
fn an_unsaved_legend_prints_in_the_windows_order() {
    let file = source();
    let legend = Legend::new();
    let mut session = Session::default();
    legend.add_to(&mut session);
    assert_eq!(window_order(&session), legend.by_z(), "the window draws by z on one layer");
    assert_eq!(window_order(&session)[..2], [legend.panel, legend.band]);
    assert_prints_like_window(&printed(&session, &file), &session, 0, "unsaved");
}

#[test]
fn editing_saved_markups_keeps_the_windows_order() {
    let legend = Legend::new();
    let mut session = Session::default();
    legend.add_to(&mut session);
    let file = save(&mut session, &source());
    assert_prints_like_window(&file, &session, 0, "first save");

    // Rewriting the panel must not bring it in front of everything.
    edit(&mut session, legend.panel, |m| m.style.fill = Some(PANEL_EDITED));
    assert_prints_like_window(&printed(&session, &file), &session, 0, "panel restyled, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, 0, "panel restyled, saved");

    edit(&mut session, legend.band, |m| m.style.fill = Some([1.0, 0.7, 0.4]));
    assert_prints_like_window(&printed(&session, &file), &session, 0, "band restyled, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, 0, "band restyled, saved");

    // A text box in the middle of the order, and the frontmost one.
    edit(&mut session, legend.labels[0], |m| moved(m, 2.0, 1.0));
    assert_prints_like_window(&printed(&session, &file), &session, 0, "label moved, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, 0, "label moved, saved");
    edit(&mut session, legend.title, |m| m.extras.text = Some(TextBox::plain("KEY", &RunFormat::default(), HAlign::Left)));
    edit(&mut session, legend.lines[1], |m| m.style.stroke = [0.1, 0.3, 0.9]);
    assert_prints_like_window(&printed(&session, &file), &session, 0, "title and line edited, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, 0, "title and line edited, saved");
}

/// A file an older version saved: the legend written front to back, the
/// reverse of the window's order, with another program's link among them.
fn saved_out_of_order(legend: &Legend) -> Vec<u8> {
    let order = legend.by_z();
    let refs: Vec<&Markup> = order.iter().rev().map(|id| legend.markups.iter().find(|m| m.id == *id).unwrap()).collect();
    let changes = pdf_io::write::Changes { markups: &refs, ..Default::default() };
    let bytes = pdf_io::append(source(), &ScaleStore::default(), &changes, 0).unwrap();
    let mut doc = Document::load_mem(&bytes).unwrap();
    let mut entries = annots_of(&doc);
    let link = entries.remove(0);
    entries.insert(FOREIGN_AT, link);
    let page = doc.get_pages()[&1];
    doc.get_dictionary_mut(page).unwrap().set("Annots", Object::Array(entries));
    let bytes = save_doc(&mut doc);
    let (ours, foreign) = annotations(&Document::load_mem(&bytes).unwrap());
    assert_eq!(foreign, [FOREIGN_AT]);
    assert_eq!(ours.len(), legend.markups.len());
    bytes
}

#[test]
fn a_reopened_file_prints_in_the_windows_order_after_edits() {
    let legend = Legend::new();
    let file = saved_out_of_order(&legend);
    let mut session = reopen(&file);
    assert_eq!(window_order(&session), legend.by_z(), "the window's order comes from z, not the file's order");

    edit(&mut session, legend.labels[1], |m| m.extras.text = Some(TextBox::plain("Drains", &RunFormat::default(), HAlign::Left)));
    assert_prints_like_window(&printed(&session, &file), &session, FOREIGN_AT, "reopened, label edited, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, FOREIGN_AT, "reopened, label edited, saved");

    // A fresh window on the saved file draws the same order, and keeps it.
    let mut fresh = reopen(&file);
    assert_eq!(window_order(&fresh), window_order(&session), "the saved file reopens in the same window order");
    edit(&mut fresh, legend.panel, |m| m.style.fill = Some(PANEL_EDITED));
    assert_prints_like_window(&printed(&fresh, &file), &fresh, FOREIGN_AT, "reopened again, panel restyled, unsaved");
    let file = save(&mut fresh, &file);
    assert_prints_like_window(&file, &fresh, FOREIGN_AT, "reopened again, panel restyled, saved");
    edit(&mut fresh, legend.title, |m| moved(m, -2.0, 1.0));
    let file = save(&mut fresh, &file);
    assert_prints_like_window(&file, &fresh, FOREIGN_AT, "reopened again, title moved, saved");
    assert_eq!(window_order(&reopen(&file)), window_order(&fresh));
}

#[test]
fn layer_rank_outranks_z_in_print_as_in_the_window() {
    let mut legend = Legend::new();
    let mut session = Session::default();
    let (command, labels) = layering::add(&session, "Labels");
    session.apply(command);
    assert_ne!(labels, LayerId::DEFAULT);
    // Words and lines on the front layer with low z; fills behind with high z.
    let front: Vec<MarkupId> = legend.markups.iter().filter(|m| m.kind != MarkupKind::Box).map(|m| m.id).collect();
    for (id, z) in front.iter().zip([3.0, 0.0, 5.0, 1.0, 4.0, 2.0]) {
        legend.set(*id, |m| {
            m.layer = labels;
            m.extras.z = rank(z);
        });
    }
    legend.set(legend.panel, |m| m.extras.z = rank(10.0));
    legend.set(legend.band, |m| m.extras.z = rank(11.0));
    legend.add_to(&mut session);
    let order = window_order(&session);
    assert_eq!(order[..2], [legend.panel, legend.band], "the window draws the back layer first, whatever the z");
    assert_ne!(order, legend.by_z(), "z alone would put the fills in front");

    assert_prints_like_window(&printed(&session, &source()), &session, 0, "layers, unsaved");
    let file = save(&mut session, &source());
    assert_prints_like_window(&file, &session, 0, "layers, saved");
    edit(&mut session, legend.band, |m| m.style.fill = Some([1.0, 0.7, 0.4]));
    assert_prints_like_window(&printed(&session, &file), &session, 0, "layers, band restyled, unsaved");
    let file = save(&mut session, &file);
    assert_prints_like_window(&file, &session, 0, "layers, band restyled, saved");
    let reopened = reopen(&file);
    assert_eq!(window_order(&reopened), window_order(&session), "layers and z survive the save");
}
