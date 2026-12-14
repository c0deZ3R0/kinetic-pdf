//! Scrollable source overlay at the double-clicked Markdown frame.
//!
//! PATH: src/app/text/markdown/inline.rs
//! CONSUMED BY: text_editor foreground pass. Only the head owns editable source.

use super::*;

impl App {
    pub(in crate::app::text) fn inline_markdown(&mut self, ctx: &egui::Context) {
        let Some(editing) = self.text_editing.as_ref() else { return };
        let Some((anchor, sheet)) = editing.inline else { return };
        let id = editing.id;
        let Some(doc) = &self.doc else { self.text_editing = None; return };
        let Some(owner) = doc.session.measures().get(id).filter(|m| doc.session.story_editable(m)) else { self.text_editing = None; return };
        let Some(words) = markup_model::story::words(owner) else { self.text_editing = None; return };
        let Some(m) = doc.session.measures().get(anchor).filter(|m| doc.sheet_page(sheet) == Some(m.page as usize)) else { self.text_editing = None; return };
        if anchor != id && !markup_model::story::link(m).is_some_and(|l| MarkupId::from_nm(&l.head) == Some(id)) {
            self.finish_text_edit();
            return;
        }
        let (Some(&rect), Some(g)) = (self.page_rects.get(&sheet), doc.sheet_geometry(sheet)) else { self.finish_text_edit(); return };
        let Geometry::Polygon { pts, .. } = &m.geometry else { return };
        let at = screen(rect, &g);
        let bounds = Rect::from_points(&pts.iter().map(|&p| at(p)).collect::<Vec<_>>());
        let size = bounds.size().max(vec2(120., 48.));
        let area = Rect::from_min_size(bounds.min, size).intersect(self.viewer_rect);
        if area.width() < 30. || area.height() < 22. { self.finish_text_edit(); return; }
        if !source_matches(words, &editing.text) { self.text_editing = None; return; }
        let enabled = doc.session.can_edit() && !self.signature_modal() && !self.signature_signing() && self.discarding.is_none();
        let edit_id = Id::unique(("inline-markdown", id.to_nm(), anchor.to_nm()));
        let (done, cancel) = if enabled && ctx.memory(|mem| mem.has_focus(edit_id)) {
            ctx.input_mut(|i| (i.consume_key(Modifiers::COMMAND, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape)))
        } else { (false, false) };
        let editing = self.text_editing.as_mut().unwrap();
        editing.screen = area;
        let mut changed = false;
        egui::Area::new(edit_id.with("overlay")).fixed_pos(area.min).order(Order::Foreground).movable(false).constrain(false).show(ctx, |ui| {
            ui.set_clip_rect(area);
            ui.set_width(area.width());
            ui.set_height(area.height());
            if !enabled { ui.disable(); }
            ui.painter().rect_filled(area, 2., SURFACE);
            ui.painter().rect_stroke(area, 2., Stroke::new(1., ACCENT), egui::StrokeKind::Inside);
            egui::Frame::NONE.inner_margin(5.).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt(edit_id).max_height(area.height()-10.).show(ui, |ui| {
                    let edit = TextEdit::multiline(&mut editing.text).id(edit_id).font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY).desired_rows(1).frame(egui::Frame::NONE);
                    let response = ui.add_sized(vec2(ui.available_width(), area.height()-10.), edit);
                    if enabled && std::mem::take(&mut editing.focus) { response.request_focus(); }
                    changed = response.changed();
                });
            });
        });
        if !enabled { return; }
        if cancel { editing.text = editing.markdown_original.clone().unwrap(); }
        if (changed || cancel) && !source_matches(words, &editing.text) {
            let mut updated = owner.clone();
            updated.extras.text = Some(words.retyped(&editing.text));
            updated.meta.modified_ms = Some(chrono::Utc::now().timestamp_millis());
            self.doc.as_mut().unwrap().session.apply_merged(Command::ChangeMeasure(Box::new(updated)));
            editing.typed = true;
            ctx.request_repaint();
        }
        if done || cancel { self.finish_text_edit(); }
    }
}
