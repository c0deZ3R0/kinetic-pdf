//! Rotated and reversibly cropped editable clips through the UI queue and PDFium worker.
//!
//! PATH: tests/clip_rotation.rs
//! CONSUMED BY: cargo test --test clip_rotation. Generated PDF, isolated settings, no listener or access changes.
mod common;
use eframe::{egui, App as _};
use kinetic_pdf::{
    app::App,
    control::{self, Data, OperationStatus, RenderRead, Response},
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

struct Window {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
}
impl Window {
    fn tick(&mut self) {
        self.ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 900.))),
                    ..Default::default()
                },
                |ui| self.app.ui(ui, &mut self.frame),
            )
            .textures_delta
            .clear();
    }
    fn send(&mut self, command: Value) -> control::Result {
        let target = if command["command"] == "poll_operation" {
            None
        } else {
            self.app.control_state().document
        };
        let request = control::Request {
            target,
            command: serde_json::from_value(command).unwrap(),
        };
        let ticket = self
            .app
            .control_client()
            .submit(request, Duration::from_secs(15))
            .unwrap();
        let end = Instant::now() + Duration::from_secs(16);
        loop {
            self.tick();
            if let Some(r) = ticket.try_result() {
                return r;
            }
            assert!(Instant::now() < end, "UI did not answer");
        }
    }
    fn call(&mut self, command: Value) -> Response {
        let mut r = self.send(command).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while let Some(op) = &r.operation {
            if op.status == OperationStatus::Complete {
                break;
            }
            assert_eq!(op.status, OperationStatus::Pending, "{:?}", op.error);
            assert!(Instant::now() < end, "worker did not finish");
            r = self.send(json!({"command":"poll_operation","id":op.id})).unwrap();
        }
        r
    }
    fn clip(&mut self, page: u32, rect: [f32; 4], place: Value) -> String {
        let [left, bottom, right, top] = rect;
        let r=self.call(json!({"command":"content","request":{"operation":"clip","page":page,"region":{"rect":{ "left":left,"bottom":bottom,"right":right,"top":top}},"place_at":place}}));
        let Some(Data::Content(control::content::Reply::Lifting { lift, .. })) = r.data else {
            panic!("missing lift")
        };
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let r = self.call(json!({"command":"content","request":{"operation":"status","lift":lift}}));
            let Some(Data::Content(control::content::Reply::Lift {
                status, placed, error, ..
            })) = r.data
            else {
                panic!("missing lift status")
            };
            assert!(error.is_none(), "{error:?}");
            if status == control::content::LiftStatus::Done {
                assert_eq!(placed.len(), 1);
                return placed[0].clone();
            }
            assert!(Instant::now() < end, "capture did not finish");
        }
    }
    fn read(&mut self, id: &str) -> control::markups::Item {
        let r = self.call(json!({"command":"markups","request":{"operation":"list","page":2,"vertices":true}}));
        let Some(Data::Markups(control::markups::Reply::Listed { items, .. })) = r.data else {
            panic!("missing list")
        };
        items.into_iter().find(|m| m.id == id).unwrap()
    }
    fn reshape(&mut self, id: &str, change: Value) {
        self.call(
            json!({"command":"markups","request":{"operation":"reshape","items":[{"page":2,"id":id,"change":change}]}}),
        );
    }
    fn image(&mut self, page: u32, region: [f32; 4], unsaved: bool) -> Image {
        let [left, bottom, right, top] = region;
        let r=self.call(json!({"command":"render_page","page":page,"region":{"left":left,"bottom":bottom,"right":right,"top":top},"dpi":144,"include_unsaved":unsaved}));
        let Some(Data::Render(meta)) = r.data else {
            panic!("no render metadata")
        };
        let mut reader = png::Decoder::new(std::io::Cursor::new(r.image_png.unwrap()))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        assert_eq!(reader.next_frame(&mut rgb).unwrap().color_type, png::ColorType::Rgb);
        Image { meta, rgb }
    }
}
struct Image {
    meta: RenderRead,
    rgb: Vec<u8>,
}
impl Image {
    fn at(&self, [x, y]: [f64; 2]) -> &[u8] {
        let [a, b, c, d, e, f] = self.meta.pdf_to_pixel;
        let i = 3
            * ((d * x + e * y + f).floor() as usize * self.meta.size_px[0] as usize
                + (a * x + b * y + c).floor() as usize);
        &self.rgb[i..i + 3]
    }
}
fn landmark(pivot: [f64; 2], dx: f64, dy: f64, degrees: f64, scale: f64) -> [f64; 2] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [
        pivot[0] + scale * (cos * dx - sin * dy),
        pivot[1] + scale * (sin * dx + cos * dy),
    ]
}
fn check_pixels(img: &Image, pivot: [f64; 2], turn: f64, scale: f64) {
    assert_eq!(img.at(pivot), [255, 0, 0]);
    assert_eq!(img.at(landmark(pivot, 70., 20., turn, scale)), [0, 0, 255]);
    assert_eq!(img.at(landmark(pivot, 15., 42., turn, scale)), [0, 255, 0]);
}
fn near(actual: [f64; 2], expected: [f64; 2]) {
    assert!(
        (actual[0] - expected[0]).hypot(actual[1] - expected[1]) < 0.1,
        "{actual:?} != {expected:?}"
    );
}
fn check_quad(item: &control::markups::Item, pivot: [f64; 2], turn: f64, scale: f64) {
    // Captured art is drawn as displayed. On this /Rotate 90 source, art +x = PDF +y.
    assert!((item.clip_rotation_degrees.unwrap() - (90. + turn).rem_euclid(360.)).abs() < 0.001);
    assert!((item.clip_scale.unwrap() - scale).abs() < 1e-5);
    let c = &item.vertices.as_ref().unwrap()[0];
    assert_eq!(c.len(), 4);
    for (&got, (dx, dy)) in c.iter().zip([(130., -30.), (130., 70.), (-30., 70.), (-30., -30.)]) {
        near(got, landmark(pivot, dx, dy, turn, scale));
    }
    // Interpolate the two witness points from the actual corners (not their bounds).
    for (dx, dy) in [(0., 0.), (70., 20.)] {
        let at = std::array::from_fn(|i| {
            c[0][i] + (c[1][i] - c[0][i]) * (dy + 30.) / 100. + (c[3][i] - c[0][i]) * (130. - dx) / 160.
        });
        near(at, landmark(pivot, dx, dy, turn, scale));
    }
}

#[test]
fn turned_clip_remains_an_editable_quadrilateral_on_screen_and_in_the_pdf() {
    kinetic_pdf::worker::bind().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for key in ["APPDATA", "LOCALAPPDATA"] {
        std::env::set_var(key, dir.path());
    }
    for key in ["KINETIC_PDF_CACHE", "KINETIC_PDF_HELPERS", "KINETIC_PDF_UPDATE"] {
        std::env::set_var(key, "0");
    }
    let source = common::build_pdf_with_first_page_content(
        &[90, 270],
        &[Some([30., 40., 580., 740.]), Some([15., 20., 590., 740.])],
        &[],
        "q 1 0 0 rg 124 146 12 8 re f 0 0 1 rg 196 164 8 12 re f 0 1 0 rg 139 186 12 12 re f Q\n",
    );
    let input = dir.path().join("source.pdf");
    let output = dir.path().join("rotated.pdf");
    std::fs::write(&input, &source).unwrap();
    let ctx = egui::Context::default();
    let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    let mut w = Window {
        app,
        ctx,
        frame: eframe::Frame::_new_kittest(),
    };
    w.call(json!({"command":"open","path":input}));
    let source_region = [100., 120., 260., 220.];
    let destination = [185., 180., 435., 425.];
    let start = [300., 300.];
    let original = w.image(1, source_region, false).rgb;
    let id = w.clip(
        1,
        source_region,
        json!({"page":2,"at":start,"source_point":[130,150],"scale":0.5,"rotation_degrees":90}),
    );
    check_quad(&w.read(&id), start, 90., 0.5);
    check_pixels(&w.image(2, destination, true), start, 90., 0.5);
    assert_eq!(w.image(2, destination, false).at(start), [255; 3]);
    let before_rejection = w.app.control_state().document;
    let bad = json!({"type":"set_rotation","degrees":37,"about":[-50000,-50000]});
    assert!(w
        .send(json!({"command":"markups","request":{"operation":"reshape","items":[{"page":2,"id":id,"change":bad}]}}))
        .is_err());
    let turn = json!({"type":"set_rotation","degrees":37,"about":start});
    w.call(json!({"command":"markups","request":{"operation":"reshape","validate_only":true,"items":[{"page":2,"id":id,"change":turn}]}}));
    assert_eq!(w.app.control_state().document, before_rejection);
    w.reshape(&id, turn.clone());
    check_quad(&w.read(&id), start, -53., 0.5);
    let after = w.app.control_state().document;
    w.reshape(&id, turn);
    assert_eq!(after, w.app.control_state().document);
    w.call(json!({"command":"invoke","action":"undo"}));
    check_quad(&w.read(&id), start, 90., 0.5);
    w.call(json!({"command":"invoke","action":"redo"}));
    check_quad(&w.read(&id), start, -53., 0.5);
    w.reshape(&id, json!({"type":"set_scale","scale":0.75,"about":start}));
    w.reshape(&id, json!({"type":"move","by":[8,-6]}));
    let moved = [308., 294.];
    check_quad(&w.read(&id), moved, -53., 0.75);
    let staging = w.image(2, destination, true);
    check_pixels(&staging, moved, -53., 0.75);
    let before_crop = w.read(&id);
    let [_, b, r, t] = before_crop.crop.unwrap();
    let crop = [40., b, r, t];
    w.reshape(&id, json!({"type":"set_crop","crop":crop}));
    let cropped = w.read(&id);
    assert_eq!(cropped.crop, Some(crop));
    assert_eq!(cropped.source_size, before_crop.source_size);
    assert!((cropped.clip_scale.unwrap() - 0.75).abs() < 1e-5);
    let image = w.image(2, destination, true);
    assert_eq!(image.at(moved), [255; 3]);
    assert_eq!(image.at(landmark(moved, 70., 20., -53., 0.75)), [0, 0, 255]);
    w.call(json!({"command":"invoke","action":"undo"}));
    assert_eq!(w.image(2, destination, true).rgb, staging.rgb);
    // Capture the rotated overlay itself, not a screenshot, while the file contains no clip.
    w.clip(2, destination, json!({"page":1,"at":[320,210],"source_point":moved}));
    check_pixels(&w.image(1, [195., 65., 455., 350.], true), [320., 210.], -53., 0.75);
    w.call(json!({"command":"invoke","action":"undo"}));
    assert_eq!(w.image(1, source_region, true).rgb, original);
    assert_eq!(std::fs::read(&input).unwrap(), source);
    assert!(!output.exists());
    w.call(json!({"command":"save_as","path":output,"overwrite":false}));
    w.call(json!({"command":"open","path":output}));
    let saved = w.image(2, destination, false);
    check_pixels(&saved, moved, -53., 0.75);
    assert_eq!(staging.rgb, saved.rgb);
    check_quad(&w.read(&id), moved, -53., 0.75);
    assert_eq!(w.image(1, source_region, false).rgb, original);
    w.reshape(&id, json!({"type":"set_rotation","degrees":-30,"about":moved}));
    check_quad(&w.read(&id), moved, -120., 0.75);
    let updated = w.image(2, destination, true);
    check_pixels(&updated, moved, -120., 0.75);
    assert_eq!(
        updated.at(landmark(moved, 70., 20., -53., 0.75)),
        [255; 3],
        "previous saved blue mark must not ghost"
    );
    w.call(json!({"command":"save"}));
    w.call(json!({"command":"open","path":output}));
    assert_eq!(w.image(2, destination, false).rgb, updated.rgb);
    check_quad(&w.read(&id), moved, -120., 0.75);
}
