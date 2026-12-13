//! Issue 10 - exercise the real viewport after deleting unsaved sheets.
//!
//! Headless egui frames use pointer/key input, distinct worker replies and a temporary
//! thumbnail cache; no GL context or PDFium worker is required for the assertions.
//!
//! PATH: src/app/sheet_deletion_tests.rs
//! CONSUMED BY: app::gpu unit tests (also inspects thumbnail reader results).

use std::sync::mpsc;

use super::{Job, PageDrawing, Reader, Thumbnails};
use crate::app::{arrange::SheetAction, tests::{app_with_a_document, HeadlessOutput}, *};

const GENERATION: u64 = 2;
const PAGES: usize = 10;
const BOUNDS: PdfBox = PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 };

struct View {
    app: App,
    ctx: egui::Context,
    replies: mpsc::Sender<Reply>,
    requests: mpsc::Receiver<Request>,
    time: f64,
}

impl View {
    fn new() -> Self {
        let (mut app, ctx) = app_with_a_document();
        let (replies, rx) = mpsc::channel();
        let (tx, requests) = mpsc::channel();
        app.rx = rx;
        app.tx = tx;
        app.generation = GENERATION;
        app.side_by_side = false;
        let snapshot = crate::document::Snapshot::new(b"sheet deletion fixture".to_vec());
        let file = snapshot.file();
        replies.send(Reply::Opened {
            generation: GENERATION, path: PathBuf::from("sheet-deletion-test.pdf"), snapshot,
            page_sizes: vec![[BOUNDS.right, BOUNDS.top]; PAGES], page_labels: vec![None; PAGES],
        }).unwrap();
        replies.send(Reply::SignatureDiscovery {
            generation: GENERATION, file,
            discovery: crate::domain::SignatureDiscovery::NoSignaturesDetected,
        }).unwrap();
        app.drain_replies(&ctx);
        Self { app, ctx, replies, requests, time: 0.0 }
    }

    fn frame(&mut self, sheet: usize, sorting: bool) -> HeadlessOutput {
        self.draw(sheet, sorting, false)
    }

    fn draw(&mut self, sheet: usize, sorting: bool, idle: bool) -> HeadlessOutput {
        self.draw_with_input(sheet, sorting, idle, Vec::new())
    }

    fn draw_with_input(&mut self, sheet: usize, sorting: bool, idle: bool, events: Vec<egui::Event>) -> HeadlessOutput {
        self.app.zoom = if sorting { 0.2 } else { 1.0 };
        self.time += 1.0;
        // Isolate the visible-page path unless testing idle prefetch.
        self.app.last_view = None;
        self.app.last_zoom = self.app.zoom;
        self.app.zoom_changed_at = if idle { 0.0 } else { self.time };
        let size = vec2(640.0, 120.0);
        let layout = self.app.layout_for_view(self.app.doc.as_ref().unwrap(), size);
        let viewport = Rect::from_min_size(pos2(0.0, layout.tops[sheet] + 1.0), size);
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(size.x, 10_000.0))),
            time: Some(self.time), events, ..Default::default()
        };
        let output = HeadlessOutput(self.ctx.run_ui(raw, |ui| {
            if sorting {
                self.app.draw_sheets(ui, viewport, &layout);
                self.app.sheet_keys(ui.ctx());
            }
            else { self.app.draw_pages(ui, viewport, &layout); }
        }));
        assert_eq!(self.app.current_page, sheet);
        output
    }

    fn delete(&mut self, deleted: &[usize]) {
        let order = &mut self.app.doc.as_mut().unwrap().arrange;
        for (i, &sheet) in deleted.iter().enumerate() {
            order.click(sheet, i != 0, false);
        }
        self.app.act_on_sheets(SheetAction::Delete);
    }

    fn render_request(&self, page: usize) -> Option<f32> {
        self.requests.try_iter().find_map(|request| match request {
            Request::Render { generation: GENERATION, page: requested, scale } if requested == page => Some(scale),
            _ => None,
        })
    }

    fn page_reply(&self, generation: u64, page: usize, scale: f32, handle: TextureHandle) {
        self.replies.send(Reply::Rendered {
            generation, page, scale, texture: handle, complete: true, slow: false, annotations: true,
        }).unwrap();
    }

    fn highlight_reply(&self, generation: u64, page: usize, colour: [f32; 3]) {
        self.replies.send(Reply::Highlights { generation, highlights: vec![Highlight {
            key: Some(crate::domain::AnnotKey { page, index: 0 }), page,
            quads: vec![PdfBox { left: 12.0 + page as f32 * 20.0, right: 32.0 + page as f32 * 20.0, bottom: 742.0, top: 780.0 }],
            color: colour, comment: format!("source {page}"), author: String::new(), snippet: String::new(),
        }], markups: vec![], geometry: vec![(page, PageGeometry { rotation: 0, bounds: BOUNDS })], done: false }).unwrap();
    }
}

fn texture(ctx: &egui::Context, name: &str) -> TextureHandle {
    ctx.load_texture(name, egui::ColorImage::filled([2, 2], Color32::WHITE), Default::default())
}

fn painted(output: &HeadlessOutput, id: TextureId, color: Option<Color32>) -> bool {
    output.shapes.iter().any(|shape| match &shape.shape {
        Shape::Mesh(mesh) => mesh.texture_id == id && color.is_none_or(|c| mesh.vertices.iter().all(|v| v.color == c)),
        _ => false,
    })
}

#[test]
fn issue_10_normal_view_reads_the_unseen_successors_thumbnail_from_disk() {
    let mut view = View::new();
    // Pick the first sheet and delete it using the sorter before attaching
    // the disk reader, so its requests can't mask the normal viewer's lookup.
    drop(view.frame(0, true));
    let pos = view.app.page_rects[&0].center();
    for pressed in [true, false] {
        drop(view.draw_with_input(0, true, false, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
        }]));
    }
    assert!(view.app.doc.as_ref().unwrap().arrange.is_selected(0));
    drop(view.draw_with_input(0, true, false, vec![egui::Event::Key {
        key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Default::default(),
    }]));
    assert_eq!(view.app.doc.as_ref().unwrap().sheet_file_page(0), Some(1));
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(Cache::open(dir.path(), cache::DEFAULT_LIMIT).unwrap());
    let doc = view.app.doc.as_mut().unwrap();
    let file = doc.snapshot.file();
    let removed = vec![255, 0, 0, 255];
    let successor = vec![0, 255, 0, 255];
    cache.store(cache::Key::thumbnail(file, 0), [1, 1], removed);
    cache.store(cache::Key::thumbnail(file, 1), [1, 1], successor.clone());
    cache.flush();
    doc.render.thumbs = Thumbnails::spawn(Some(cache), file, view.ctx.clone());

    // Normal page view, not the sheet sorter or Rendered reply's thumbnail
    // shortcut. With no full render yet, this frame requests only its own thumb.
    drop(view.frame(0, false));
    assert_eq!(view.app.wanted.lock().unwrap().pages, vec![1]);
    assert!(view.render_request(1).is_some());
    let doc = view.app.doc.as_mut().unwrap();
    let result = doc.render.thumbs.as_ref().unwrap().results.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(result, (1, [1, 1], successor), "visible slot 0 is file page 1; thumbnail lookup must not read deleted file page 0");
    // The headless fixture has no GL renderer to upload disk replies. Insert
    // the returned pixels as the receive path would, then draw the fallback.
    let thumb = crate::worker::make_texture(&view.ctx, "successor".into(), result.1, &result.2);
    doc.render.thumbnails.insert(result.0, Thumbnail { handle: thumb.clone(), used: 0.0 });
    assert!(painted(&view.frame(0, false), thumb.id(), None));
}

#[test]
fn issue_10_idle_thumbnail_prefetch_uses_the_visible_file_page_as_its_anchor() {
    let mut view = View::new();
    drop(view.frame(6, false));
    let scale = view.render_request(6).unwrap();
    view.page_reply(GENERATION, 6, scale, texture(&view.ctx, "visible raster"));
    view.app.drain_replies(&view.ctx);
    view.delete(&[0, 1]);
    view.app.heading_down = false;
    let (tx, jobs) = mpsc::channel();
    let (_replies, results) = mpsc::channel();
    let doc = view.app.doc.as_mut().unwrap();
    doc.render.reader = Some(Reader { requests: tx, results, give_way: Default::default() });
    // Two surviving thumbnail misses, both outside normal render lookahead.
    // File page 8 is nearer visible file page 6; file page 3 is nearer the
    // visible sheet slot (4). All other pages already have thumbnails.
    for page in (0..PAGES).filter(|p| ![3, 8].contains(p)) {
        doc.render.drawing.insert(page, PageDrawing::Pdfium);
        doc.render.thumbnails.insert(page, Thumbnail { handle: texture(&view.ctx, "warm thumb"), used: 0.0 });
    }
    drop(view.draw(4, false, true));
    let job = jobs.try_recv().expect("sharp idle viewport should prefetch a thumbnail");
    let Job::Page(page, _, thumbnail_only, _) = job else { panic!("expected a page read"); };
    assert!(thumbnail_only, "test must observe idle prefetch, not visible render scheduling");
    assert_eq!(page, 8, "thumbnail prefetch must start from file page 6, not slot 4");
}

#[test]
fn issue_10_successor_images_and_overlays_follow_the_file_page_through_delete_undo_redo() {
    let cases: &[(&[usize], usize)] = &[
        (&[0], 1), (&[4], 5), (&[8], 9),
        (&[0, 1], 2), (&[4, 5], 6), (&[8, 9], 7),
        (&[0, 2], 3), (&[3, 5], 6), (&[7, 9], 8),
    ];
    for &(deleted, page) in cases {
        for warm in [true, false] {
            let mut view = View::new();
            let id = texture(&view.ctx, "survivor raster");
            let deleted_id = texture(&view.ctx, "deleted raster");
            let stale_id = texture(&view.ctx, "old revision raster");
            let thumb = texture(&view.ctx, "survivor thumb");
            let color = [0.0, 1.0, 0.0];
            let context = format!("delete {deleted:?}, file page {page}, warm={warm}");
            let survivor_slot = page - deleted.iter().filter(|&&removed| removed < page).count();
            if warm {
                drop(view.frame(page, false));
                let scale = view.render_request(page).expect("initial raster request");
                view.page_reply(GENERATION, page, scale, id.clone());
                view.highlight_reply(GENERATION, page, color);
                view.app.drain_replies(&view.ctx);
                assert!(painted(&view.frame(page, false), id.id(), Some(Color32::GREEN)), "before {context}");
                assert_eq!(view.render_request(page), None, "re-rendered warm survivor before {context}");
                view.app.doc.as_mut().unwrap().render.thumbnails.insert(page, Thumbnail { handle: thumb.clone(), used: 0.0 });
                assert!(painted(&view.frame(page, true), thumb.id(), None), "before {context}");
            }
            view.delete(deleted);
            assert_eq!(view.app.doc.as_ref().unwrap().arrange.len(), PAGES - deleted.len(), "{context}");
            if !warm {
                drop(view.frame(survivor_slot, false));
                assert_eq!(view.app.blank_pages, vec![page], "{context}");
                let scale = view.render_request(page).expect(&context);
                view.page_reply(GENERATION, page, scale, id.clone());
                view.highlight_reply(GENERATION, page, color);
            }
            // A same-revision result for a deleted page may arrive, but must
            // not be displayed in the slot its successor now occupies. A
            // prior revision's result for the survivor must not overwrite it.
            view.page_reply(GENERATION, deleted[0], 1.0, deleted_id.clone());
            view.highlight_reply(GENERATION, deleted[0], [1.0, 0.0, 0.0]);
            view.page_reply(GENERATION - 1, page, 1.0, stale_id.clone());
            view.highlight_reply(GENERATION - 1, page, [0.0, 0.0, 1.0]);
            view.app.drain_replies(&view.ctx);
            if !warm {
                view.app.doc.as_mut().unwrap().render.thumbnails.insert(page, Thumbnail { handle: thumb.clone(), used: 0.0 });
            }
            for (history, slot) in [(None, survivor_slot), (Some(false), page), (Some(true), survivor_slot)] {
                if let Some(redo) = history { assert!(view.app.undo_sheets(redo), "{context}"); }
                let sorting = view.frame(slot, true);
                assert!(painted(&sorting, thumb.id(), None), "sorter thumbnail: {context}, history {history:?}");
                let normal = view.frame(slot, false);
                assert!(painted(&normal, id.id(), Some(Color32::WHITE)), "raster: {context}, history {history:?}");
                let overlay = normal.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Mesh(mesh) if mesh.texture_id == id.id() && mesh.vertices.iter().all(|v| v.color == Color32::GREEN) => Some(mesh.calc_bounds()),
                    _ => None,
                });
                // The unrotated 600×800 fixture's top edge is 20 points above the highlight.
                let paper = view.app.page_rects[&slot];
                let scale = paper.width() / BOUNDS.right;
                let expected = Rect::from_min_size(paper.min + vec2(12.0 + page as f32 * 20.0, 20.0) * scale, vec2(20.0, 38.0) * scale);
                assert!(overlay.is_some_and(|r| r.min.distance(expected.min) < 0.01 && r.max.distance(expected.max) < 0.01),
                    "overlay: {context}, history {history:?}, got {overlay:?}, expected {expected:?}");
                assert!(!painted(&normal, id.id(), Some(Color32::BLUE)), "stale overlay: {context}, history {history:?}");
                assert!(!painted(&normal, deleted_id.id(), None) && !painted(&normal, stale_id.id(), None), "wrong raster: {context}, history {history:?}");
                assert_eq!(view.render_request(page), None, "re-rendered settled survivor: {context}, history {history:?}");
            }
        }
    }
}
