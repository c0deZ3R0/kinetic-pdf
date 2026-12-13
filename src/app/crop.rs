//! Crop mode for one selected clip. The four handles edit a draft in drawing
//! space; only Apply writes its crop and visible frame to the session.
//!
//! PATH: src/app/crop.rs
//! CONSUMED BY: page gesture routing, keyboard shortcuts, and selection menus

use markup_model::{ClipArt, Geometry, Markup, MarkupKind, Pt};

use super::*;

// Edge indices match markup_model::clip_cropped (left, bottom, right, top).
const EDGES: [(usize, usize); 4] = [(3, 0), (0, 1), (1, 2), (2, 3)];
const BAR_HALF: f32 = 9.0;
const REACH: f32 = 6.0;

#[derive(Clone, Copy)]
struct Pull {
    edge: usize,
    last: Pt,
    offset: Pt,
}

pub(super) struct Draft {
    id: MarkupId,
    sheet: usize,
    revision: (u64, u64, u64, u64),
    original: Markup,
    art: ClipArt,
    corners: Vec<Pt>,
    pull: Option<Pull>,
}

fn revision(doc: &Doc) -> (u64, u64, u64, u64) {
    (doc.generation, doc.snapshot.file(), doc.arrange.revision(), doc.session.revision())
}

fn parts(markup: &Markup) -> Option<(&ClipArt, &[Pt])> {
    let Geometry::Polygon { pts, holes } = &markup.geometry else { return None };
    let art = markup.extras.clip.as_ref()?;
    let [a, b, c, d, ..] = art.placement(pts)?;
    let determinant = a * d - b * c;
    (markup.kind == MarkupKind::Clip && markup.group_id.is_none() && holes.is_empty() && determinant.is_finite() && determinant != 0.0)
        .then_some((art, pts.as_slice()))
}

impl Draft {
    pub(super) fn for_sheet(&self, sheet: usize) -> Option<(MarkupId, &ClipArt, &[Pt], bool)> {
        (self.sheet == sheet).then_some((self.id, &self.art, &self.corners, true))
    }

    fn middle(&self, edge: usize) -> Pt {
        let (a, b) = EDGES[edge];
        (self.corners[a] + self.corners[b]) * 0.5
    }

    fn bars<'a>(&'a self, at: impl Fn(Pt) -> Pos2 + 'a) -> impl Iterator<Item = (usize, Pos2, Vec2)> + 'a {
        EDGES.into_iter().enumerate().map(move |(edge, (a, b))| {
            let (a, b) = (at(self.corners[a]), at(self.corners[b]));
            let side = b - a;
            (edge, a.lerp(b, 0.5), side.normalized() * BAR_HALF.min(side.length() * 0.4))
        })
    }

    fn edge_at(&self, pos: Pos2, at: impl Fn(Pt) -> Pos2) -> Option<(usize, CursorIcon)> {
        self.bars(at).filter_map(|(edge, middle, bar)| {
            let along = bar.normalized();
            let normal = vec2(-along.y, along.x);
            let delta = pos - middle;
            let across = delta.dot(normal).abs();
            let overhang = (delta.dot(along).abs() - bar.length()).max(0.0);
            let distance = across.hypot(overhang);
            (distance <= REACH).then_some((edge, distance, normal))
        }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(edge, _, n)| {
            let (x, y) = (n.x.abs(), n.y.abs());
            let cursor = if x > 2.414 * y { CursorIcon::ResizeHorizontal }
                else if y > 2.414 * x { CursorIcon::ResizeVertical }
                else if n.x * n.y >= 0.0 { CursorIcon::ResizeNwSe }
                else { CursorIcon::ResizeNeSw };
            (edge, cursor)
        })
    }

    pub(super) fn paint(&self, painter: &egui::Painter, sheet: usize, rect: Rect, g: &PageGeometry) {
        if self.sheet != sheet { return; }
        let at = |p: Pt| {
            let (x, y) = g.to_view(p.x as f32, p.y as f32);
            rect.min + vec2(x * rect.width(), y * rect.height())
        };
        for (edge, pos, bar) in self.bars(at) {
            let active = self.pull.is_some_and(|pull| pull.edge == edge);
            painter.line_segment([pos - bar, pos + bar], Stroke::new(7.0, SURFACE));
            painter.line_segment([pos - bar, pos + bar], Stroke::new(if active { 5.0 } else { 3.0 }, ACCENT));
        }
    }

    fn follow(&mut self, pull: Pull, point: Pt, least: f64) {
        let Some((mut art, _)) = markup_model::clip_cropped(&self.art, &self.corners, pull.edge, point + pull.offset, least) else { return };
        let (original, corners) = parts(&self.original).unwrap();
        // Undo screen/PDF rounding when returning the edge to where it was.
        // Recompute the corners from the original transform, never from an
        // already rounded draft, so other edges do not creep during a drag.
        let axis = pull.edge % 2;
        let tolerance = original.size[axis] * f64::from(f32::EPSILON) * 8.0;
        if (art.crop[pull.edge] - original.crop[pull.edge]).abs() <= tolerance {
            let mut snapped = art.crop;
            snapped[pull.edge] = original.crop[pull.edge];
            if snapped[2] > snapped[0] && snapped[3] > snapped[1] { art.crop = snapped; }
        }
        if art.crop == original.crop {
            self.corners = corners.to_vec();
        } else if let Some(next) = original.corners_cropped_to(corners, art.crop) {
            self.corners = next;
        }
        self.art = art;
    }
}

impl App {
    pub(super) fn can_crop(&self, id: MarkupId) -> bool {
        self.doc.as_ref().filter(|doc| doc.session.can_edit()).and_then(|doc| {
            doc.session.measures().get(id).filter(|m| doc.session.layers().is_editable(m))
        }).and_then(parts).is_some()
    }

    pub(super) fn start_crop(&mut self, id: MarkupId) {
        if self.cropping() == Some(id) || !self.can_crop(id) || self.drag.is_some() || self.sheet_mode() || self.text_editing.is_some() {
            return;
        }
        let Some(doc) = self.doc.as_ref() else { return };
        let Some(original) = doc.session.measures().get(id).cloned() else { return };
        let page = original.page as usize;
        let sheet = [self.picked_page, Some(self.current_page)].into_iter().flatten()
            .find(|&sheet| doc.sheet_page(sheet) == Some(page)).or_else(|| doc.first_sheet_showing(page));
        let Some(sheet) = sheet else { return };
        let (art, corners) = parts(&original).unwrap();
        let draft = Draft { id, sheet, revision: revision(doc), art: art.clone(), corners: corners.to_vec(), original, pull: None };
        self.take_up_select();
        self.pick(&[RowId::Measure(id)]);
        self.popup = None;
        if !self.page_rects.contains_key(&sheet) { self.go_to_page(sheet); }
        self.current_page = sheet;
        self.picked_page = Some(sheet);
        self.clipping.crop = Some(draft);
        self.ctx.request_repaint();
    }

    fn crop_is_current(&self, draft: &Draft) -> bool {
        self.selecting() && !self.sheet_mode() && self.text_editing.is_none() && self.compare.is_none()
            && !self.signature_drawing() && !self.signature_modal() && !self.signature_signing()
            && !matches!(self.lifecycle.status(), Status::Opening | Status::Unavailable)
            && !self.lifecycle.is_structural_save()
            && self.current_page == draft.sheet && self.picked_rows() == [RowId::Measure(draft.id)]
            && self.can_crop(draft.id)
            && self.doc.as_ref().is_some_and(|doc| revision(doc) == draft.revision
                && doc.sheet_page(draft.sheet) == Some(draft.original.page as usize)
                && doc.session.measures().get(draft.id) == Some(&draft.original))
    }

    pub(super) fn cropping(&self) -> Option<MarkupId> {
        self.clipping.crop.as_ref().filter(|draft| self.crop_is_current(draft)).map(|draft| draft.id)
    }

    pub(super) fn end_crop(&mut self, apply: bool) {
        let Some(draft) = self.clipping.crop.take() else { return };
        self.ctx.request_repaint();
        if !apply || !self.crop_is_current(&draft) || parts(&draft.original).unwrap().0 == &draft.art { return; }
        let mut markup = draft.original;
        markup.geometry = Geometry::Polygon { pts: draft.corners, holes: Vec::new() };
        markup.extras.clip = Some(draft.art);
        if let Some(doc) = self.doc.as_mut() {
            doc.session.apply(Command::ChangeMeasure(Box::new(markup)));
        }
    }

    pub(super) fn settle_crop(&mut self) {
        if self.clipping.crop.is_some() && self.cropping().is_none() { self.end_crop(false); }
    }

    pub(super) fn crop_keys(&mut self, ctx: &egui::Context) {
        self.settle_crop();
        if self.clipping.crop.is_none() || ctx.egui_wants_keyboard_input() { return; }
        let (cancel, apply) = ctx.input_mut(|i| {
            i.consume_key(Modifiers::NONE, Key::Delete);
            (i.consume_key(Modifiers::NONE, Key::Escape), i.consume_key(Modifiers::NONE, Key::Enter))
        });
        if cancel || apply { self.end_crop(!cancel); }
    }

    /// Own primary gestures until release, even if the mode was canceled in
    /// the meantime. `pressed`/`clicked` are egui page hits (not toolbar or
    /// popup actions); raw motion/release let an edge follow off the sheet.
    pub(super) fn crop_input(&mut self, ctx: &egui::Context, pressed: Option<(usize, Pos2)>, clicked: Option<(Option<usize>, Pos2)>) -> bool {
        let down = ctx.input(|i| i.pointer.primary_down());
        let captured = self.clipping.crop_capture;
        self.clipping.crop_capture &= down;
        self.settle_crop();
        let Some(mut draft) = self.clipping.crop.take() else { return captured };
        let sheet = draft.sheet;
        if pressed.is_some() { self.clipping.crop_capture = down; }
        let pdf = |pos| self.pdf_point(sheet, pos).map(|(x, y)| Pt::new(f64::from(x), f64::from(y)));
        let edge_at = |draft: &Draft, pos| {
            let rect = *self.page_rects.get(&sheet)?;
            let g = self.doc.as_ref()?.sheet_geometry(sheet)?;
            draft.edge_at(pos, |p| {
                let (x, y) = g.to_view(p.x as f32, p.y as f32);
                rect.min + vec2(x * rect.width(), y * rect.height())
            })
        };
        let fresh = pressed.is_some();
        if let Some((on, pos)) = pressed {
            draft.pull = if on == sheet {
                edge_at(&draft, pos).zip(pdf(pos)).map(|((edge, _), last)| Pull { edge, last, offset: draft.middle(edge) - last })
            } else { None };
        }
        let pulled = draft.pull.is_some();
        if let Some(mut pull) = draft.pull {
            use egui::{Event, PointerButton::Primary};
            let least = f64::from(clip::LEAST_SIDE * 4.0 * self.points_per_screen(sheet));
            let was = draft.art.crop;
            ctx.input(|i| {
                let start = if fresh {
                    i.events.iter().rposition(|event| matches!(event, Event::PointerButton { button: Primary, pressed: true, .. })).map_or(0, |n| n + 1)
                } else { 0 };
                for event in &i.events[start..] {
                    let (pos, release) = match *event {
                        Event::PointerMoved(pos) => (pos, false),
                        Event::PointerButton { pos, button: Primary, pressed: false, .. } => (pos, true),
                        Event::PointerGone => break,
                        _ => continue,
                    };
                    if let Some(point) = pdf(pos).filter(|point| *point != pull.last) {
                        draft.follow(pull, point, least);
                        pull.last = point;
                    }
                    if release { break; }
                }
            });
            draft.pull = (down && ctx.input(|i| i.focused)).then_some(pull);
            if fresh || !down || was != draft.art.crop { ctx.request_repaint(); }
        }
        if let Some((_, cursor)) = ctx.pointer_hover_pos().filter(|pos| self.viewer_rect.contains(*pos)).and_then(|pos| edge_at(&draft, pos)) {
            ctx.set_cursor_icon(cursor);
        }
        if draft.pull.is_some() { ctx.set_cursor_icon(CursorIcon::Grabbing); }
        let outside = !pulled && clicked.is_some_and(|(on, pos)| on != Some(sheet) || pdf(pos).is_some_and(|point| {
            // Include the edge as well as the interior. A bar can straddle
            // the boundary; a press on it belongs to the drag, not Apply.
            let ring = &draft.corners;
            let cross = |(a, b): (usize, usize)| {
                let (d, p) = (ring[b] - ring[a], point - ring[a]);
                d.x * p.y - d.y * p.x
            };
            EDGES.into_iter().any(|edge| cross(edge) > 0.0) && EDGES.into_iter().any(|edge| cross(edge) < 0.0)
        }));
        self.clipping.crop = Some(draft);
        if outside { self.end_crop(true); }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{app_with_a_document, HeadlessOutput};
    use egui::{Event, PointerButton::Primary};

    const CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
    const FULL: [f64; 4] = [0.0, 0.0, 160.0, 100.0];

    struct Viewer {
        app: App,
        ctx: egui::Context,
        frame: eframe::Frame,
        id: MarkupId,
        time: f64,
    }

    impl Viewer {
        fn new(grouped: bool) -> Self {
            let (mut app, ctx) = app_with_a_document();
            app.zoom_mode = ZoomMode::Custom;
            app.zoom = 1.0;
            let doc = app.doc.as_mut().unwrap();
            doc.geometry[0] = Some(PageGeometry { rotation: 1, bounds: PdfBox { left: 17.0, bottom: 23.0, right: 617.0, top: 823.0 } });
            let art = ClipArt::new(Vec::new(), [160.0, 100.0]);
            let corners = art.corners(Pt::new(240.0, 340.0), Pt::new(0.8, 0.6), Pt::new(-0.6, 0.8), 1.0);
            let mut markup = Markup::new(0, MarkupKind::Clip, Geometry::Polygon { pts: corners, holes: Vec::new() });
            markup.extras.clip = Some(art);
            markup.group_id = grouped.then(markup_model::MarkupGroupId::new);
            let id = markup.id;
            doc.session.load_measures(vec![markup]);
            let mut viewer = Self { app, ctx, frame: eframe::Frame::_new_kittest(), id, time: 0.0 };
            viewer.frame(Modifiers::NONE, []);
            viewer.frame(Modifiers::NONE, []);
            viewer
        }

        fn frame(&mut self, modifiers: Modifiers, events: impl IntoIterator<Item = Event>) {
            self.time += 0.01;
            let raw = egui::RawInput {
                time: Some(self.time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1050.0))),
                events: std::iter::once(Event::ModifiersChanged(modifiers)).chain(events).collect(),
                ..Default::default()
            };
            let _output = HeadlessOutput(self.ctx.run_ui(raw, |ui| <App as eframe::App>::ui(&mut self.app, ui, &mut self.frame)));
        }

        fn markup(&self) -> &Markup { self.app.doc.as_ref().unwrap().session.measures().get(self.id).unwrap() }
        fn art(&self) -> &ClipArt { self.markup().extras.clip.as_ref().unwrap() }
        fn draft(&self) -> &Draft { self.app.clipping.crop.as_ref().unwrap() }

        fn point(&self, [x, y]: [f64; 2]) -> Pos2 {
            let (art, corners) = parts(self.markup()).unwrap_or_else(|| {
                let Geometry::Polygon { pts, .. } = &self.markup().geometry else { panic!("clip frame") };
                (self.art(), pts.as_slice())
            });
            let [a, b, c, d, e, f] = art.placement(corners).unwrap();
            self.screen(Pt::new(a * x + c * y + e, b * x + d * y + f))
        }

        fn screen(&self, point: Pt) -> Pos2 {
            let pos = self.app.screen_point(0, (point.x as f32, point.y as f32)).unwrap();
            assert!(self.app.viewer_rect.contains(pos), "{point:?} is outside the viewer at {pos:?}");
            pos
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(Modifiers::NONE, [Event::PointerButton { pos, button: Primary, pressed, modifiers: Modifiers::NONE }]);
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(Modifiers::NONE, [Event::PointerMoved(pos)]);
            self.button(pos, true);
            self.button(pos, false);
        }

        fn enter(&mut self) {
            let centre = self.point([80.0, 50.0]);
            self.click(centre);
            assert_eq!(self.app.cropping(), None, "single click only selects");
            self.click(centre);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(modifiers, [Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }]);
            }
        }

        fn drag_edge(&mut self, edge: usize, to: [f64; 2]) {
            let from = self.screen(self.draft().middle(edge));
            let to = self.point(to);
            self.frame(Modifiers::NONE, [Event::PointerMoved(from)]);
            self.button(from, true);
            self.frame(Modifiers::NONE, [Event::PointerMoved(from.lerp(to, 0.5))]);
            self.frame(Modifiers::NONE, [Event::PointerMoved(to)]);
            self.button(to, false);
            assert!(self.app.drag.is_none(), "crop must not start an ordinary drag");
        }
    }

    #[test]
    fn all_four_edges_are_reversible_and_manipulate_only_the_draft_until_enter() {
        let mut viewer = Viewer::new(false);
        viewer.enter();
        assert_eq!(viewer.app.cropping(), Some(viewer.id));
        let original = viewer.markup().clone();
        let inset = [[20.0, 50.0], [80.0, 20.0], [140.0, 50.0], [80.0, 80.0]];
        let full = [[0.0, 50.0], [80.0, 0.0], [160.0, 50.0], [80.0, 100.0]];
        for edge in 0..4 {
            viewer.drag_edge(edge, inset[edge]);
            let mut expected = FULL;
            expected[edge] = inset[edge][edge % 2];
            for (actual, expected) in viewer.draft().art.crop.into_iter().zip(expected) {
                assert!((actual - expected).abs() < 0.001, "edge {edge}: {actual} != {expected}");
            }
            assert_eq!(viewer.markup(), &original);
            assert!(!viewer.app.has_unsaved_work());
            viewer.drag_edge(edge, full[edge]);
            assert_eq!(viewer.draft().art.crop, FULL);
        }
        viewer.key(Key::Enter, Modifiers::NONE);
        assert_eq!(viewer.app.cropping(), None);
        assert!(!viewer.app.has_unsaved_work(), "an unchanged crop must not add history");
        assert!(!viewer.app.doc.as_ref().unwrap().session.can_undo());

        viewer.app.start_crop(viewer.id);
        viewer.drag_edge(0, inset[0]);
        viewer.drag_edge(3, inset[3]);
        let expected = viewer.draft().art.crop;
        let corners = viewer.draft().corners.clone();
        viewer.key(Key::Enter, Modifiers::NONE);
        assert_eq!(viewer.art().crop, expected);
        assert_eq!(parts(viewer.markup()).unwrap().1, corners);
        viewer.key(Key::Z, CTRL);
        assert_eq!(viewer.markup(), &original, "one undo reverts both edges and corners");
        assert!(!viewer.app.has_unsaved_work());
        viewer.key(Key::Y, CTRL);
        assert_eq!(viewer.art().crop, expected);
    }

    #[test]
    fn escape_and_delete_leave_the_clip_alone_and_outside_click_applies() {
        let mut viewer = Viewer::new(false);
        viewer.enter();
        viewer.drag_edge(0, [20.0, 50.0]);
        viewer.key(Key::Delete, Modifiers::NONE);
        assert_eq!(viewer.app.cropping(), Some(viewer.id));
        viewer.key(Key::Escape, Modifiers::NONE);
        assert_eq!(viewer.app.cropping(), None);
        assert_eq!(viewer.app.picked_rows(), [RowId::Measure(viewer.id)]);
        assert_eq!(viewer.art().crop, FULL);
        assert!(!viewer.app.has_unsaved_work());

        viewer.app.start_crop(viewer.id);
        viewer.drag_edge(0, [20.0, 50.0]);
        let hidden = viewer.point([10.0, 50.0]);
        viewer.click(hidden);
        assert_eq!(viewer.app.cropping(), None);
        assert!((viewer.art().crop[0] - 20.0).abs() < 0.001);
    }

    #[test]
    fn grouped_clips_refuse_mode_and_undo_cancels_an_open_draft() {
        let mut grouped = Viewer::new(true);
        grouped.enter();
        assert!(!grouped.app.can_crop(grouped.id));
        assert_eq!(grouped.app.cropping(), None);
        grouped.app.start_crop(grouped.id);
        assert!(grouped.app.clipping.crop.is_none());

        let mut viewer = Viewer::new(false);
        let mut edited = viewer.markup().clone();
        edited.meta.author = "Previous edit".into();
        viewer.app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(edited)));
        viewer.enter();
        viewer.drag_edge(2, [130.0, 50.0]);
        viewer.key(Key::Z, CTRL);
        assert!(viewer.app.clipping.crop.is_none());
        assert!(!viewer.app.has_unsaved_work());
        assert_eq!(viewer.art().crop, FULL);
    }

    #[test]
    fn changing_tools_or_sheets_drops_the_draft_without_editing() {
        let mut viewer = Viewer::new(false);
        viewer.enter();
        viewer.drag_edge(1, [80.0, 24.0]);
        viewer.app.take_up_highlighter();
        viewer.frame(Modifiers::NONE, []);
        assert!(viewer.app.clipping.crop.is_none());
        assert_eq!(viewer.art().crop, FULL);

        viewer.app.start_crop(viewer.id);
        viewer.drag_edge(1, [80.0, 24.0]);
        viewer.app.go_to_page(1);
        viewer.frame(Modifiers::NONE, []);
        assert!(viewer.app.clipping.crop.is_none());
        assert!(!viewer.app.has_unsaved_work());
    }

    #[test]
    fn a_revision_or_selection_change_cannot_apply_a_stale_draft() {
        let mut viewer = Viewer::new(false);
        viewer.enter();
        viewer.drag_edge(1, [80.0, 24.0]);
        let mut edited = viewer.markup().clone();
        edited.meta.author = "Automation".into();
        viewer.app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(edited.clone())));
        viewer.key(Key::Enter, Modifiers::NONE);
        assert!(viewer.app.clipping.crop.is_none());
        assert_eq!(viewer.markup(), &edited);

        viewer.app.start_crop(viewer.id);
        viewer.drag_edge(1, [80.0, 24.0]);
        viewer.app.pick(&[]);
        viewer.key(Key::Enter, Modifiers::NONE);
        assert!(viewer.app.clipping.crop.is_none());
        assert_eq!(viewer.markup(), &edited);
    }
}
