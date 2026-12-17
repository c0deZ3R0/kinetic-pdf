//! Check that editing a saved back clip doesn't bring it to the front.
//!
//! Exercises the app queue, unsaved PDFium render, save and reopen on a generated
//! drawing with a foreign annotation between the two clips.
//!
//! PATH: tests/clip_order.rs
//! CONSUMED BY: cargo test --test clip_order

mod common;

use eframe::{egui, App as _};
use gpu_lines::lopdf::{Document, Object};
use kinetic_pdf::{
    app::App,
    control::{self, Data, OperationStatus, Response},
};
use markup_model::{ClipArt, Geometry, Hit, Markup, MarkupKind, MarkupStore, Pt, ScaleStore, ZOrder};
use serde_json::{json, Value};
use std::{
    io::Cursor,
    path::Path,
    time::{Duration, Instant},
};

const OVERLAP: [f64; 2] = [213., 210.];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn clip(colour: &str, x: f64, z: i64) -> Markup {
    let source = common::build_pdf_with_first_page_content(&[0], &[None], &[], &format!("{colour} rg 0 0 20 20 re f\n"));
    let source = Document::load_mem(&source).unwrap();
    let art = gpu_lines::clip_page(&source, 1, gpu_lines::Matrix::IDENTITY, [20., 20.], &Default::default()).unwrap();
    let art = ClipArt::new(art.pdf, [20., 20.]);
    let corners = art.corners(Pt::new(x, 200.), Pt::new(1., 0.), Pt::new(0., 1.), 1.);
    let mut clip = Markup::new(0, MarkupKind::Clip, Geometry::Polygon { pts: corners, holes: vec![] });
    clip.meta.author = "Original".into();
    clip.extras.clip = Some(art);
    clip.extras.z = ZOrder(z);
    clip
}

fn fixture(back: &Markup, front: &Markup) -> Vec<u8> {
    let original = common::build_pdf(1, &[common::Spec::with_appearance(0, "Foreign highlight", common::YELLOW)]);
    let changes = pdf_io::write::Changes { markups: &[back, front], ..Default::default() };
    let bytes = pdf_io::append(original, &ScaleStore::default(), &changes, 0).unwrap();
    let mut doc = Document::load_mem(&bytes).unwrap();
    let page = doc.get_pages()[&1];
    let dict = doc.get_dictionary_mut(page).unwrap();
    let mut entries = dict.remove(b"Annots").unwrap().as_array().unwrap().clone();
    entries.swap(0, 1); // back, foreign, front; keep the foreign annotation's actual slot fixed
    let array = doc.add_object(Object::Array(entries));
    doc.get_dictionary_mut(page).unwrap().set("Annots", Object::Reference(array));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn assert_annotation_slots(doc: &Document, back: &str, front: &str) {
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let entries = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let dict = |i: usize| doc.dereference(&entries[i]).unwrap().1.as_dict().unwrap();
    let text = |i, key: &[u8]| gpu_lines::lopdf::decode_text_string(dict(i).get(key).unwrap()).unwrap();
    assert_eq!(text(0, b"NM"), back);
    assert_eq!(dict(1).get(b"Subtype").unwrap().as_name().unwrap(), b"Highlight");
    assert_eq!(text(1, b"Contents"), "Foreign highlight");
    assert_eq!(text(2, b"NM"), front);
}

fn assert_model_order(doc: &Document, back: &Markup, front: &Markup, author: &str) {
    let loaded = pdf_io::read(doc);
    let store = MarkupStore::bulk(loaded.markups, &loaded.scales);
    assert_eq!(store.get(back.id).unwrap().meta.author, author);
    assert_eq!(store.get(front.id).unwrap().meta.author, "Original");
    let ids: Vec<_> = store.stacked_measured(0, &loaded.layers).iter().map(|(m, _)| m.id).collect();
    assert_eq!(ids, [back.id, front.id]);
    // Same picker as app::measure::measurement_at_in; test a body hit, not a handle.
    let [x, y] = OVERLAP;
    assert_eq!(store.pick_in(0, Pt::new(x, y), 1., &loaded.layers), Some((front.id, Hit::Inside)));
}

struct Window {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
}

impl Window {
    fn new() -> Self {
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        Self { app, ctx, frame: eframe::Frame::_new_kittest() }
    }

    fn call(&mut self, command: Value) -> Response {
        let deadline = Instant::now() + Duration::from_secs(20);
        let started = command["command"].as_str().unwrap().to_owned();
        let mut command = command;
        loop {
            let target = if command["command"] == "poll_operation" { None } else { self.app.control_state().document };
            let request = control::Request {
                target,
                command: serde_json::from_value(command).unwrap(),
            };
            let ticket = self.app.control_client().submit(request, Duration::from_secs(15)).unwrap();
            let reply = loop {
                self.ctx.run_ui(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 900.))),
                    ..Default::default()
                }, |ui| self.app.ui(ui, &mut self.frame)).textures_delta.clear();
                if let Some(reply) = ticket.try_result() { break reply.unwrap(); }
                assert!(Instant::now() < deadline, "UI did not answer");
                std::thread::yield_now();
            };
            let Some(op) = &reply.operation else { return reply };
            match op.status {
                OperationStatus::Complete => return reply,
                OperationStatus::Pending => command = json!({"command":"poll_operation","id":op.id}),
                OperationStatus::Failed => panic!("{started} failed: {:?}", op.error),
            }
            assert!(Instant::now() < deadline, "operation did not finish");
        }
    }

    fn open(&mut self, path: &Path) {
        self.call(json!({"command":"open","path":path}));
    }

    fn assert_clips(&mut self, back: &str, front: &str, author: &str) {
        let response = self.call(json!({"command":"markups","request":{"operation":"list","page":1,"kinds":["clip"]}}));
        let Some(Data::Markups(control::markups::Reply::Listed { items, .. })) = response.data else { panic!("no markup list") };
        assert_eq!(items.len(), 2);
        assert_eq!(items.iter().find(|m| m.id == back).unwrap().author, author);
        assert_eq!(items.iter().find(|m| m.id == front).unwrap().author, "Original");
    }

    fn overlap(&mut self, include_unsaved: bool) -> [u8; 3] {
        let response = self.call(json!({"command":"render_page","page":1,"include_unsaved":include_unsaved,
            "region":{"left":195,"bottom":195,"right":233,"top":225}}));
        let Some(Data::Render(meta)) = response.data else { panic!("no render metadata") };
        let mut reader = png::Decoder::new(Cursor::new(response.image_png.unwrap())).read_info().unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        assert_eq!(reader.next_frame(&mut rgb).unwrap().color_type, png::ColorType::Rgb);
        let [a, b, c, d, e, f] = meta.pdf_to_pixel;
        let at = |[x, y]: [f64; 2]| {
            let column = (a * x + b * y + c).floor() as usize;
            let row = (d * x + e * y + f).floor() as usize;
            let i = 3 * (row * meta.size_px[0] as usize + column);
            <[u8; 3]>::try_from(&rgb[i..i + 3]).unwrap()
        };
        assert_eq!(at([204., 210.]), RED, "back clip still draws outside the overlap");
        assert_eq!(at([224., 210.]), BLUE, "front clip still draws outside the overlap");
        at(OVERLAP)
    }
}

#[test]
fn author_edit_preserves_the_back_clips_annotation_slot() {
    // Keep the private profile beside the test executable: on Windows the
    // build directory can load DLLs even when the system temp directory can't.
    let exe = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    // This executable runs one test in a private app profile. It never enrolls a window.
    for key in ["APPDATA", "LOCALAPPDATA"] {
        std::env::set_var(key, dir.path());
    }
    for key in ["KINETIC_PDF_CACHE", "KINETIC_PDF_HELPERS", "KINETIC_PDF_UPDATE"] {
        std::env::set_var(key, "0");
    }
    kinetic_pdf::worker::bind().unwrap();
    let (back, front) = (clip("1 0 0", 200., 1024), clip("0 0 1", 208., 2048));
    let (back_id, front_id) = (back.id.to_nm(), front.id.to_nm());
    let bytes = fixture(&back, &front);
    let original = Document::load_mem(&bytes).unwrap();
    assert_annotation_slots(&original, &back_id, &front_id);
    assert_model_order(&original, &back, &front, "Original");
    let path = dir.path().join("generated.pdf");
    std::fs::write(&path, &bytes).unwrap();

    let mut window = Window::new();
    window.open(&path);
    window.assert_clips(&back_id, &front_id, "Original");
    assert_eq!(window.overlap(false), BLUE);
    assert_eq!(window.overlap(true), BLUE);
    window.call(json!({"command":"markups","request":{"operation":"edit","items":[{"id":back_id,"author":"Edited"}]}}));
    window.assert_clips(&back_id, &front_id, "Edited");
    assert_eq!(window.overlap(false), BLUE, "the saved-only render still uses the original bytes");
    let unsaved = window.overlap(true);
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "preview is not a save");

    window.call(json!({"command":"save"}));
    let saved = std::fs::read(&path).unwrap();
    let after_save = window.overlap(false);
    // A fresh app and worker must reconstruct both original IDs from the PDF.
    drop(window);
    let mut reopened = Window::new();
    reopened.open(&path);
    reopened.assert_clips(&back_id, &front_id, "Edited");
    let after_reopen = reopened.overlap(false);
    let saved = Document::load_mem(&saved).unwrap();
    assert_model_order(&saved, &back, &front, "Edited");
    assert_eq!([unsaved, after_save, after_reopen], [BLUE; 3], "overlap RGB: unsaved, saved, reopened");
    assert_annotation_slots(&saved, &back_id, &front_id);
}
