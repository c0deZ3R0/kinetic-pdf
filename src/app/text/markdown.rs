//! Resizable Markdown source pane with live, undoable page preview.
//!
//! PATH: src/app/text/markdown.rs
//! CONSUMED BY: app frame and text placement. The session remains the save authority.

use super::*;

impl App {
    pub(in crate::app) fn markdown_panel(&mut self, ui: &mut Ui) {
        let Some(editing) = self.text_editing.as_ref().filter(|e| e.markdown_original.is_some()) else { return };
        let id = editing.id;
        let Some(doc) = self.doc.as_ref() else { self.text_editing = None; return };
        let Some(markup) = doc.session.measures().get(id).filter(|m| m.group_id.is_none() && doc.session.layers().is_editable(m)) else {
            self.text_editing = None;
            return;
        };
        let Some(words) = markup.extras.text.as_ref().filter(|t| t.markdown) else { self.text_editing = None; return };
        // A document undo or a control edit must not be overwritten by stale pane text.
        if words.text() != editing.text { self.text_editing = None; return; }
        let Geometry::Polygon { pts, .. } = &markup.geometry else { return };
        let Some(frame) = Frame::of(pts) else { return };
        let (w, h) = (frame.width - 2. * words.padding, frame.height - 2. * words.padding);
        let overflow = self.text_fonts.laid(id, words, w, h).overflows(w as f32, h as f32);
        let enabled = doc.session.can_edit() && !self.signature_modal() && !self.signature_signing() && self.discarding.is_none();
        let editing = self.text_editing.as_mut().unwrap();
        let mut done = false;
        let mut cancel = false;
        let mut changed = false;
        egui::Panel::right("markdown-source").resizable(true).default_size(365.).size_range(220.0..=760.0).show(ui, |ui| {
            if !enabled { ui.disable(); }
            ui.horizontal(|ui| {
                ui.strong("Markdown");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    done = styled_button(ui, "Done", Tone::Secondary, false).on_hover_text("Finish editing (Ctrl+Enter)").clicked();
                    cancel = styled_button(ui, "Cancel", Tone::Ghost, false).on_hover_text("Discard source changes (Esc)").clicked();
                });
            });
            ui.separator();
            if overflow {
                ui.colored_label(DANGER, "Overflow — enlarge the frame to show all text.");
            } else {
                ui.label(RichText::new("Live preview on page · Ctrl+Enter to finish").small().color(MUTED));
            }
            ui.add_space(5.);
            let editor_id = Id::unique(("markdown-source-editor", id.to_nm()));
            if enabled && ui.memory(|m| m.has_focus(editor_id)) {
                ui.input_mut(|input| {
                    done |= input.consume_key(Modifiers::COMMAND, Key::Enter);
                    cancel |= input.consume_key(Modifiers::NONE, Key::Escape);
                });
            }
            egui::ScrollArea::vertical().id_salt(editor_id).show(ui, |ui| {
                let response = ui.add_sized(ui.available_size(), TextEdit::multiline(&mut editing.text)
                    .id(editor_id).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY)
                    .hint_text("# Heading\n\nType Markdown here…"));
                if enabled && std::mem::take(&mut editing.focus) { response.request_focus(); }
                changed = response.changed();
            });
        });
        if !enabled { return; }
        if cancel { editing.text = editing.markdown_original.clone().unwrap(); }
        if changed || cancel {
            let mut updated = markup.clone();
            updated.extras.text = Some(words.retyped(&editing.text));
            if updated.extras.text != markup.extras.text {
                updated.meta.modified_ms = Some(chrono::Utc::now().timestamp_millis());
                self.doc.as_mut().unwrap().session.apply_merged(Command::ChangeMeasure(Box::new(updated)));
                editing.typed = true;
                ui.ctx().request_repaint();
            }
        }
        if done || cancel { self.finish_text_edit(); }
    }
}
