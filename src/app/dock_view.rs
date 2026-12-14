//! Dock rails, pane geometry and pointer gestures for the app layout.
//!
//! PATH: src/app/dock_view.rs
//! CONSUMED BY: App::ui. Drag and resize previews are paint-only; the viewer's
//! available rect follows committed dock state, never a pointer in flight.

use super::dock::{DockLayout, Side::{self, Left, Right}, Slot::{self, Lower, Upper}, Tab};
use super::*;

const RAIL_WIDTH: f32 = 40.0;
const DIVIDER: f32 = 6.0;
const VIEWER_RESERVE: f32 = 160.0;
const PRIMARY: egui::PointerButton = egui::PointerButton::Primary;

#[derive(Clone, Copy)]
struct TabDrag {
    tab: Tab,
    source: Id,
}

struct RailView {
    side: Side,
    rect: Rect,
    rows: Vec<(Tab, Rect)>,
}

impl RailView {
    fn insertion(&self, tab: Tab, y: f32) -> (usize, Rect) {
        let before = self.rows.partition_point(|(_, rect)| rect.center().y < y);
        let index = self.rows[..before].iter().filter(|(row, _)| *row != tab).count();
        let line = self.rows.get(before).map(|(_, rect)| rect.top() - 2.0)
            .or_else(|| self.rows.last().map(|(_, rect)| rect.bottom() + 2.0))
            .unwrap_or(self.rect.top() + 6.0);
        let line = line.min(self.rect.bottom() - 2.0);
        (index, Rect::from_center_size(pos2(self.rect.center().x, line), vec2(self.rect.width() - 8.0, 3.0)))
    }
}

struct ColumnView {
    side: Side,
    rect: Rect,
    panes: Vec<(Tab, Rect)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drop {
    Move(Side, usize),
    Split(Tab, Slot),
}

impl Drop {
    fn apply(self, dock: &mut DockLayout, tab: Tab) -> bool {
        match self {
            Self::Move(side, index) => dock.move_to(tab, side, index),
            Self::Split(target, slot) => dock.split(tab, target, slot),
        }
    }
}

fn drop_at(dock: &DockLayout, tab: Tab, point: Pos2, rails: &[RailView], columns: &[ColumnView], empty_right: Option<Rect>) -> Option<(Drop, Rect)> {
    let candidate = if let Some(rail) = rails.iter().find(|rail| rail.rect.contains(point)) {
        let (index, marker) = rail.insertion(tab, point.y);
        (Drop::Move(rail.side, index), marker)
    } else if let Some(rect) = empty_right.filter(|rect| rect.contains(point)) {
        (Drop::Move(Right, 0), rect.shrink(2.0))
    } else {
        let column = columns.iter().find(|column| column.rect.contains(point))?;
        let &(target, pane) = column.panes.iter().find(|(_, pane)| pane.contains(point))?;
        let slot = if point.y < pane.center().y { Upper } else { Lower };
        let (upper, _, lower) = split_rect(column.rect, dock.ratio(column.side));
        (Drop::Split(target, slot), if slot == Upper { upper } else { lower })
    };
    // In particular, don't advertise a split on a full side if the model
    // would reject it. Running the same command on a copy keeps this in sync.
    let mut preview = dock.clone();
    candidate.0.apply(&mut preview, tab).then_some(candidate)
}

fn split_rect(rect: Rect, ratio: f32) -> (Rect, Rect, Rect) {
    let gap = DIVIDER.min(rect.height());
    let y = rect.top() + (rect.height() - gap) * ratio;
    (
        Rect::from_min_max(rect.min, pos2(rect.right(), y)),
        Rect::from_min_max(pos2(rect.left(), y), pos2(rect.right(), y + gap)),
        Rect::from_min_max(pos2(rect.left(), y + gap), rect.max),
    )
}

fn dock_panel(side: Side, left_id: &'static str, right_id: &'static str) -> egui::Panel {
    match side {
        Left => egui::Panel::left(Id::unique(left_id)),
        Right => egui::Panel::right(Id::unique(right_id)),
    }
    // The custom width handle paints the separator; don't reserve egui's
    // separator margin inside the model's committed width.
    .show_separator_line(false).resizable(false).frame(Frame::NONE.fill(SURFACE))
}

fn dock_overlay(ui: &Ui) -> egui::Painter {
    ui.ctx().layer_painter(LayerId::new(Order::Foreground, Id::unique("dock-preview")))
}

fn tab_icon(tab: Tab, kept: usize) -> (Icon, String) {
    let (icon, text) = match tab {
        Tab::Details => (Icon::Details, "Details — what the tool in hand is set to"),
        Tab::Tools => return (Icon::Tools, format!("Tools — the {kept} kept by name")),
        Tab::Find => (Icon::Find, "Find — search the document (Ctrl+F)"),
        Tab::Scale => (Icon::Scale, "Scale — what this page measures at"),
        Tab::Layers => (Icon::Layers, "Layers — show, lock and order what is drawn"),
        Tab::Pins => (Icon::Pin, "Pins — shortcuts to places in this document"),
        Tab::Markdown => (Icon::Markdown, "Markdown — edit source with live page preview"),
        Tab::Signatures => (Icon::Signature, "Signatures — create/import a digital ID, sign a copy or verify"),
    };
    (icon, text.to_owned())
}

impl App {
    /// Lay out the committed rails and panes before the central viewer. In
    /// fallback mode only the Signatures tab and its pane are interactive.
    pub(super) fn dock_ui(&mut self, ui: &mut Ui, signatures_only: bool) {
        let viewport = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        let drag_id = ui.make_persistent_id("dock-tab-drag");
        let ctx = ui.ctx().clone();
        let cancelled = ctx.input(|i| !i.focused || i.key_pressed(Key::Escape));
        let mut drag = if cancelled || signatures_only { None } else { ctx.data(|data| data.get_temp::<TabDrag>(drag_id)) };
        let mut clicked = None;
        let mut rails = Vec::with_capacity(2);
        let mut columns = Vec::with_capacity(2);
        let mut visible = [[None; 2]; 2];
        let mut preferred = [0.0_f32; 2];
        let mut rail_space = 0.0;

        // Build both rails first so the two pane columns share the same
        // width budget, leaving the center usable on smaller windows.
        for (idx, side) in [Left, Right].into_iter().enumerate() {
            let allowed = |tab| !signatures_only || tab == Tab::Signatures;
            visible[idx] = [Upper, Lower].map(|slot| self.prefs.dock.visible(side, slot).filter(|&tab| allowed(tab)));
            if visible[idx].iter().any(Option::is_some) {
                preferred[idx] = self.prefs.dock.width(side);
            }
            let tabs: Vec<_> = self.prefs.dock.rail(side).iter().copied().filter(|&tab| allowed(tab)).collect();
            if tabs.is_empty() && (side == Right || signatures_only) { continue; }
            let frame = Frame::NONE.fill(SURFACE).inner_margin(Margin::symmetric(4, 6));
            let rail = dock_panel(side, "tool-rail", "tool-rail-right").exact_size(RAIL_WIDTH).frame(frame).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                let kept = self.tools.saved_count();
                tabs.into_iter().map(|tab| {
                    let (icon, hover) = tab_icon(tab, kept);
                    let response = rail_button(ui, icon, self.prefs.dock.is_visible(tab), !signatures_only).on_hover_text(hover);
                    if !cancelled && !signatures_only && response.drag_started_by(PRIMARY) {
                        drag = Some(TabDrag { tab, source: response.id });
                    }
                    if response.clicked() { clicked = Some(tab); }
                    (tab, response.rect)
                }).collect()
            });
            let rect = rail.response.rect.intersect(viewport);
            rail_space += rect.width();
            rails.push(RailView { side, rect, rows: rail.inner });
        }

        let budget = (viewport.width() - rail_space - VIEWER_RESERVE).max(0.0);
        for (idx, side) in [Left, Right].into_iter().enumerate() {
            // Either side can have the unused half of the other's budget.
            let max_width = budget - preferred[1 - idx].min(budget * 0.5);
            let width = preferred[idx].min(max_width);
            if width <= 0.0 { continue; }
            let ratio = self.prefs.dock.ratio(side);
            let panel = dock_panel(side, "tool-settings", "tool-settings-right").exact_size(width).show(ui, |ui| {
                let rect = ui.max_rect();
                let (upper, divider, lower) = split_rect(rect, ratio);
                let split = visible[idx].iter().all(Option::is_some);
                let mut panes = Vec::with_capacity(2);
                for (tab, pane) in visible[idx].into_iter().zip([upper, lower]) {
                    let Some(tab) = tab else { continue };
                    let pane = if split { pane } else { rect };
                    let mut body = ui.new_child(egui::UiBuilder::new().id_salt(("dock-pane", tab as u8)).max_rect(pane));
                    body.shrink_clip_rect(pane);
                    self.dock_pane_body(&mut body, tab);
                    panes.push((tab, pane));
                }

                if split && rect.height() > DIVIDER {
                    let top = rect.top() + DIVIDER * 0.5;
                    let height = rect.height() - DIVIDER;
                    let limit = |y| {
                        let mut preview = self.prefs.dock.clone();
                        preview.set_ratio(side, (y - top) / height);
                        top + height * preview.ratio(side)
                    };
                    if let Some(y) = resize_line(ui, "dock-divider", divider, false, limit) {
                        self.change_dock(|d| { d.set_ratio(side, (y - top) / height); });
                        ctx.request_repaint();
                    }
                }
                let (edge, fixed, dir) = if side == Left { (rect.right(), rect.left(), 1.0) } else { (rect.left(), rect.right(), -1.0) };
                let handle = Rect::from_center_size(pos2(edge, rect.center().y), vec2(8.0, rect.height()));
                let limit = |x| {
                    let mut preview = self.prefs.dock.clone();
                    preview.set_width(side, (x - fixed) * dir);
                    fixed + dir * preview.width(side).min(max_width)
                };
                if let Some(x) = resize_line(ui, "dock-width", handle, true, limit) {
                    self.change_dock(|d| { d.set_width(side, (x - fixed) * dir); });
                    ctx.request_repaint();
                }
                ColumnView { side, rect: rect.intersect(viewport), panes }
            });
            columns.push(panel.inner);
        }

        if let Some(tab) = clicked {
            self.toggle_tool_panel(tab);
            ctx.request_repaint();
        }
        if let Some(active) = drag {
            let (point, down, released) = ctx.input(|i| (i.pointer.interact_pos(), i.pointer.button_down(PRIMARY), i.pointer.button_released(PRIMARY)));
            // The unoccupied side has a drop band on the viewer, not a panel.
            let empty_right = self.prefs.dock.rail(Right).is_empty().then(|| {
                Rect::from_min_max(pos2(viewport.right() - RAIL_WIDTH, viewport.top()), viewport.max).intersect(ui.available_rect_before_wrap())
            }).filter(|rect| rect.width() >= 8.0);
            if let Some(point) = point {
                let target = drop_at(&self.prefs.dock, active.tab, point, &rails, &columns, empty_right);
                if released && ctx.drag_stopped_id() == Some(active.source) {
                    if let Some((target, _)) = target {
                        self.change_dock(|d| { target.apply(d, active.tab); });
                        ctx.request_repaint();
                    }
                } else if down {
                    let painter = dock_overlay(ui);
                    if let Some(rect) = empty_right {
                        painter.rect(rect.shrink(2.0), 4.0, ACCENT_SOFT.gamma_multiply(0.75), Stroke::new(1.0, ACCENT_SOFT_BORDER), StrokeKind::Inside);
                    }
                    if let Some((_, rect)) = target {
                        painter.rect(rect, 2.0, ACCENT.gamma_multiply(0.26), Stroke::new(2.0, ACCENT), StrokeKind::Inside);
                    }
                    let ghost = Rect::from_min_size(point + vec2(7.0, 7.0), vec2(28.0, 28.0));
                    painter.rect(ghost, 4.0, SURFACE, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
                    icons::paint(&painter, ghost.shrink(4.0), tab_icon(active.tab, 0).0, ACCENT_TEXT);
                    ctx.set_cursor_icon(if target.is_some() { CursorIcon::Grabbing } else { CursorIcon::NotAllowed });
                }
            }
            if !down { drag = None; }
        }
        ctx.data_mut(|data| {
            if let Some(drag) = drag { data.insert_temp(drag_id, drag); }
            else { data.remove::<TabDrag>(drag_id); }
        });
    }
}

/// The hit strip stays still during the gesture. Return a coordinate only
/// for a completed primary-button drag, so both dimensions save once.
fn resize_line(ui: &Ui, key: &str, handle: Rect, vertical: bool, limit: impl FnOnce(f32) -> f32) -> Option<f32> {
    let axis = |p: Pos2| if vertical { p.x } else { p.y };
    let center = axis(handle.center());
    let line = |at| if vertical { [pos2(at, handle.top()), pos2(at, handle.bottom())] }
        else { [pos2(handle.left(), at), pos2(handle.right(), at)] };
    let cursor = if vertical { CursorIcon::ResizeHorizontal } else { CursorIcon::ResizeVertical };
    let id = ui.make_persistent_id(key);
    let response = ui.interact(handle, id, Sense::drag()).on_hover_cursor(cursor);
    ui.painter().line_segment(line(center), Stroke::new(if response.hovered() { 2.0 } else { 1.0 }, if response.hovered() { ACCENT } else { BORDER }));
    let ctx = ui.ctx();
    let (cancelled, origin) = ctx.input(|i| (!i.focused || i.key_pressed(Key::Escape), i.pointer.press_origin()));
    let started = response.drag_started_by(PRIMARY);
    let offset = ctx.data_mut(|data| {
        if cancelled {
            data.remove::<f32>(id);
        } else if let Some(origin) = origin.filter(|_| started) {
            data.insert_temp(id, center - axis(origin));
        }
        data.get_temp::<f32>(id)
    });
    let at = response.interact_pointer_pos().zip(offset).map(|(point, offset)| limit(axis(point) + offset));
    if response.dragged_by(PRIMARY) {
        if let Some(at) = at {
            ctx.set_cursor_icon(cursor);
            dock_overlay(ui).line_segment(line(at), Stroke::new(2.0, ACCENT));
        }
    } else {
        ctx.data_mut(|data| data.remove::<f32>(id));
    }
    at.filter(|&at| response.drag_stopped_by(PRIMARY) && (at - center).abs() >= 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{app_with_a_document, HeadlessOutput};
    use egui::Event;

    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<Event>) -> Rect {
        let mut viewer = Rect::NOTHING;
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))), events, ..Default::default() };
        let _output = HeadlessOutput(ctx.run_ui(raw, |ui| {
            app.dock_ui(ui, false);
            viewer = ui.available_rect_before_wrap();
        }));
        viewer
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PRIMARY, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn drag_to_empty_right_only_allocates_after_release() {
        let (mut app, ctx) = app_with_a_document();
        app.prefs.dock = DockLayout::default();
        app.prefs.dock.reveal(Tab::Details);
        let viewer = frame(&mut app, &ctx, vec![]);
        let tab = pos2(20.0, viewer.top() + 21.0);
        let right = pos2(viewer.right() - 18.0, tab.y);
        frame(&mut app, &ctx, vec![Event::PointerMoved(tab), button(tab, true)]);
        assert_eq!(frame(&mut app, &ctx, vec![Event::PointerMoved(right)]), viewer);
        assert!(app.prefs.dock.rail(Right).is_empty());
        frame(&mut app, &ctx, vec![button(right, false)]);
        assert_eq!(app.prefs.dock.rail(Right), &[Tab::Details]);
        assert_eq!(app.prefs.dock.visible(Right, Upper), Some(Tab::Details));
        let moved = frame(&mut app, &ctx, vec![]);
        assert!(moved.right() < viewer.right());
        assert!(moved.left() < viewer.left());
    }

    #[test]
    fn escape_cancels_a_tab_drag_without_toggling_the_pane() {
        let (mut app, ctx) = app_with_a_document();
        app.prefs.dock = DockLayout::default();
        app.prefs.dock.reveal(Tab::Details);
        let before = app.prefs.dock.clone();
        let viewer = frame(&mut app, &ctx, vec![]);
        let source = pos2(20.0, viewer.top() + 21.0);
        let target = pos2(viewer.right() - 18.0, source.y);
        frame(&mut app, &ctx, vec![Event::PointerMoved(source), button(source, true)]);
        frame(&mut app, &ctx, vec![Event::PointerMoved(target)]);
        frame(&mut app, &ctx, vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert_eq!(frame(&mut app, &ctx, vec![button(target, false)]), viewer);
        assert_eq!(app.prefs.dock, before);
    }

    #[test]
    fn rail_indices_exclude_the_source_tab() {
        let rail = RailView {
            side: Left,
            rect: Rect::from_min_size(Pos2::ZERO, vec2(40.0, 800.0)),
            rows: [Tab::Details, Tab::Tools, Tab::Find].into_iter().enumerate().map(|(i, tab)| {
                (tab, Rect::from_min_size(pos2(4.0, 6.0 + i as f32 * 34.0), vec2(32.0, 30.0)))
            }).collect(),
        };
        assert_eq!(rail.insertion(Tab::Details, 110.0).0, 2);
        assert_eq!(rail.insertion(Tab::Find, 30.0).0, 1);
        assert_eq!(rail.insertion(Tab::Pins, 110.0).0, 3);
    }

    #[test]
    fn split_and_resize_commit_on_release() {
        let (mut app, ctx) = app_with_a_document();
        app.prefs.dock = DockLayout::default();
        app.prefs.dock.reveal(Tab::Details);
        let viewer = frame(&mut app, &ctx, vec![]);
        let tab = pos2(20.0, viewer.top() + 55.0);
        let lower = pos2(110.0, viewer.bottom() - 50.0);
        frame(&mut app, &ctx, vec![Event::PointerMoved(tab), button(tab, true)]);
        assert_eq!(frame(&mut app, &ctx, vec![Event::PointerMoved(lower)]), viewer);
        assert_eq!(app.prefs.dock.visible(Left, Lower), None);
        frame(&mut app, &ctx, vec![button(lower, false)]);
        assert_eq!(app.prefs.dock.visible(Left, Lower), Some(Tab::Tools));
        assert_eq!(app.prefs.dock.visible(Left, Upper), Some(Tab::Details));
        frame(&mut app, &ctx, vec![]);

        let divider = pos2(110.0, viewer.center().y);
        let lower = divider + vec2(0.0, 100.0);
        frame(&mut app, &ctx, vec![Event::PointerMoved(divider), button(divider, true)]);
        frame(&mut app, &ctx, vec![Event::PointerMoved(lower)]);
        assert_eq!(app.prefs.dock.ratio(Left), 0.5);
        frame(&mut app, &ctx, vec![button(lower, false)]);
        assert!(app.prefs.dock.ratio(Left) > 0.6);

        let width = app.prefs.dock.width(Left);
        let edge = pos2(viewer.left() - 2.0, divider.y);
        let wider = edge + vec2(70.0, 0.0);
        frame(&mut app, &ctx, vec![Event::PointerMoved(edge), button(edge, true)]);
        assert_eq!(frame(&mut app, &ctx, vec![Event::PointerMoved(wider)]), viewer);
        assert_eq!(app.prefs.dock.width(Left), width);
        frame(&mut app, &ctx, vec![button(wider, false)]);
        assert!((app.prefs.dock.width(Left) - (width + 70.0)).abs() < 1.0, "width after drag: {} (started at {width})", app.prefs.dock.width(Left));
        assert!(frame(&mut app, &ctx, vec![]).left() > viewer.left());
    }
}
