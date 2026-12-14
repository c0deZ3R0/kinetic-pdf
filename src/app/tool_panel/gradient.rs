//! Gradient controls for selected shapes and reusable tools.
//! PATH: src/app/tool_panel/gradient.rs
//! CONSUMED BY: tool_panel.rs Details and tool creator.

use super::*;
use markup_model::markup::{ColourStop, Gradient};

pub(super) fn rows(ui: &mut Ui, style: &mut Style, mixed: bool) {
    let current = match &style.gradient { None => "Solid", Some(g) if g.radial => "Radial", _ => "Linear" };
    row(ui, "Blend", |ui| {
        egui::ComboBox::from_id_salt("gradient-mode").selected_text(if mixed { "Mixed" } else { current }).show_ui(ui, |ui| {
            for mode in ["Solid", "Linear", "Radial"] {
                if !ui.selectable_label(!mixed && current == mode, mode).clicked() { continue; }
                if mode == "Solid" { style.gradient = None; continue; }
                let colour = *style.fill.get_or_insert(style.stroke);
                style.gradient.get_or_insert_with(|| Gradient {
                    radial: false, angle: 0.0, centre: [0.5, 0.5], stops: vec![
                        ColourStop { at: 0.0, colour, opacity: 1.0 }, ColourStop { at: 1.0, colour, opacity: 0.0 },
                    ],
                }).radial = mode == "Radial";
            }
        });
    });
    let Some(g) = style.gradient.as_mut().filter(|g| g.valid()) else { return };
    if style.fill.is_none() { ui.label("Choose a fill to show the gradient."); return; }
    if g.radial {
        for (name, value) in ["Centre X", "Centre Y"].into_iter().zip(&mut g.centre) {
            row(ui, name, |ui| ui.add(egui::Slider::new(value, 0.0..=1.0).fixed_decimals(2)));
        }
    } else {
        row(ui, "Angle", |ui| ui.add(egui::Slider::new(&mut g.angle, 0.0..=360.0).clamping(egui::SliderClamping::Edits).suffix("°")));
    }
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
    for i in 0..96 {
        let t = i as f32 / 96.0;
        let s = g.sample(t);
        let r = Rect::from_min_size(bar.left_top() + vec2(t * bar.width(), 0.0), vec2(bar.width() / 96.0 + 0.5, bar.height()));
        ui.painter().rect_filled(r, 0.0, to_color32(s.colour).gamma_multiply(s.opacity));
    }
    let mut remove = None;
    for i in 0..g.stops.len() {
        let interior = i > 0 && i + 1 < g.stops.len();
        ui.horizontal(|ui| {
            let mut colour = g.stops[i].colour.map(|v| (v * 255.0).round() as u8);
            if ui.color_edit_button_srgb(&mut colour).changed() { g.stops[i].colour = colour.map(|c| f32::from(c) / 255.0); }
            let range = if interior { g.stops[i-1].at + 0.001..=g.stops[i+1].at - 0.001 } else { 0.0..=1.0 };
            ui.add_enabled(interior && !range.is_empty(), egui::DragValue::new(&mut g.stops[i].at).range(range).clamp_existing_to_range(false).speed(0.005)).on_hover_text("Position");
            ui.add(egui::DragValue::new(&mut g.stops[i].opacity).range(0.0..=1.0).speed(0.005).prefix("α ")).on_hover_text("Stop opacity");
            if interior && ui.small_button("−").clicked() { remove = Some(i); }
        });
    }
    if let Some(i) = remove { g.stops.remove(i); }
    if g.stops.len() < 8 && ui.small_button("+ Colour stop").clicked() {
        let (i, pair) = g.stops.windows(2).enumerate().max_by(|(_, a), (_, b)| (a[1].at - a[0].at).total_cmp(&(b[1].at - b[0].at))).unwrap();
        let stop = g.sample((pair[0].at + pair[1].at) * 0.5);
        g.stops.insert(i + 1, stop);
    }
}
