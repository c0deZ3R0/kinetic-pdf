//! Group markup gesture regression through the production App frame.
//!
//! Drives selection, context menus, dragging, and history without a native window.
//!
//! PATH: src/app/group_gestures.rs
//! CONSUMED BY: App unit tests.

use super::tests::{app_with_a_document, HeadlessOutput};
use super::{App, Command, PageGeometry, PdfBox, RowId, Session, ZoomMode};
use eframe::egui::{self, vec2, Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape};
use markup_model::{Geometry, Markup, MarkupKind, Pt};

const CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };

struct Viewer {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
}

impl Viewer {
    fn frame(&mut self, modifiers: Modifiers, events: impl IntoIterator<Item = Event>) -> HeadlessOutput {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1050.0))),
            events: std::iter::once(Event::ModifiersChanged(modifiers)).chain(events).collect(),
            ..Default::default()
        };
        HeadlessOutput(self.ctx.run_ui(raw, |ui| {
            <App as eframe::App>::ui(&mut self.app, ui, &mut self.frame);
        }))
    }

    fn at(&self, point: Pt) -> Pos2 {
        let pos = self.app.screen_point(0, (point.x as f32, point.y as f32)).unwrap();
        assert!(self.app.viewer_rect.contains(pos), "PDF point {point:?} is outside the viewer");
        pos
    }

    fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool, modifiers: Modifiers) {
        self.frame(modifiers, [Event::PointerButton { pos, button, pressed, modifiers }]);
    }

    fn click(&mut self, pos: Pos2, button: PointerButton, modifiers: Modifiers) {
        // Hover first so egui can hit-test the target from the previous frame.
        self.frame(modifiers, [Event::PointerMoved(pos)]);
        self.button(pos, button, true, modifiers);
        self.button(pos, button, false, modifiers);
    }

    fn menu_action(&mut self, pos: Pos2, label: &str) {
        self.click(pos, PointerButton::Secondary, Modifiers::NONE);
        // An egui popup can spend its opening frame on sizing. Locate the
        // painted menu entry rather than assuming an offset from the pointer.
        let target = (0..4).find_map(|_| {
            self.frame(Modifiers::NONE, []).shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == label => Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            })
        }).unwrap_or_else(|| panic!("right-click did not show {label:?}"));
        self.click(target, PointerButton::Primary, Modifiers::NONE);
        self.frame(Modifiers::NONE, []);
    }

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(CTRL, [Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: CTRL }]);
        }
    }

    fn session(&self) -> &Session {
        &self.app.doc.as_ref().unwrap().session
    }
}

#[test]
fn group_from_selection_menu_moves_as_one_and_ungroups_with_history() {
    let (mut app, ctx) = app_with_a_document();
    app.zoom_mode = ZoomMode::Custom;
    app.zoom = 1.0;
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
    let original = [[Pt::new(100.0, 680.0), Pt::new(215.0, 680.0)], [Pt::new(300.0, 530.0), Pt::new(460.0, 530.0)]];
    let ids = original.map(|[a, b]| {
        let markup = Markup::new(0, MarkupKind::Line, Geometry::Line { a, b });
        let id = markup.id;
        doc.session.apply(Command::AddMeasure(Box::new(markup)));
        id
    });
    let mut viewer = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..2 {
        viewer.frame(Modifiers::NONE, []);
    }

    let [first, second] = original.map(|[a, b]| a.midpoint(b));
    let rows = ids.map(RowId::Measure);
    viewer.click(viewer.at(first), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.app.picked_rows(), [rows[0]]);
    viewer.click(viewer.at(second), PointerButton::Primary, CTRL);
    assert_eq!(viewer.app.picked_rows(), rows);
    viewer.menu_action(viewer.at(first), "Group");

    let check = |viewer: &Viewer, grouped: bool, by: Pt, step: &str| {
        for (id, ends) in ids.into_iter().zip(original) {
            let members = viewer.session().group_members(id);
            if grouped {
                assert!(members.len() == ids.len() && ids.iter().all(|member| members.contains(member)),
                    "{step}: incorrect group for {id:?}: {members:?}");
            } else {
                assert!(members.is_empty(), "{step}: {id:?} is still grouped");
            }
            let Geometry::Line { a, b } = viewer.session().measures().get(id).unwrap().geometry else {
                panic!("{step}: {id:?} is no longer a line");
            };
            // Every endpoint must translate by the same PDF-space delta, so
            // the drag cannot resize either line or change their spacing.
            for (actual, before) in [a, b].into_iter().zip(ends) {
                let expected = before + by;
                assert!(actual.dist(expected) < 0.01, "{step}: {id:?} endpoint {actual:?}, expected {expected:?}");
            }
        }
    };
    let still = Pt::new(0.0, 0.0);
    check(&viewer, true, still, "group");

    let blank = viewer.at(Pt::new(70.0, 430.0));
    viewer.click(blank, PointerButton::Primary, Modifiers::NONE);
    assert!(viewer.app.picked_rows().is_empty());
    viewer.click(viewer.at(second), PointerButton::Primary, Modifiers::NONE);
    let picked = viewer.app.picked_rows();
    assert_eq!(picked.len(), 2);
    assert!(rows.iter().all(|row| picked.contains(row)), "one member should select the group: {picked:?}");

    // Grab a member's endpoint away from the group frame handles. Two motion
    // frames must still produce only one undo step.
    let from = original[0][1];
    let by = Pt::new(48.0, -36.0);
    let start = viewer.at(from);
    let middle = viewer.at(from + Pt::new(24.0, -18.0));
    let end = viewer.at(from + by);
    viewer.frame(Modifiers::NONE, [Event::PointerMoved(start)]);
    viewer.button(start, PointerButton::Primary, true, Modifiers::NONE);
    viewer.frame(Modifiers::NONE, [Event::PointerMoved(middle)]);
    viewer.frame(Modifiers::NONE, [Event::PointerMoved(end)]);
    viewer.button(end, PointerButton::Primary, false, Modifiers::NONE);
    check(&viewer, true, by, "drag");

    viewer.menu_action(viewer.at(first + by), "Ungroup");
    check(&viewer, false, by, "ungroup");
    viewer.click(blank, PointerButton::Primary, Modifiers::NONE);
    viewer.click(viewer.at(second + by), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.app.picked_rows(), [rows[1]], "ungroup restores independent selection");

    for (key, grouped, delta, step) in [
        (Key::Z, true, by, "undo ungroup"),
        (Key::Z, true, still, "undo entire drag"),
        (Key::Z, false, still, "undo group"),
        (Key::Y, true, still, "redo group"),
        (Key::Y, true, by, "redo drag"),
        (Key::Y, false, by, "redo ungroup"),
    ] {
        viewer.key(key);
        check(&viewer, grouped, delta, step);
    }
}
