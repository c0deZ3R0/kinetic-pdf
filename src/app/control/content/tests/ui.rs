//! Area-tool UI regressions: send events to the viewer and check document history and geometry.
//!
//! PATH: src/app/control/content/tests/ui.rs
//! CONSUMED BY: cargo test, using the content area's generated PDF on disk
use super::*;
use crate::app::tests::HeadlessOutput;
use egui::{Event, Key, Modifiers, Pos2};

impl Setup {
    fn ui_frame(&mut self, mut events: Vec<Event>, modifiers: Modifiers) -> HeadlessOutput {
        events.insert(0, Event::ModifiersChanged(modifiers));
        let raw =
            egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 1000.0))), events, ..Default::default() };
        HeadlessOutput(self.ctx.run_ui(raw, |ui| {
            self.app.handle_input(ui.ctx());
            self.app.clip_results(ui.ctx());
            self.app.copy_paste_keys(ui.ctx());
            egui::CentralPanel::default().show(ui, |ui| self.app.viewer(ui));
            self.app.settings_dialog(ui.ctx());
        }))
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.ui_frame(vec![Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }], modifiers);
        }
    }

    fn button(&mut self, pos: Pos2, pressed: bool) {
        self.ui_frame(
            vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }],
            Modifiers::NONE,
        );
    }

    fn drag_box(&mut self, start: Pos2, end: Pos2) {
        self.button(start, true);
        self.ui_frame(vec![Event::PointerMoved(end)], Modifiers::NONE);
        self.button(end, false);
    }

    fn wait_for_clip(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.app.is_lifting() {
            assert!(std::time::Instant::now() < deadline);
            self.ui_frame(Vec::new(), Modifiers::NONE);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(self.app.clipboard_contents().is_some(), "tool {:?}, toast {:?}", self.app.clipping.tool, self.app.toast);
    }
}

#[test]
fn viewer_keys_and_drags_clip_paste_cut_outline_and_undo() {
    let mut s = setup();
    s.app.zoom_mode = ZoomMode::Custom;
    s.app.zoom = 1.0;
    let none = Modifiers::NONE;
    let ctrl = Modifiers { ctrl: true, command: true, ..none };
    s.ui_frame(vec![], none);
    s.ui_frame(vec![], none);
    let rect = s.app.page_rects[&0];
    let at = |x: f32, y: f32| rect.min + egui::vec2(rect.width() * x, rect.height() * y);
    let start = at(0.15, 0.72);
    let end = at(0.35, 0.90);
    assert!(s.app.viewer_rect.contains(start) && s.app.viewer_rect.contains(end), "{rect:?} in {:?}", s.app.viewer_rect);
    s.key(Key::C, none);
    assert_eq!(s.app.clipping.tool, Some(AreaTool::Clip));
    s.drag_box(start, end);
    s.wait_for_clip();
    assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
    let dest = at(0.60, 0.25);
    s.ui_frame(vec![Event::PointerMoved(dest)], none);
    s.key(Key::V, ctrl);
    let clips = clips_on(&s.app, 0);
    assert_eq!(clips.len(), 1);
    let centre = |m: &markup_model::Markup| m.geometry.bounds().unwrap().center();
    let wanted = s.app.pdf_point(0, dest).unwrap();
    assert!(centre(&clips[0]).dist(markup_model::Pt::new(wanted.0.into(), wanted.1.into())) < 1.0);
    s.key(Key::V, Modifiers { shift: true, ..ctrl });
    let clips = clips_on(&s.app, 0);
    assert_eq!(clips.len(), 2);
    let original = s.app.pdf_point(0, start.lerp(end, 0.5)).unwrap();
    assert!(clips.iter().any(|m| centre(m).dist(markup_model::Pt::new(original.0.into(), original.1.into())) < 1.0));
    for count in [1, 0] {
        s.key(Key::Z, ctrl);
        assert_eq!(clips_on(&s.app, 0).len(), count);
    }
    s.key(Key::X, none);
    s.drag_box(start, end);
    s.wait_for_clip();
    assert_eq!(s.app.doc.as_ref().unwrap().session.erasures()[0].region.len(), 4);
    s.key(Key::Z, ctrl);
    assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
    s.key(Key::D, none);
    for point in [start, end, at(0.35, 0.72)] {
        s.button(point, true);
        s.button(point, false);
    }
    s.key(Key::Enter, none);
    assert_eq!(s.app.doc.as_ref().unwrap().session.erasures()[0].region.len(), 3);
    s.key(Key::Z, ctrl);
    assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
}

#[cfg(feature = "mcp")]
#[test]
fn notice_displays_all_permissions_and_warnings_within_the_modal() {
    let mut s = setup();
    s.app.show_settings = true;
    s.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("confirm-assistant-access"), true));
    s.ui_frame(vec![], Modifiers::NONE);
    let out = s.ui_frame(vec![], Modifiers::NONE);
    let labels: Vec<_> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t),
            _ => None,
        })
        .collect();
    let left = labels.iter().find(|t| t.galley.text() == "Enable MCP for every window?").unwrap().pos.x;
    for words in [
        "bearer token can",
        "read text",
        "erase, cut or clip",
        "saved tool presets",
        "clients you trust",
        "now and after restarts",
        "Revoke also invalidates the credential",
        "responsible for third-party",
        "Enable MCP",
        "Cancel",
    ] {
        let label = labels.iter().find(|t| t.galley.text().contains(words)).unwrap_or_else(|| panic!("missing {words}"));
        let bounds = label.visual_bounding_rect();
        assert!(bounds.left() >= left - 1.0 && bounds.right() <= left + 421.0, "{words}: {bounds:?}, left {left}");
    }
}
