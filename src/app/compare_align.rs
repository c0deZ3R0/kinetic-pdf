//! Manual comparison alignment - editor for placing the compared sheet.
//!
//! A fixed original and a movable green sheet: dragged to move, its corner
//! handles resizing it or, in Rotate mode, turning it about its centre. The
//! draft is an `overlay::Alignment`, which the live overlay and the exported
//! PDF both place sheets by.
//!
//! PATH: src/app/compare_align.rs
//! CONSUMED BY: src/app/compare.rs (as its `alignment` module)

use super::*;

const GREEN: Color32 = Color32::from_rgb(25, 153, 64);
const MIN_SCALE: f32 = 0.02;
const MAX_SCALE: f32 = 50.0;
/// Degrees a turn snaps to while Shift is held.
const TURN_SNAP: f32 = 15.0;

/// `v` turned `degrees` clockwise, as the screen shows it (y runs down).
fn turned(v: Vec2, degrees: f32) -> Vec2 {
    let (sin, cos) = degrees.to_radians().sin_cos();
    vec2(cos * v.x - sin * v.y, sin * v.x + cos * v.y)
}

/// An angle brought into (-180, 180] degrees.
fn normalised(degrees: f32) -> f32 {
    let turn = degrees.rem_euclid(360.0);
    if turn > 180.0 { turn - 360.0 } else { turn }
}

/// The green sheet's corners on screen, clockwise from its own top left.
fn corners(centre: Pos2, half: Vec2, rotation: f32) -> [Pos2; 4] {
    [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)].map(|direction| centre + turned(half * direction, rotation))
}

/// The upright rectangle a turned sheet reaches the edges of.
fn reach(centre: Pos2, half: Vec2, rotation: f32) -> Rect {
    let (sin, cos) = rotation.to_radians().sin_cos();
    Rect::from_center_size(centre, 2.0 * vec2(cos.abs() * half.x + sin.abs() * half.y, sin.abs() * half.x + cos.abs() * half.y))
}

/// Project a corner's movement onto its diagonal, preserving proportions
/// and resizing around the sheet's centre rather than its opposite corner.
fn scale_by(scale: [f32; 2], factor: f32) -> [f32; 2] {
    let factor = factor.clamp(MIN_SCALE / scale[0].min(scale[1]), MAX_SCALE / scale[0].max(scale[1]));
    scale.map(|v| v * factor)
}

fn resized_scales(scale: [f32; 2], half_size: Vec2, direction: Vec2, delta: Vec2, keep: bool) -> [f32; 2] {
    if keep {
        let diagonal = half_size * vec2(scale[0], scale[1]) * direction;
        scale_by(scale, 1.0 + delta.dot(diagonal) / diagonal.length_sq().max(0.0001))
    } else {
        [
            (scale[0] + delta.x * direction.x / half_size.x.max(0.0001)).clamp(MIN_SCALE, MAX_SCALE),
            (scale[1] + delta.y * direction.y / half_size.y.max(0.0001)).clamp(MIN_SCALE, MAX_SCALE),
        ]
    }
}

fn interact_sheet(ui: &mut Ui, editor: &mut AlignEditor, sizes: [[f32; 2]; 2], k: f32, centre: Pos2) -> bool {
    let ctx = ui.ctx().clone();
    let view = ui.max_rect();
    let compared_size = vec2(sizes[1][0], sizes[1][1]);
    let top_centre = centre + vec2(editor.draft.offset[0] * sizes[0][0], editor.draft.offset[1] * sizes[0][1]) * k;
    let half = compared_size * vec2(editor.draft.scale[0], editor.draft.scale[1]) * (k * 0.5);
    let top_rect = reach(top_centre, half, editor.draft.rotation);
    let mut cancel = false;
    // Register the body first so the handles win hit testing where they overlap it.
    let body = ui.interact(top_rect.intersect(view), Id::new("align-sheet"), Sense::drag());
    let mut resized = false;
    let mut handle_hovered = false;
    let bearing = |point: Pos2| (point.y - top_centre.y).atan2(point.x - top_centre.x).to_degrees();
    // On the sheet itself, not just in the upright box its corners reach.
    let rotation = editor.draft.rotation;
    let on_sheet = move |point: Pos2| {
        let local = turned(point - top_centre, -rotation);
        local.x.abs() <= half.x && local.y.abs() <= half.y
    };
    let points = corners(top_centre, half, editor.draft.rotation);
    let grip = |corner: usize| Rect::from_center_size(points[corner], vec2(16.0, 16.0));
    let pressed_at = ctx.input(|i| i.pointer.press_origin());
    // Where and how the primary button came up this frame, if it did: later
    // motion and keys in the same frame are not part of the gesture.
    let released = ctx.input(|i| i.events.iter().find_map(|event| match event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers } => Some((*pos, modifiers.shift)),
        _ => None,
    }));
    let mut held = false;
    for (corner, direction) in [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)].into_iter().enumerate() {
        let handle = grip(corner);
        let response = ui.interact(handle, Id::new(("align-corner", corner)), Sense::drag());
        if response.hovered() || response.dragged() {
            handle_hovered = true;
            // The arrows lie along the diagonal as it's shown, turned with the sheet.
            let shown = turned(half * direction, editor.draft.rotation);
            ctx.set_cursor_icon(if editor.rotating { CursorIcon::Crosshair } else if shown.x * shown.y >= 0.0 { CursorIcon::ResizeNwSe } else { CursorIcon::ResizeNeSw });
        }
        let dragged = response.dragged_by(egui::PointerButton::Primary);
        let stopped = response.drag_stopped_by(egui::PointerButton::Primary);
        if response.drag_started_by(egui::PointerButton::Primary) {
            // A gesture belongs to the handle it was pressed on, and starts afresh.
            editor.turn_from = None;
            editor.handle = pressed_at.is_none_or(|point| handle.expand(2.0).contains(point)).then_some(corner);
        }
        if !dragged && !stopped { continue; }
        held = true;
        if editor.handle != Some(corner) { continue; }
        resized = true;
        if editor.rotating {
            // Turned by as much as the pointer has swung about the centre
            // since it was pressed, so the sheet never jumps to the pointer.
            // A turn follows the pointer's place, so it takes in the release's too.
            let sample = if stopped { released } else { response.interact_pointer_pos().map(|point| (point, ctx.input(|i| i.modifiers.shift))) };
            if let Some((pointer, shift)) = sample {
                let began = (editor.draft.rotation, bearing(pressed_at.unwrap_or(pointer - response.drag_delta())));
                let (from, pressed) = *editor.turn_from.get_or_insert(began);
                let mut rotation = from + bearing(pointer) - pressed;
                if shift { rotation = (rotation / TURN_SNAP).round() * TURN_SNAP; }
                editor.draft.rotation = normalised(rotation);
            }
        } else if dragged {
            // The handle moves along the sheet's own axes, however it's turned.
            let delta = turned(response.drag_delta(), -editor.draft.rotation);
            editor.draft.scale = resized_scales(editor.draft.scale, compared_size * (k * 0.5), direction, delta, editor.keep_proportions);
        }
        if stopped {
            editor.turn_from = None;
            editor.handle = None;
        }
    }
    if !held {
        editor.turn_from = None;
        editor.handle = None;
    }
    if body.drag_started_by(egui::PointerButton::Primary) {
        // On the sheet, and not a corner press that slipped past its handle.
        editor.moving = pressed_at.is_none_or(|point| on_sheet(point) && !(0..4).any(|corner| grip(corner).contains(point)));
    }
    if !body.dragged_by(egui::PointerButton::Primary) { editor.moving = false; }
    if editor.moving && !resized {
        let delta = body.drag_delta() / k;
        editor.draft.offset[0] += delta.x / sizes[0][0];
        editor.draft.offset[1] += delta.y / sizes[0][1];
        ctx.set_cursor_icon(CursorIcon::Grabbing);
    } else if body.hovered() && !resized && !handle_hovered && ctx.input(|i| i.pointer.hover_pos()).is_some_and(on_sheet) {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }
    if !ctx.egui_wants_keyboard_input() {
        cancel = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        // One press, and not partway through a drag: the gesture keeps the mode it began in.
        let switch = ctx.input(|i| !i.pointer.any_down() && i.events.iter().any(|event| {
            matches!(event, egui::Event::Key { key: Key::R, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())
        }));
        if switch { editor.rotating = !editor.rotating; }
        let step = if ui.input(|i| i.modifiers.shift) { 10.0 } else { 1.0 };
        for (key, direction) in [(Key::ArrowLeft, vec2(-1.0, 0.0)), (Key::ArrowRight, vec2(1.0, 0.0)), (Key::ArrowUp, vec2(0.0, -1.0)), (Key::ArrowDown, vec2(0.0, 1.0))] {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key) || i.consume_key(Modifiers::SHIFT, key)) {
                editor.draft.offset[0] += direction.x * step / (k * sizes[0][0]);
                editor.draft.offset[1] += direction.y * step / (k * sizes[0][1]);
            }
        }
    }

    cancel
}

impl Compare {
    pub(super) fn alignment_view(&mut self, ui: &mut Ui, gpu: &Gpu, now: f64) {
        let Some(mut editor) = self.aligning.take() else { return };
        let ctx = ui.ctx().clone();
        let sizes = [0, 1].map(|side| self.sides[side].sizes.as_ref().and_then(|s| s.get(editor.pair[side])).copied().unwrap_or([612.0, 792.0]));
        let mut apply = false;
        let mut cancel = false;
        let mut inherit = false;
        egui::Panel::top("compare-alignment-bar")
            .frame(Frame::NONE.fill(SURFACE).inner_margin(Margin::symmetric(12, 8)))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(if editor.all { "Align all sheets" } else { "Align page" }).strong().color(GREEN));
                    ui.label(format!("Original {} · Compared {}", editor.pair[0] + 1, editor.pair[1] + 1));
                    ui.separator();
                    ui.label(if editor.rotating { "Green: Compared · drag to move · corner handles to rotate about the centre (Shift: 15° steps)" }
                        else { "Green: Compared · drag to move · corner handles to resize" });
                    cancel = ui.button("Cancel").clicked();
                    apply = styled_button(ui, if editor.all { "Apply to all" } else { "Apply to this page" }, Tone::Primary, false).clicked();
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Corner handles");
                    ui.selectable_value(&mut editor.rotating, false, "Scale").on_hover_text("Corner handles resize the green sheet. R switches.");
                    ui.selectable_value(&mut editor.rotating, true, "Rotate").on_hover_text("Corner handles turn the green sheet about its centre. R switches.");
                    ui.separator();
                    ui.checkbox(&mut editor.keep_proportions, "Keep proportions")
                        .on_hover_text("Locks the current width-to-height ratio. Untick to stretch width and height independently.");
                    for (axis, label) in [(0, "Width"), (1, "Height")] {
                        ui.label(label);
                        let mut percent = editor.draft.scale[axis] * 100.0;
                        if ui.add(egui::DragValue::new(&mut percent).speed(0.1).range(MIN_SCALE * 100.0..=MAX_SCALE * 100.0).suffix("%")).changed() {
                            if editor.keep_proportions {
                                editor.draft.scale = scale_by(editor.draft.scale, percent / (100.0 * editor.draft.scale[axis]));
                            } else {
                                editor.draft.scale[axis] = percent / 100.0;
                            }
                        }
                    }
                    ui.label("Angle");
                    let mut angle = editor.draft.rotation;
                    // Taken when typing ends, so a half-typed number isn't normalised under the cursor.
                    let field = egui::DragValue::new(&mut angle).speed(0.1).max_decimals(2).suffix("°").update_while_editing(false);
                    if ui.add(field).on_hover_text("Degrees clockwise about the sheet's centre.").changed() && angle.is_finite() {
                        editor.draft.rotation = normalised(angle);
                    }
                    if ui.button("Centre sheets").clicked() {
                        editor.draft.offset = [0.0; 2];
                    }
                    if ui.button("Reset size, angle and position").clicked() {
                        editor.draft = Alignment::default();
                    }
                    ui.separator();
                    if ui.button("−").clicked() { editor.zoom = (editor.zoom / 1.25).max(0.25); }
                    if ui.button("+").clicked() { editor.zoom = (editor.zoom * 1.25).min(12.0); }
                    if ui.button("Fit view").clicked() { editor.zoom = 1.0; editor.pan = Vec2::ZERO; }
                    ui.label("Ctrl+wheel: zoom · middle drag: pan · arrows: nudge · R: scale/rotate · Esc: cancel");
                    if editor.all {
                        if !self.alignments.pages.is_empty() {
                            ui.label(format!("{} custom page alignment(s) will be kept", self.alignments.pages.len()));
                        }
                    } else if self.alignments.pages.contains_key(&editor.pair) {
                        inherit = ui.button("Use document alignment").clicked();
                    }
                });
            });

        let view = ui.available_rect_before_wrap();
        let fit = ((view.width() - 100.0).max(1.0) / sizes[0][0].max(sizes[1][0]))
            .min((view.height() - 100.0).max(1.0) / sizes[0][1].max(sizes[1][1]));
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| view.contains(*p));
        if let Some(pointer) = hover {
            let zoom = ui.input(|i| i.zoom_delta());
            if zoom != 1.0 {
                let before = editor.zoom;
                editor.zoom = (editor.zoom * zoom).clamp(0.25, 12.0);
                let ratio = editor.zoom / before;
                editor.pan = (editor.pan + view.center().to_vec2() - pointer.to_vec2()) * ratio
                    + pointer.to_vec2() - view.center().to_vec2();
            }
            if ui.input(|i| i.pointer.middle_down()) {
                editor.pan += ui.input(|i| i.pointer.delta());
                ctx.set_cursor_icon(CursorIcon::Grabbing);
            }
        }
        let k = fit * editor.zoom;
        let original_size = vec2(sizes[0][0], sizes[0][1]);
        let compared_size = vec2(sizes[1][0], sizes[1][1]);
        let centre = view.center() + editor.pan;
        let mut canvas = ui.new_child(egui::UiBuilder::new().max_rect(view));
        canvas.set_clip_rect(view.intersect(ui.clip_rect()));
        cancel |= interact_sheet(&mut canvas, &mut editor, sizes, k, centre);

        let painter = canvas.painter().clone();
        painter.rect_filled(view, CornerRadius::ZERO, BG);
        let original_rect = Rect::from_center_size(centre, original_size * k);
        let top_centre = centre + vec2(editor.draft.offset[0] * sizes[0][0], editor.draft.offset[1] * sizes[0][1]) * k;
        let top_rect = Rect::from_center_size(top_centre, compared_size * vec2(editor.draft.scale[0], editor.draft.scale[1]) * k);
        let mut budget = DRAW_PER_FRAME;
        let mut drawing = false;
        for (side, rect, turn) in [(ORIGINAL, original_rect, 0.0), (COMPARED, top_rect, editor.draft.rotation)] {
            drawing |= self.drawings.cell(gpu, &painter, Content::AlignmentSheet { side, page: editor.pair[side] }, rect, [sizes[side], [0.0; 2]],
                // The cached sheet is already stretched to this rectangle, and only turned as it's shown.
                rect.width() / sizes[side][0], turn, ctx.pixels_per_point(), now, &mut budget);
        }
        let points = corners(top_centre, top_rect.size() * 0.5, editor.draft.rotation);
        painter.add(Shape::closed_line(points.to_vec(), Stroke::new(2.0, GREEN)));
        for point in points {
            // Round handles turn, square ones resize.
            let radius = CornerRadius::same(if editor.rotating { 5 } else { 2 });
            let handle = Rect::from_center_size(point, vec2(10.0, 10.0));
            painter.rect_filled(handle, radius, SURFACE);
            painter.rect_stroke(handle, radius, Stroke::new(2.0, GREEN), StrokeKind::Inside);
        }
        self.want(&[(ORIGINAL, editor.pair[0]), (COMPARED, editor.pair[1])], now);
        if drawing { ctx.request_repaint(); }
        ui.allocate_rect(view, Sense::hover());
        if apply || inherit {
            self.alignment_changed();
            if inherit {
                self.alignments.pages.remove(&editor.pair);
            } else if editor.all {
                self.alignments.document = Some(editor.draft);
            } else {
                self.alignments.pages.insert(editor.pair, editor.draft);
            }
            self.pan = None;
            ctx.request_repaint();
        } else if !cancel {
            self.aligning = Some(editor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> AlignEditor {
        AlignEditor { pair: [0, 0], all: false, draft: Alignment::default(), zoom: 1.0, pan: Vec2::ZERO, keep_proportions: true, rotating: false, turn_from: None, handle: None, moving: false }
    }

    #[test]
    fn a_turned_sheet_moves_only_when_grabbed_on_the_sheet() {
        let mut sheet = editor();
        sheet.draft.rotation = 45.0;
        // Inside the upright box the corners reach, but off the turned sheet.
        gesture(&mut sheet, pos2(520.0, 420.0), pos2(560.0, 440.0), egui::PointerButton::Primary);
        assert_eq!(sheet.draft.offset, [0.0; 2]);
        gesture(&mut sheet, pos2(420.0, 320.0), pos2(460.0, 340.0), egui::PointerButton::Primary);
        assert_eq!(sheet.draft.offset, [0.2, 0.1]);
    }

    #[test]
    fn rotate_mode_turns_the_sheet_about_its_centre_by_the_pointers_swing() {
        let mut turned_sheet = editor();
        turned_sheet.rotating = true;
        // From the bottom-right corner (45 degrees) to straight below the centre (90).
        gesture(&mut turned_sheet, pos2(500.0, 400.0), pos2(400.0, 450.0), egui::PointerButton::Primary);
        assert!((turned_sheet.draft.rotation - 45.0).abs() < 0.01, "{}", turned_sheet.draft.rotation);
        assert_eq!(turned_sheet.draft.scale, [1.0; 2], "turning must not resize");
        assert_eq!(turned_sheet.draft.offset, [0.0; 2], "the centre stays put");
        // Back in Scale mode the handles sit on the turned corners and still resize.
        turned_sheet.rotating = false;
        turned_sheet.draft.rotation = 90.0;
        gesture(&mut turned_sheet, pos2(500.0, 400.0), pos2(550.0, 450.0), egui::PointerButton::Primary);
        assert!((turned_sheet.draft.scale[0] - 1.5).abs() < 1e-4 && (turned_sheet.draft.scale[1] - 1.5).abs() < 1e-4, "{:?}", turned_sheet.draft.scale);
        assert_eq!(turned_sheet.draft.rotation, 90.0);
        assert_eq!(normalised(270.0), -90.0);
        assert_eq!(normalised(-190.0), 170.0);
    }

    fn gesture(editor: &mut AlignEditor, from: Pos2, to: Pos2, button: egui::PointerButton) {
        gesture_then(editor, from, to, button, vec![]);
    }

    /// A drag whose release arrives in one frame with the events `after` it.
    fn gesture_then(editor: &mut AlignEditor, from: Pos2, to: Pos2, button: egui::PointerButton, after: Vec<egui::Event>) {
        let ctx = egui::Context::default();
        let frame = |editor: &mut AlignEditor, events| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), events, ..Default::default() };
            let mut output = ctx.run_ui(raw, |ui| {
                interact_sheet(ui, editor, [[200.0; 2]; 2], 1.0, pos2(400.0, 300.0));
            });
            output.textures_delta.clear();
        };
        frame(editor, vec![]);
        frame(editor, vec![egui::Event::PointerMoved(from)]);
        frame(editor, vec![egui::Event::PointerButton { pos: from, button, pressed: true, modifiers: Modifiers::NONE }]);
        frame(editor, vec![egui::Event::PointerMoved(to)]);
        let mut last = vec![egui::Event::PointerButton { pos: to, button, pressed: false, modifiers: Modifiers::NONE }];
        last.extend(after);
        frame(editor, last);
    }

    #[test]
    fn a_turn_ends_where_the_button_came_up_and_the_next_starts_afresh() {
        let mut sheet = editor();
        sheet.rotating = true;
        // The pointer swings on to the left of the centre in the frame of the release.
        gesture_then(&mut sheet, pos2(500.0, 400.0), pos2(400.0, 450.0), egui::PointerButton::Primary, vec![egui::Event::PointerMoved(pos2(250.0, 300.0))]);
        assert!((sheet.draft.rotation - 45.0).abs() < 0.01, "{}", sheet.draft.rotation);
        assert!(sheet.turn_from.is_none() && sheet.handle.is_none(), "nothing of the turn outlives it");
        // Pressed beside the sheet, then moved on to a handle: that's not a grab of it.
        let before = sheet.draft;
        gesture(&mut sheet, pos2(560.0, 300.0), pos2(400.0, 441.0), egui::PointerButton::Primary);
        assert_eq!(sheet.draft, before);
    }

    #[test]
    fn dragging_a_corner_resizes_while_dragging_the_body_moves() {
        let mut resized = editor();
        gesture(&mut resized, pos2(500.0, 400.0), pos2(550.0, 450.0), egui::PointerButton::Primary);
        assert_eq!(resized.draft.scale, [1.5; 2]);
        assert_eq!(resized.draft.offset, [0.0; 2], "the corner must not drag the body");
        let mut moved = editor();
        gesture(&mut moved, pos2(400.0, 300.0), pos2(450.0, 330.0), egui::PointerButton::Primary);
        assert_eq!(moved.draft.scale, [1.0; 2]);
        assert_eq!(moved.draft.offset, [0.25, 0.15]);
        let mut middle = editor();
        gesture(&mut middle, pos2(500.0, 400.0), pos2(550.0, 450.0), egui::PointerButton::Middle);
        assert_eq!(middle.draft, Alignment::default(), "panning must not change the alignment");
    }

    #[test]
    fn corner_resizing_preserves_proportions_and_centre() {
        let half = vec2(200.0, 100.0);
        assert_eq!(resized_scales([1.0; 2], half, vec2(1.0, 1.0), half, true), [2.0; 2]);
        assert_eq!(resized_scales([1.0; 2], half, vec2(-1.0, -1.0), -half, true), [2.0; 2]);
        assert_eq!(resized_scales([1.0; 2], half, vec2(1.0, 1.0), vec2(-100.0, 200.0), true), [1.0; 2]);
        assert_eq!(resized_scales([1.0; 2], half, vec2(1.0, 1.0), -half * 10.0, true), [MIN_SCALE; 2]);
    }

    #[test]
    fn unlocked_corner_stretches_each_axis_and_relocking_keeps_the_new_ratio() {
        let mut stretched = editor();
        stretched.keep_proportions = false;
        gesture(&mut stretched, pos2(500.0, 400.0), pos2(550.0, 400.0), egui::PointerButton::Primary);
        assert_eq!(stretched.draft.scale, [1.5, 1.0]);
        assert_eq!(stretched.draft.offset, [0.0; 2]);
        stretched.keep_proportions = true;
        gesture(&mut stretched, pos2(550.0, 400.0), pos2(700.0, 500.0), egui::PointerButton::Primary);
        assert_eq!(stretched.draft.scale, [3.0, 2.0]);
        assert_eq!(stretched.draft.offset, [0.0; 2]);
    }
}
