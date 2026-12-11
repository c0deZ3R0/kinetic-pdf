//! Shared buttons, swatches, quote cards and other small UI pieces.
//!
//! PATH: src/app/widgets.rs
//! CONSUMED BY: toolbar, dock, status bar and feature panels.

use super::*;

/// Every button in the app. Painted by hand rather than with egui's `Button`
/// so hover and press states can have their own colours per tone. Respects a
/// disabled parent `Ui`.
pub(super) fn paint_button(ui: &mut Ui, text: &str, font: FontId, tone: Tone, selected: bool, min_size: Vec2) -> egui::Response {
    paint_button_tall(ui, text, font, tone, selected, min_size, 30.0)
}

/// `paint_button` with the row height said out loud, for the slim bar above
/// the quantities, whose buttons are shorter than the toolbar's.
pub(super) fn paint_button_tall(
    ui: &mut Ui,
    text: &str,
    font: FontId,
    tone: Tone,
    selected: bool,
    min_size: Vec2,
    height: f32,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    let slim = height < 28.0;
    let padding = match tone {
        _ if slim => 8.0,
        Tone::Ghost | Tone::Danger => 10.0,
        _ => 10.0,
    };
    let size = vec2(galley.size().x + 2.0 * padding, height).max(min_size);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }

    let enabled = ui.is_enabled();
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let pick = |idle: Color32, hover: Color32, press: Color32| {
        if pressed {
            press
        } else if hovered {
            hover
        } else {
            idle
        }
    };
    let (mut fill, border, mut ink) = match tone {
        Tone::Primary => (pick(ACCENT, ACCENT_HOVER, ACCENT_PRESSED), Color32::TRANSPARENT, Color32::WHITE),
        Tone::Secondary if selected => (pick(ACCENT_SOFT, ACCENT_SOFT, ACCENT_SOFT_BORDER), ACCENT_SOFT_BORDER, ACCENT_TEXT),
        Tone::Secondary => (pick(SURFACE, HOVER_FILL, PRESSED_FILL), INPUT_BORDER, TEXT),
        Tone::Ghost => (pick(Color32::TRANSPARENT, HOVER_FILL, PRESSED_FILL), Color32::TRANSPARENT, MUTED),
        Tone::Danger => (pick(Color32::TRANSPARENT, DANGER_SOFT, DANGER_PRESSED), Color32::TRANSPARENT, DANGER),
    };
    if !enabled {
        if matches!(tone, Tone::Primary) {
            fill = fill.gamma_multiply(0.45);
        } else {
            ink = SUBTLE;
        }
    }

    let painter = ui.painter();
    let radius = CornerRadius::same(CONTROL_RADIUS);
    painter.rect(rect, radius, fill, Stroke::new(1.0, border), StrokeKind::Inside);
    if response.has_focus() {
        painter.rect_stroke(rect.expand(2.0), radius, Stroke::new(2.0, ACCENT), StrokeKind::Outside);
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, ink);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

pub(super) fn styled_button(ui: &mut Ui, text: &str, tone: Tone, selected: bool) -> egui::Response {
    paint_button(ui, text, FontId::proportional(13.5), tone, selected, Vec2::ZERO)
}

/// The status bar's button: the same tones as the toolbar's, drawn shorter
/// and in smaller type so the bar stays a thin strip.
pub(super) fn slim_button(ui: &mut Ui, text: &str, tone: Tone, selected: bool) -> egui::Response {
    paint_button_tall(ui, text, FontId::proportional(12.0), tone, selected, Vec2::ZERO, SLIM_HEIGHT)
}

/// A slim square, for the one-glyph zoom buttons.
pub(super) fn slim_icon_button(ui: &mut Ui, glyph: &str) -> egui::Response {
    let size = vec2(SLIM_HEIGHT, SLIM_HEIGHT);
    paint_button_tall(ui, glyph, FontId::monospace(13.0), Tone::Secondary, false, size, SLIM_HEIGHT)
}

/// How tall everything in the status bar is.
pub(super) const SLIM_HEIGHT: f32 = 22.0;

/// A tool button showing what it does rather than saying it: the same square
/// as every other, with one of `icons::Icon` drawn inside. What it is called
/// belongs on the hover text, which every caller gives it.
pub(super) fn tool_button(ui: &mut Ui, icon: icons::Icon, tone: Tone, selected: bool) -> egui::Response {
    tool_button_sized(ui, icon, tone, selected, vec2(32.0, 30.0))
}

/// A tool button on the status bar, drawn to the slim row's height.
pub(super) fn slim_tool_button(ui: &mut Ui, icon: icons::Icon, tone: Tone, selected: bool) -> egui::Response {
    tool_button_sized(ui, icon, tone, selected, vec2(SLIM_HEIGHT + 4.0, SLIM_HEIGHT))
}

pub(super) fn tool_button_sized(ui: &mut Ui, icon: icons::Icon, tone: Tone, selected: bool, size: Vec2) -> egui::Response {
    tool_button_with_sense(ui, icon, tone, selected, size, Sense::click())
}

/// A rail tab is both a button and a drag source, with the same appearance
/// and keyboard click behavior as a toolbar button.
pub(super) fn rail_button(ui: &mut Ui, icon: icons::Icon, selected: bool, draggable: bool) -> egui::Response {
    let sense = if draggable { Sense::click_and_drag() } else { Sense::click() };
    tool_button_with_sense(ui, icon, Tone::Secondary, selected, vec2(32.0, 30.0), sense)
}

fn tool_button_with_sense(ui: &mut Ui, icon: icons::Icon, tone: Tone, selected: bool, size: Vec2, sense: Sense) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if !ui.is_rect_visible(rect) {
        return response;
    }

    let enabled = ui.is_enabled();
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let pick = |idle: Color32, hover: Color32, press: Color32| {
        if pressed {
            press
        } else if hovered {
            hover
        } else {
            idle
        }
    };
    let (fill, border, mut ink) = match tone {
        Tone::Secondary if selected => (pick(ACCENT_SOFT, ACCENT_SOFT_BORDER, ACCENT_SOFT_BORDER), ACCENT_SOFT_BORDER, pick(ACCENT_TEXT, ACCENT_HOVER, ACCENT_PRESSED)),
        Tone::Ghost => (pick(Color32::TRANSPARENT, ACCENT_SOFT, ACCENT_SOFT_BORDER), Color32::TRANSPARENT, pick(MUTED, ACCENT_TEXT, ACCENT_PRESSED)),
        _ => (pick(Color32::TRANSPARENT, ACCENT_SOFT, ACCENT_SOFT_BORDER), pick(Color32::TRANSPARENT, ACCENT_SOFT_BORDER, ACCENT), pick(TEXT, ACCENT_TEXT, ACCENT_PRESSED)),
    };
    if !enabled {
        ink = SUBTLE;
    }

    let painter = ui.painter();
    let slim = size.y < 28.0;
    painter.rect(rect, CornerRadius::same(CONTROL_RADIUS), fill, Stroke::new(1.0, border), StrokeKind::Inside);
    if response.has_focus() {
        painter.rect_stroke(rect.expand(2.0), CornerRadius::same(CONTROL_RADIUS), Stroke::new(2.0, ACCENT), StrokeKind::Outside);
    }
    icons::paint(painter, rect.shrink(if slim { 3.0 } else { 4.0 }), icon, ink);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

/// The label on an oversized page, in its top-right corner, which switches
/// between shrunk and actual size when clicked.
pub(super) fn size_badge(ui: &Ui, page: Rect, index: usize, label: &str) -> egui::Response {
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(label.to_owned(), FontId::proportional(12.0), Color32::PLACEHOLDER);
    let size = galley.size() + vec2(20.0, 10.0);
    let rect = Rect::from_min_size(pos2(page.max.x - size.x - 10.0, page.min.y + 10.0), size);
    let response = ui.interact(rect, Id::new(("size-badge", index)), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if response.hovered() { TEXT } else { TEXT.gamma_multiply(0.82) };
        painter.rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), fill);
        painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

/// A magnifying glass inside the left margin of the find box.
pub(super) fn paint_magnifier(ui: &Ui, field: Rect) {
    let center = pos2(field.min.x + 14.0, field.center().y);
    icons::paint(ui.painter(), Rect::from_center_size(center, vec2(18.0, 18.0)), icons::Icon::Find, SUBTLE);
}

pub(super) fn swatch(ui: &mut Ui, rgb: Rgb, selected: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let center = rect.center();
    let painter = ui.painter();
    let outline = Rect::from_center_size(center, vec2(24.0, 24.0));
    if selected {
        painter.rect_stroke(outline, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.5, ACCENT), StrokeKind::Inside);
    } else if response.hovered() {
        painter.rect_stroke(outline, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, INPUT_BORDER), StrokeKind::Inside);
    }
    let chip = Rect::from_center_size(center, vec2(16.0, 16.0));
    painter.rect_filled(chip, CornerRadius::same(1), to_color32(rgb));
    painter.rect_stroke(chip, CornerRadius::same(1), Stroke::new(1.0, Color32::from_black_alpha(28)), StrokeKind::Inside);
    if selected {
        let tick = Stroke::new(1.8, TEXT);
        painter.line_segment([center + vec2(-4.0, 0.0), center + vec2(-1.2, 3.0)], tick);
        painter.line_segment([center + vec2(-1.2, 3.0), center + vec2(4.2, -3.2)], tick);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

/// The text being highlighted or annotated, on a tinted card with a bar in the
/// highlight's colour down its left edge.
pub(super) fn quote_card(ui: &mut Ui, text: &str, color: Color32) {
    let shown = if text.chars().count() > 180 {
        format!("{}…", text.chars().take(180).collect::<String>().trim_end())
    } else {
        text.to_owned()
    };
    let card = Frame::NONE
        .fill(QUOTE_BG)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin { left: 16, right: 10, top: 8, bottom: 8 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(shown).size(13.0).color(QUOTE_TEXT));
        });
    let r = card.response.rect;
    let bar = Rect::from_min_max(pos2(r.min.x + 5.0, r.min.y + 7.0), pos2(r.min.x + 8.0, r.max.y - 7.0));
    ui.painter().rect_filled(bar, CornerRadius::same(2), color);
}

/// A keyboard shortcut drawn as a key.
pub(super) fn keycap(ui: &mut Ui, text: &str) {
    Frame::NONE
        .fill(HOVER_FILL)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(QUOTE_TEXT));
        });
}

pub(super) fn empty_note(ui: &mut Ui, text: &str) {
    Frame::NONE.inner_margin(Margin::symmetric(14, 16)).show(ui, |ui| {
        ui.label(RichText::new(text).size(13.0).color(MUTED));
    });
}

