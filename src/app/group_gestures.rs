//! Group and Markdown gesture regressions through the production App frame.
//!
//! Drives selection, alignment, group transforms, context menus and history without a native
//! window. Reopens a saved takeoff to check group geometry and the Quantities dock.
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
        self.chord(CTRL, key);
    }

    fn chord(&mut self, modifiers: Modifiers, key: Key) {
        for pressed in [true, false] {
            self.frame(modifiers, [Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }]);
        }
    }

    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.frame(Modifiers::NONE, [Event::PointerMoved(from)]);
        self.button(from, PointerButton::Primary, true, Modifiers::NONE);
        self.frame(Modifiers::NONE, [Event::PointerMoved(from.lerp(to, 0.5))]);
        self.frame(Modifiers::NONE, [Event::PointerMoved(to)]);
        self.button(to, PointerButton::Primary, false, Modifiers::NONE);
    }

    fn handle(&self, handle: super::reshape::Handle) -> Pos2 {
        let selection = self.app.selection().expect("group frame");
        let rect = self.app.page_rects[&0];
        let g = self.app.doc.as_ref().unwrap().sheet_geometry(0).unwrap();
        super::reshape::handles(&selection, rect, &g).into_iter().find(|(h, _, _)| *h == handle).expect("visible handle").1
    }

    fn session(&self) -> &Session {
        &self.app.doc.as_ref().unwrap().session
    }
}

#[test]
fn markdown_click_updates_open_panel_and_double_click_types_on_the_sheet() {
    let (mut app, ctx) = app_with_a_document();
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0., bottom: 0., right: 600., top: 800. } });
    let pts = vec![Pt::new(80., 450.),Pt::new(380.,450.),Pt::new(380.,680.),Pt::new(80.,680.)];
    let mut m = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
    m.extras.text = Some(markup_model::TextBox::markdown("# Original"));
    let id = m.id;
    doc.session.apply(Command::AddMeasure(Box::new(m)));
    app.show_tool_panel(super::dock::Tab::Markdown);
    let mut v = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..4 { v.frame(Modifiers::NONE, []); }
    let pos = v.at(Pt::new(170., 620.));
    v.click(pos, PointerButton::Primary, Modifiers::NONE);
    v.frame(Modifiers::NONE, []);
    let editing = v.app.text_editing.as_ref().expect("single click shows source");
    assert_eq!(editing.text, "# Original");
    assert!(!editing.screen.is_positive());
    v.click(pos, PointerButton::Primary, Modifiers::NONE);
    for _ in 0..3 { v.frame(Modifiers::NONE, []); }
    assert!(v.app.text_editing.as_ref().expect("inline editor").screen.contains(pos));
    v.frame(Modifiers::NONE, [Event::Text(" revision".into())]);
    let source = |v: &Viewer| v.session().measures().get(id).unwrap().extras.text.as_ref().unwrap().text();
    assert!(source(&v).contains("revision"));
    v.key(Key::Enter);
    assert!(v.app.text_editing.is_none());
    v.app.undo(false);
    assert_eq!(source(&v), "# Original");
}

#[test]
fn right_clicked_key_object_stays_fixed_when_aligning_from_the_menu() {
    let (mut app, ctx) = app_with_a_document();
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
    let rows = [(120.0, 680.0), (310.0, 550.0)].map(|(x, y)| {
        let line = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(x, y), b: Pt::new(x + 80.0, y) });
        let row = RowId::Measure(line.id);
        doc.session.apply(Command::AddMeasure(Box::new(line)));
        row
    });
    app.pick(&rows);
    let mut viewer = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..3 { viewer.frame(Modifiers::NONE, []); }
    viewer.click(viewer.at(Pt::new(350.0, 550.0)), PointerButton::Secondary, Modifiers::NONE);
    let label = |viewer: &mut Viewer, name: &str| {
        (0..6).find_map(|_| viewer.frame(Modifiers::NONE, []).shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(t) if t.galley.text() == name => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        })).unwrap_or_else(|| panic!("missing {name}"))
    };
    let menu = label(&mut viewer, "Align and distribute");
    viewer.frame(Modifiers::NONE, [Event::PointerMoved(menu)]);
    let key = label(&mut viewer, "Key object");
    viewer.click(key, PointerButton::Primary, Modifiers::NONE);
    let selection = label(&mut viewer, "Selection");
    // Locate the left-align icon by its vertical guide below the reference controls.
    let frame = viewer.frame(Modifiers::NONE, []);
    let left = frame.shapes.iter().filter_map(|s| match &s.shape {
        Shape::LineSegment { points: [a, b], .. } if a.x == b.x && (b.y - a.y - 18.0).abs() < 0.1
            && a.y > selection.y && a.y < selection.y + 60.0 && (a.x - selection.x).abs() < 100.0 => Some(a.lerp(*b, 0.5)),
        _ => None,
    }).min_by(|a, b| a.x.total_cmp(&b.x)).expect("align left guide");
    viewer.click(left + vec2(9.0, 0.0), PointerButton::Primary, Modifiers::NONE);
    let positions = |v: &Viewer| rows.map(|row| {
        let RowId::Measure(id) = row else { unreachable!() };
        v.session().measures().get(id).unwrap().geometry.bounds().unwrap().min.x
    });
    assert_eq!(positions(&viewer), [310.0, 310.0]);
    viewer.key(Key::Z);
    assert_eq!(positions(&viewer), [120.0, 310.0]);
}

#[test]
fn group_from_selection_menu_moves_as_one_and_ungroups_with_history() {
    let (mut app, ctx) = app_with_a_document();
    app.show_tool_panel(super::dock::Tab::Details);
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
            let markup = viewer.session().measures().get(id).unwrap();
            assert_eq!(markup.style.label_colour, None, "{step}: labels must still follow their stroke");
            assert_eq!(markup.style.width_unit, markup_model::markup::WidthUnit::Points, "{step}: changed width unit");
            let Geometry::Line { a, b } = markup.geometry else {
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

#[test]
fn continue_count_resumes_one_existing_marker_and_undo_removes_only_the_addition() {
    let (mut app, ctx) = app_with_a_document();
    app.show_tool_panel(super::dock::Tab::Details);
    app.zoom_mode = ZoomMode::Custom;
    app.zoom = 1.0;
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
    let first = Pt::new(120.0, 680.0);
    let mut count = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![first] });
    count.style.count_marker = Some(markup_model::count::CountMarker { size_pt: 20.0, symbol: markup_model::count::CountSymbol::Diamond });
    let id = count.id;
    doc.session.apply(Command::AddMeasure(Box::new(count)));
    let original = doc.session.measures().get(id).unwrap().clone();
    let mut viewer = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..2 { viewer.frame(Modifiers::NONE, []); }
    viewer.menu_action(viewer.at(first), "Continue count");
    assert_eq!(viewer.app.active_measure, Some(id));
    assert_eq!(viewer.session().measures().get(id), Some(&original));
    let next = Pt::new(250.0, 610.0);
    viewer.click(viewer.at(next), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.session().measures().len(), 1);
    let updated = viewer.session().measures().get(id).unwrap();
    assert_eq!(updated.style, original.style);
    assert!(matches!(&updated.geometry, Geometry::Points { pts } if pts.len() == 2 && pts[0] == first && pts[1].dist(next) < 0.01));
    viewer.key(Key::Z);
    assert_eq!(viewer.session().measures().get(id), Some(&original));
    assert!(viewer.session().can_redo(), "rendering Details must not discard redo");
    viewer.chord(Modifiers::NONE, Key::Escape);
    viewer.click(viewer.at(next), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.session().measures().len(), 2, "after Escape a new count starts");
}

#[test]
fn select_all_count_items_moves_only_that_count_then_returns_to_individual_drags() {
    let (mut app, ctx) = app_with_a_document();
    app.zoom_mode = ZoomMode::Custom;
    app.zoom = 1.0;
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
    let original = [Pt::new(120.0, 680.0), Pt::new(240.0, 620.0), Pt::new(300.0, 680.0)];
    let mut count = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: original.to_vec() });
    count.style.count_marker = Some(Default::default());
    let id = count.id;
    let other = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![Pt::new(160.0, 650.0)] });
    let other_id = other.id;
    doc.session.apply(Command::AddMeasure(Box::new(count)));
    doc.session.apply(Command::AddMeasure(Box::new(other)));
    let mut viewer = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..2 { viewer.frame(Modifiers::NONE, []); }
    let check = |viewer: &Viewer, expected: [Pt; 3]| {
        let m = viewer.session().measures().get(id).unwrap();
        assert!(m.group_id.is_none());
        let Geometry::Points { pts } = &m.geometry else { panic!() };
        assert_eq!(pts.len(), 3);
        for (&actual, wanted) in pts.iter().zip(expected) { assert!(actual.dist(wanted) < 0.01, "{actual:?} vs {wanted:?}"); }
        assert_eq!(viewer.session().measures().get(other_id).unwrap().geometry, Geometry::Points { pts: vec![Pt::new(160.0, 650.0)] });
    };
    viewer.click(viewer.at(original[0]), PointerButton::Primary, Modifiers::NONE);
    assert!(viewer.app.selection().is_none(), "individual count items have no reshape frame");
    viewer.menu_action(viewer.at(original[0]), "Select all count items");
    assert_eq!(viewer.app.whole_count(), Some(id));
    assert!(!viewer.app.selection().unwrap().turning);
    let handle = super::reshape::Handle::Corner(0);
    viewer.click(viewer.handle(handle), PointerButton::Primary, Modifiers::NONE);
    assert!(viewer.app.selection().unwrap().turning, "click a handle to switch to rotation");
    viewer.click(viewer.handle(handle), PointerButton::Primary, Modifiers::NONE);
    assert!(!viewer.app.selection().unwrap().turning);
    let delta = Pt::new(40.0, -30.0);
    let moved = original.map(|p| p + delta);
    viewer.drag(viewer.at(original[2]), viewer.at(moved[2]));
    check(&viewer, moved);
    viewer.key(Key::Z);
    check(&viewer, original);
    viewer.key(Key::Y);
    check(&viewer, moved);
    viewer.click(viewer.at(moved[1]), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.app.whole_count(), None);
    assert!(viewer.app.selection().is_none(), "returning to individual movement hides the frame");
    viewer.drag(viewer.at(moved[1]), viewer.at(moved[1] + delta));
    check(&viewer, [moved[0], moved[1] + delta, moved[2]]);
    // Let the earlier click sequence expire before starting a double-click.
    for _ in 0..40 { viewer.frame(Modifiers::NONE, []); }
    for _ in 0..2 { viewer.click(viewer.at(moved[2]), PointerButton::Primary, Modifiers::NONE); }
    assert_eq!(viewer.app.whole_count(), Some(id), "double-click selects all marks again");
    assert!(viewer.app.selection().is_some());
    viewer.click(viewer.at(Pt::new(400.0, 500.0)), PointerButton::Primary, Modifiers::NONE);
    assert_eq!(viewer.app.whole_count(), None);
}

#[test]
fn a_group_context_menu_opens_a_count_tool_draft_without_editing_the_group() {
    let (mut app, ctx) = app_with_a_document();
    app.zoom_mode = ZoomMode::Custom;
    app.zoom = 1.0;
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
    let ids = [680.0, 630.0].map(|y| {
        let m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(100.0, y), b: Pt::new(220.0, y) });
        let id = m.id;
        doc.session.apply(Command::AddMeasure(Box::new(m)));
        id
    });
    doc.session.apply(doc.session.group_command(&ids).unwrap());
    let before = ids.map(|id| doc.session.measures().get(id).unwrap().clone());
    let saved = app.tools.saved_count();
    let mut viewer = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..2 { viewer.frame(Modifiers::NONE, []); }
    viewer.menu_action(viewer.at(Pt::new(160.0, 680.0)), "Create a count tool…");
    assert!(viewer.app.tool_creator.is_some());
    assert_eq!(viewer.app.tools.saved_count(), saved, "opening the creator does not save a preset");
    assert_eq!(viewer.session().measures().len(), 2);
    for m in before { assert_eq!(viewer.session().measures().get(m.id), Some(&m)); }
    assert!(viewer.app.doc.as_mut().unwrap().session.undo());
    assert!(viewer.session().group_members(ids[0]).is_empty(), "undo still reverses grouping, not opening a tool draft");
}

#[test]
fn named_takeoff_rotates_resizes_and_reopens_as_one_quantity_row() {
    use super::reshape::Handle;
    use markup_model::{Rect as PdfRect, Scale, ScaleId, ScaleStore};
    let bounds = PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } };
    let (mut app, ctx) = app_with_a_document();
    app.zoom_mode = ZoomMode::Custom;
    app.zoom = 1.0;
    let doc = app.doc.as_mut().unwrap();
    doc.geometry[0] = Some(bounds);
    let mut scales = ScaleStore::default();
    let scale_id = ScaleId::new();
    scales.set_scale(Scale::from_ratio(scale_id, 100.0).unwrap());
    scales.set_page_scale(0, PdfRect::from_corners(Pt::new(0.0, 0.0), Pt::new(600.0, 800.0)), scale_id);
    doc.session.apply(Command::SetScales(scales));
    let ids = [480.0, 570.0].map(|y| {
        let mut m = Markup::new(0, MarkupKind::Length, Geometry::Line { a: Pt::new(160.0, y), b: Pt::new(300.0, y) });
        let id = m.id;
        m.meta.name = format!("Run {y}");
        doc.session.apply(Command::AddMeasure(Box::new(m)));
        id
    });
    let mut v = Viewer { app, ctx, frame: eframe::Frame::_new_kittest() };
    for _ in 0..2 { v.frame(Modifiers::NONE, []); }
    let member = Pt::new(200.0, 480.0);
    v.click(v.at(member), PointerButton::Primary, Modifiers::NONE);
    v.click(v.at(Pt::new(200.0, 570.0)), PointerButton::Primary, CTRL);
    v.key(Key::G);
    assert_eq!(v.session().group_members(ids[0]).len(), 2, "Ctrl+G groups the selection");
    let name = "Pipe, north";
    let rename = v.session().rename_group_command(ids[0], name).expect("editable group");
    v.app.doc.as_mut().unwrap().session.apply(rename);
    let length = |s: &Session| s.measures().iter().map(|(_, q)| q.result.as_ref().unwrap().length_m.unwrap()).sum::<f64>();
    let original_length = length(v.session());

    v.click(v.at(member), PointerButton::Primary, Modifiers::NONE);
    assert!(v.app.selection().unwrap().turning);
    let corner = v.handle(Handle::Corner(2));
    let centre = v.at(Pt::new(230.0, 525.0));
    let offset = corner - centre;
    v.drag(corner, centre + vec2(-offset.y, offset.x));
    let angle = v.session().measures().get(ids[0]).unwrap().group_angle;
    assert!((angle.sin().abs() - 1.0).abs() < 0.01, "quarter turn: {angle}");
    assert!((length(v.session()) - original_length).abs() < 0.01);

    let midpoint = |s: &Session| match s.measures().get(ids[0]).unwrap().geometry {
        Geometry::Line { a, b } => a.midpoint(b), _ => panic!("expected line"),
    };
    if v.app.selection().unwrap().turning { v.click(v.at(midpoint(v.session())), PointerButton::Primary, Modifiers::NONE); }
    let side = v.handle(Handle::Side(1));
    v.drag(side, side + (side - centre) * 0.4);
    let scaled_length = length(v.session());
    assert!(scaled_length > original_length * 1.1, "resize along rotated group axis");

    let session = v.session();
    let members = session.measures().iter().map(|(m, _)| m).collect::<Vec<_>>();
    let bytes = pdf_io::append(pdf_content::fixtures::blank_page_pdf(600, 800), session.scales(), &pdf_io::write::Changes {
        viewport_pages: &[0], markups: &members, ..Default::default()
    }, 0).unwrap();
    let back = pdf_io::read(&pdf_content::lopdf::Document::load_mem(&bytes).unwrap());
    assert!(back.skipped.is_empty());
    let (mut reopened, ctx) = app_with_a_document();
    let doc = reopened.doc.as_mut().unwrap();
    doc.geometry[0] = Some(bounds);
    doc.session.load_scales(back.scales);
    doc.session.load_measures(back.markups);
    reopened.quantities_open = true;
    let mut v = Viewer { app: reopened, ctx, frame: eframe::Frame::_new_kittest() };
    assert!((length(v.session()) - scaled_length).abs() < 0.01);
    for id in ids {
        let m = v.session().measures().get(id).unwrap();
        assert_eq!(m.group_name, name);
        assert!((m.group_angle - angle).abs() < 0.001);
    }
    v.frame(Modifiers::NONE, []);
    let output = v.frame(Modifiers::NONE, []);
    let scales = v.session().scales();
    let scale = scales.scale(scales.page_default(0).unwrap().scale).unwrap();
    let shown = markup_model::units::format_length(scaled_length, scale.display.length, scale.precision);
    assert!(output.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == shown)),
        "collapsed row should show recalculated group length {shown}");
    let group_row = output.shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(t) if t.galley.text().contains(name) => Some(t.pos + t.galley.size() * 0.5), _ => None,
    }).expect("reopened group appears in Quantities");
    v.click(group_row, PointerButton::Primary, Modifiers::NONE);
    assert_eq!(v.app.picked_rows().len(), 2, "clicking group row selects both members");
    let csv = v.app.quantities_csv();
    assert_eq!(csv.lines().count(), 3, "two numeric source rows, never an extra group total");
    let group_id = v.session().measures().get(ids[0]).unwrap().group_id.unwrap().to_nm();
    for row in csv.lines().skip(1) {
        assert!(row.ends_with(&format!(",{group_id},\"Pipe, north\"")), "CSV group membership: {row}");
    }
    v.chord(CTRL | Modifiers::SHIFT, Key::G);
    for id in ids { assert!(v.session().group_members(id).is_empty()); }
    assert!((length(v.session()) - scaled_length).abs() < 0.01, "ungroup does not lose transformed geometry");
}
