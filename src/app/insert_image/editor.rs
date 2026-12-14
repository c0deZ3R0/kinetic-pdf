//! Raster adjustments and editable closed masks on a small source preview.
//!
//! PATH: src/app/insert_image/editor.rs
//! CONSUMED BY: viewer context menu and App modal pass. Full resolution work uses image jobs.

use super::*;
use image_import::effects::{Effects, Raster};

pub(in crate::app) struct Editor {
    id: MarkupId,
    revision: Revision,
    raster: Box<Raster>,
    draft: Effects,
    preview: Vec<u8>,
    size: [usize; 2],
    texture: Option<egui::TextureHandle>,
    drag: Option<usize>,
}

impl Editor {
    pub(super) fn new(id: MarkupId, revision: Revision, raster: Box<Raster>) -> Self {
        let [w, h] = raster.size;
        let scale = (400.0 / w as f32).min(240.0 / h as f32).min(1.0);
        let size = [w, h].map(|v| ((v as f32 * scale).round() as usize).max(1));
        let mut preview = Vec::new();
        for y in 0..size[1] {
            for x in 0..size[0] {
                let at = (y * h / size[1] * w + x * w / size[0]) * 4;
                preview.extend_from_slice(&raster.pixels[at..at + 4]);
            }
        }
        Self { id, revision, draft: raster.effects.clone(), raster, preview, size, texture: None, drag: None }
    }

    fn preview(&mut self, ui: &mut Ui) {
        let size = vec2(self.size[0] as f32, self.size[1] as f32);
        let scale = (ui.available_width() / size.x).min(240.0 / size.y);
        let (frame, response) = ui.allocate_exact_size(vec2(ui.available_width(), 240.0), Sense::click_and_drag());
        let rect = Rect::from_center_size(frame.center(), size * scale);
        if self.texture.is_none() {
            let mut pixels = self.preview.clone();
            self.draft.apply(&mut pixels, self.size[0], self.size[1]);
            let image = egui::ColorImage::from_rgba_unmultiplied(self.size, &pixels);
            self.texture = Some(ui.ctx().load_texture("image-adjustment-preview", image, egui::TextureOptions::LINEAR));
        }
        let painter = ui.painter();
        painter.rect_filled(frame, 4.0, SURFACE);
        painter.rect_filled(rect, 0.0, Color32::WHITE);
        painter.image(self.texture.as_ref().unwrap().id(), rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        let at = |[x, y]: [f32; 2]| rect.min + vec2(x * rect.width(), y * rect.height());
        let local = |p: Pos2| { let v = (rect.clamp(p) - rect.min) / rect.size(); [v.x, v.y] };
        let points = &mut self.draft.mask;
        if response.drag_started() {
            self.drag = ui.input(|i| i.pointer.press_origin()).and_then(|p| points.iter().position(|&v| at(v).distance(p) <= 9.0));
        }
        if let Some(p) = response.interact_pointer_pos() {
            if let Some(v) = self.drag.and_then(|i| points.get_mut(i)) { *v = local(p); }
            else if response.clicked() && rect.contains(p) && points.len() < 64 { points.push(local(p)); }
            else if response.secondary_clicked() {
                if let Some(index) = points.iter().position(|&v| at(v).distance(p) <= 9.0) { points.remove(index); }
            }
        }
        if response.drag_stopped() { self.drag = None; }
        if points.len() > 1 {
            let path = points.iter().copied().map(at).collect();
            painter.add(Shape::closed_line(path, Stroke::new(1.5, ACCENT_TEXT)));
        }
        for &point in points.iter() { painter.circle(at(point), 4.0, Color32::WHITE, Stroke::new(1.5, Color32::BLACK)); }
    }

    fn body(&mut self, ui: &mut Ui) -> bool {
        let before = self.draft.clone();
        ui.heading("Adjust image and mask");
        ui.label("Full source before placement and crop");
        ui.small("The original stays in the PDF. Masking is not redaction.");
        self.preview(ui);
        ui.label("Click to add corners, drag to reshape, right-click a corner to remove it.");
        ui.horizontal(|ui| {
            if ui.button("Diamond").clicked() { self.draft.mask = vec![[0.5, 0.0], [1.0, 0.5], [0.5, 1.0], [0.0, 0.5]]; }
            if ui.button("Ellipse").clicked() {
                self.draft.mask = (0..48).map(|i| {
                    let (sin, cos) = (std::f32::consts::TAU * i as f32 / 48.0).sin_cos();
                    [0.5 + cos * 0.5, 0.5 + sin * 0.5]
                }).collect();
            }
            if ui.button("Remove mask").clicked() { self.draft.mask.clear(); }
        });
        ui.separator();
        let d = &mut self.draft;
        ui.spacing_mut().slider_width = ui.available_width() * 0.54;
        for (name, value, range) in [("Opacity", &mut d.opacity, 0.0..=1.0), ("Brightness", &mut d.brightness, -1.0..=1.0),
            ("Contrast", &mut d.contrast, 0.0..=2.0), ("Saturation", &mut d.saturation, 0.0..=2.0)] {
            ui.add(egui::Slider::new(value, range).text(name).fixed_decimals(2));
        }
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut d.strength, 0.0..=1.0).text("Tint").fixed_decimals(2));
            ui.color_edit_button_srgb(&mut d.tint);
        });
        if ui.button("Reset colours and opacity").clicked() { *d = Effects { mask: std::mem::take(&mut d.mask), ..Default::default() }; }
        if *d != before { self.texture = None; ui.ctx().request_repaint(); }
        !matches!(d.mask.len(), 1 | 2) && *d != self.raster.effects
    }
}

impl App {
    pub(in crate::app) fn adjust_image(&mut self, id: MarkupId) {
        if !self.can_replace_image(id) { return; }
        let art = self.doc.as_ref().unwrap().session.measures().get(id).unwrap().extras.clip.clone().unwrap();
        self.start_ui_image_job(Destination::Adjust(id), move || Imported::Edit(Raster::read(&art).map(Box::new)));
    }

    pub(in crate::app) fn show_image_editor(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.image_editor.take() else { return };
        if self.image_revision() != Some(editor.revision) || !self.can_replace_image(editor.id) || !self.image_ui_ready() {
            self.toast("Image editor closed: document changed".into());
            return;
        }
        let mut apply = false;
        let modal = egui::Modal::new(Id::unique("image-adjustments")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(200.0, 440.0));
            let ready = egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 120.0).max(80.0)).show(ui, |ui| editor.body(ui)).inner;
            ui.separator();
            ui.horizontal(|ui| {
                apply = ui.add_enabled(ready, egui::Button::new("Apply")).clicked();
                if ui.button("Cancel").clicked() { ui.close(); }
            });
        });
        if apply {
            self.start_ui_image_job(Destination::Adjust(editor.id), move || Imported::Single(editor.raster.finish(editor.draft)));
        } else if !modal.should_close() { self.image_editor = Some(editor); }
    }
}
