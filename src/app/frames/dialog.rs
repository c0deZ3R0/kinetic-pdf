//! Link selected rectangles to named vector sources or detach the current view.
//!
//! PATH: src/app/frames/dialog.rs
//! CONSUMED BY: Tools and rectangle context menus, and the foreground UI pass.

use super::*;

pub(in crate::app) struct Dialog {
    generation: u64,
    id: MarkupId,
    name: String,
    error: String,
}

impl App {
    pub(in crate::app) fn open_drawing_frames(&mut self) {
        let Some(doc) = &self.doc else { return };
        let picked = self.picked_rows();
        let [RowId::Measure(id)] = picked.as_slice() else { return self.toast("Select a rectangle or linked view first".into()) };
        let Some(m) = doc.session.measures().get(*id) else { return };
        if m.kind != MarkupKind::Box && frames::source(m).is_none() {
            return self.toast("Draw a rectangle, then right-click its border to define a frame".into());
        }
        let name = frames::names(m).next().unwrap_or_default().to_owned();
        self.frames.dialog = Some(Dialog { generation: doc.generation, id: *id, name, error: String::new() });
    }

    pub(in crate::app) fn show_drawing_frames(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.frames.dialog.take() else { return };
        if self.signature_modal() || self.signature_signing() || self.discarding.is_some() {
            return;
        }
        let ready = self.frames_ready();
        let Some(doc) = self.doc.as_mut().filter(|d| d.generation == state.generation) else { return };
        let Some(m) = doc.session.measures().get(state.id) else { return };
        let mut open = true;
        let mut action = None;
        egui::Window::new("Drawing frames").default_width(350.).collapsible(false).open(&mut open).show(ctx, |ui| {
            if frames::source(m).is_some() {
                ui.label("Detach this view to keep a snapshot without further updates.");
                if ui.add_enabled(ready, egui::Button::new("Detach snapshot")).clicked() {
                    action = Some(2);
                }
                return;
            }
            ui.label("Name the selected rectangle to use its contents elsewhere.");
            ui.add(egui::TextEdit::singleline(&mut state.name).hint_text("Frame name, e.g. Courtyard"));
            let label = if frames::names(m).next().is_some() { "Rename frame" } else { "Define frame" };
            if ui.add_enabled(!state.name.trim().is_empty(), egui::Button::new(label)).clicked() {
                action = Some(0);
            }
            ui.separator();
            if sources(doc).next().is_none() {
                ui.label("To place a view, draw a second rectangle and right-click its border. Choose Define or place drawing frame… and select the name.");
            } else {
                ui.label("Select a name to place a live view, or use its link in Markdown:");
            }
            for source in sources(doc) {
                let Some(name) = frames::names(source).next() else { continue };
                ui.horizontal(|ui| {
                    if ui.add_enabled(ready && source.id != state.id, egui::Button::new(name)).clicked() {
                        state.name = name.into();
                        action = Some(1);
                    }
                    ui.monospace(format!("![[#frame={name}]]"));
                });
            }
            if !state.error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &state.error);
            }
        });
        let result = match action {
            Some(0) => define(doc, state.id, state.name.trim(), false),
            Some(1) => place(doc, &state.name, state.id, false),
            Some(_) => detach(doc, state.id, false),
            None => {
                if open {
                    self.frames.dialog = Some(state);
                }
                return;
            }
        };
        if let Err(e) = result {
            state.error = e;
            self.frames.dialog = Some(state);
        }
    }
}
