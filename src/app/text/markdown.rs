//! Docked and in-place Markdown source editing, frame links and live story previews.
//!
//! PATH: src/app/text/markdown.rs
//! CONSUMED BY: tool_panel.rs, text placement and the foreground editor. The session remains the save authority.

use super::*;
mod editor;
mod inline;
pub(super) use editor::Editor;

enum FlowAction { Attach(MarkupId), Unlink, Extend(bool) }

/// Compare runs without allocating a second source copy on every pan or zoom.
fn source_matches(words: &TextBox, mut rest: &str) -> bool {
    for (i, paragraph) in words.paragraphs.iter().enumerate() {
        if i != 0 {
            let Some(next) = rest.strip_prefix('\n') else { return false };
            rest = next;
        }
        for run in &paragraph.runs {
            let Some(next) = rest.strip_prefix(&run.text) else { return false };
            rest = next;
        }
    }
    rest.is_empty()
}

impl App {
    pub(in crate::app) fn markdown_panel(&mut self, ui: &mut Ui) {
        let Some(editing) = self.text_editing.as_ref().filter(|e| e.markdown_original.is_some()) else {
            ui.strong("Markdown");
            ui.label("Double-click a Markdown frame to edit it, or draw a new frame.");
            if styled_button(ui, "Draw Markdown frame", Tone::Secondary, self.markdown_tool).clicked() {
                self.take_up_markdown();
            }
            return;
        };
        if editing.inline.is_some() {
            ui.strong("Markdown");
            ui.label("Editing source on the page. Ctrl+Enter to finish, Esc to cancel.");
            if styled_button(ui, "Edit in panel", Tone::Secondary, false).clicked() {
                let e = self.text_editing.as_mut().unwrap();
                e.inline = None;
                e.focus = true;
                e.screen = Rect::NOTHING;
            }
            return;
        }
        let id = editing.id;
        let Some(doc) = self.doc.as_ref() else { self.text_editing = None; return };
        let Some(markup) = doc.session.measures().get(id).filter(|m| m.group_id.is_none() && doc.session.story_editable(m)) else {
            self.text_editing = None;
            return;
        };
        let Some(words) = markup.extras.text.as_ref().filter(|t| t.markdown) else { self.text_editing = None; return };
        // A document undo or a control edit must not be overwritten by stale pane text.
        if !source_matches(words, &editing.text) || editing.theme_editor.as_ref().is_some_and(|d| &d.original != words) {
            self.text_editing = None;
            return;
        }
        let Geometry::Polygon { pts, .. } = &markup.geometry else { return };
        let Some(frame) = Frame::of(pts) else { return };
        let (w, h) = (frame.width - 2. * words.padding, frame.height - 2. * words.padding);
        let preview = editing.theme_editor.as_ref().map_or(words, |d| &d.preview);
        let linked = preview.link.as_ref().and_then(|l| l.story.as_ref());
        let overflow = if let Some(story) = linked {
            text_layout::markdown::fragment(story, story.frames.len()-1).is_some_and(|last| last.overflow)
        } else { self.text_fonts.laid(id, preview, w, h).overflows(w as f32, h as f32) };
        let count = linked.map_or(1, |s| s.frames.len());
        let can_extend = self.lifecycle.status() == Status::Idle;
        let enabled = doc.session.can_edit() && !self.signature_modal() && !self.signature_signing() && self.discarding.is_none();
        let editing = self.text_editing.as_mut().unwrap();
        if let Some(draft) = &mut editing.theme_editor {
            if !enabled { ui.disable(); }
            match draft.show(ui, overflow) {
                editor::Action::Stay => {}
                editor::Action::Back => { editing.theme_editor = None; editing.focus = true; }
                editor::Action::Apply if enabled => {
                    let target = [id];
                    let targets = (!draft.document).then_some(target.as_slice());
                    match themes::apply(self.doc.as_mut().unwrap(), targets, &draft.name, &draft.css, false) {
                        Err(e) => draft.notice = Some(e),
                        Ok(_) => { editing.theme_editor = None; editing.focus = true; }
                    }
                }
                _ => {}
            }
            return;
        }
        let mut done = false;
        let mut cancel = false;
        let mut changed = false;
        let mut flow = None;
        ui.scope(|ui| {
            if !enabled { ui.disable(); }
            ui.horizontal(|ui| {
                ui.strong("Markdown");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    done = styled_button(ui, "Done", Tone::Secondary, false).on_hover_text("Finish editing (Ctrl+Enter)").clicked();
                    cancel = styled_button(ui, "Cancel", Tone::Ghost, false).on_hover_text("Discard source changes (Esc)").clicked();
                });
            });
            ui.separator();
            let name = words.markdown_theme.as_ref().map_or(themes::DEFAULT, |t| t.name.as_str());
            if ui.add_sized([ui.available_width(), 25.], egui::Button::new(format!("Theme  ·  {name}")).truncate()).on_hover_text("Preview or edit a theme").clicked() {
                editing.theme_editor = Some(Box::new(Editor::new(words)));
                ui.ctx().request_repaint();
            }
            let editor_id = Id::unique(("markdown-source-editor", id.to_nm()));
            ui.horizontal(|ui| {
                ui.menu_button(if count == 1 { "Flow ▾".into() } else { format!("Flow · {count} frames ▾") }, |ui| {
                    ui.menu_button("Link empty frame", |ui| {
                        let chain = stories::ids(doc, id);
                        let last = doc.session.measures().get(*chain.last().unwrap()).unwrap();
                        let start = doc.first_sheet_showing(last.page as usize).unwrap_or(0);
                        let mut found = false;
                        for (target, _) in doc.session.measures().iter() {
                            if target.id == id || target.group_id.is_some() || !doc.session.layers().is_editable(target) { continue; }
                            let Some(t) = markup_model::story::words(target).filter(|t| t.link.is_none()) else { continue };
                            let Some(page) = doc.first_sheet_showing(target.page as usize).filter(|p| *p >= start) else { continue };
                            if !t.text().is_empty() { continue; }
                            let Some(b) = target.geometry.bounds() else { continue };
                            found = true;
                            if ui.button(format!("Page {} · x {:.0}, y {:.0}", page+1, b.min.x, b.min.y)).clicked() {
                                flow = Some(FlowAction::Attach(target.id)); ui.close();
                            }
                        }
                        if !found { ui.label("Draw another Markdown box and choose Keep empty frame first."); }
                    });
                    if ui.add_enabled(can_extend, egui::Button::new("Continue on new page")).clicked() { flow = Some(FlowAction::Extend(false)); ui.close(); }
                    if overflow && ui.add_enabled(can_extend, egui::Button::new("Add pages until text fits")).clicked() { flow = Some(FlowAction::Extend(true)); ui.close(); }
                    if ui.button("Insert page break").clicked() {
                        let at = TextEdit::load_state(ui.ctx(), editor_id).and_then(|s| s.cursor.char_range()).map(|r| r.primary.index);
                        let byte = at.and_then(|i| editing.text.char_indices().nth(i.into())).map_or(editing.text.len(), |(i,_)| i);
                        editing.text.insert_str(byte, "\n\n<!-- pagebreak -->\n\n");
                        changed = true; editing.focus = true; ui.close();
                    }
                    if count > 1 && ui.button("Unlink all · keep source in first").clicked() { flow = Some(FlowAction::Unlink); ui.close(); }
                });
                if editing.text.is_empty() && count == 1 {
                    if ui.button("Keep empty frame").clicked() { editing.fresh = false; done = true; }
                } else if overflow { ui.colored_label(DANGER, "Overflow · use Flow"); }
                else { ui.label(RichText::new("Live preview").small().color(MUTED)); }
            });
            ui.add_space(5.);
            if enabled && ui.memory(|m| m.has_focus(editor_id)) {
                ui.input_mut(|input| {
                    done |= input.consume_key(Modifiers::COMMAND, Key::Enter);
                    cancel |= input.consume_key(Modifiers::NONE, Key::Escape);
                });
            }
            // Use the dock's scroll area, not a second nested scroll region.
            let height = (ui.clip_rect().bottom() - ui.cursor().top() - 10.).max(100.);
            {
                let response = ui.add_sized(vec2(ui.available_width(), height), TextEdit::multiline(&mut editing.text)
                    .id(editor_id).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY)
                    .hint_text("# Heading\n\nType Markdown here…"));
                if enabled && std::mem::take(&mut editing.focus) { response.request_focus(); }
                changed |= response.changed();
            }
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
        if let Some(action) = flow {
            let doc = self.doc.as_mut().unwrap();
            let result = match action {
                FlowAction::Attach(next) => {
                    let mut ids = stories::ids(doc, id);
                    ids.push(next);
                    stories::link(doc, &ids, false)
                }
                FlowAction::Unlink => stories::unlink(doc, id, false),
                FlowAction::Extend(auto) => stories::extend(doc, id, 48., None, auto, false),
            };
            match result {
                Ok(_) => { editing.fresh = false; editing.focus = true; }
                Err(e) => self.toast(e),
            }
            ui.ctx().request_repaint();
        }
        if done || cancel { self.finish_text_edit(); }
    }
}
