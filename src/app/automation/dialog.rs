//! Compact Tools menu dialog for field bindings, master publication and template reuse.
//!
//! PATH: src/app/automation/dialog.rs
//! CONSUMED BY: app frame and toolbar. Uses the same edit planners as MCP.

use super::*;

pub(in crate::app) struct Dialog {
    generation: u64,
    values: Vec<(String, String)>,
    master: String,
    sheets: String,
    error: String,
}

enum Action {
    Bind,
    Reset,
    Publish,
    Detach,
    Template,
}

impl App {
    pub(in crate::app) fn open_automation(&mut self) {
        self.finish_text_edit();
        let Some(doc) = &self.doc else { return };
        let values = match inspect(doc) {
            Ok((values, _, _)) => values.into_iter().collect(),
            Err(error) => return self.toast(error),
        };
        let name = match self.picked_rows().as_slice() {
            [RowId::Measure(id)] => doc.session.measures().get(*id).and_then(model::master),
            _ => None,
        };
        self.automation_dialog = Some(Dialog {
            generation: doc.generation,
            values,
            master: name.unwrap_or_default().into(),
            sheets: String::new(),
            error: String::new(),
        });
    }

    pub(in crate::app) fn show_automation(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.automation_dialog.take() else { return };
        let Some(doc) = self.doc.as_ref().filter(|d| d.generation == state.generation) else { return };
        if self.signature_modal() || self.discarding.is_some() || self.signature_signing() {
            return;
        }
        let picked = self.picked_rows();
        let ids: Vec<_> = picked
            .iter()
            .filter_map(|r| match r {
                RowId::Measure(id) => Some(*id),
                _ => None,
            })
            .collect();
        let mut action = None;
        let mut open = true;
        egui::Window::new("Document automation").collapsible(false).open(&mut open).default_width(390.).show(ctx, |ui| {
            if !doc.session.can_edit() { ui.disable(); }
            ui.strong("Document fields");
            ui.label("Use {{Project}}, {{page}} or {{pages}} in a text box, then select it and apply. All bound boxes update together.");
            egui::ScrollArea::vertical().max_height(200.).show(ui, |ui| {
                for (key, value) in &mut state.values {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(key).hint_text("Name").desired_width(110.));
                        ui.add(egui::TextEdit::singleline(value).hint_text("Value").desired_width(230.));
                    });
                }
            });
            ui.horizontal(|ui| {
                if ui.button("+ Field").clicked() { state.values.push(Default::default()); }
                if ui.button("Reset values").clicked() { action = Some(Action::Reset); }
                if ui.button(if ids.is_empty() { "Update fields" } else { "Bind selection & apply" }).clicked() { action = Some(Action::Bind); }
            });
            ui.separator();
            ui.strong("Master artwork");
            ui.label("Select one object. Publish to refresh all members, or add sheets by number. Detach to make a local exception.");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut state.master).hint_text("Master name").desired_width(160.));
                ui.add(egui::TextEdit::singleline(&mut state.sheets).hint_text("Sheets: 2, 3, 5").desired_width(160.));
            });
            ui.horizontal(|ui| {
                if ui.button("Publish").clicked() { action = Some(Action::Publish); }
                if ui.button("Detach selected").clicked() { action = Some(Action::Detach); }
            });
            ui.separator();
            if ui.button("New from this saved PDF…").on_hover_text("Open an untitled copy. Reset field values on the copy to start another project.").clicked() { action = Some(Action::Template); }
            if !state.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &state.error); }
        });
        if !open {
            return;
        }
        if let Some(action) = action {
            let result = (|| -> Result<(), String> {
                if matches!(action, Action::Template) {
                    return self.template_copy(false);
                }
                let doc = self.doc.as_mut().ok_or("No open document")?;
                match action {
                    Action::Bind => {
                        let patch: Fields = state.values.iter().cloned().collect();
                        if patch.len() != state.values.len() {
                            return Err("Choose unique names".into());
                        }
                        set_fields(doc, &ids, patch, false, false)?;
                    }
                    Action::Reset => {
                        set_fields(doc, &[], Fields::new(), true, false)?;
                    }
                    Action::Publish | Action::Detach => {
                        let [id] = ids.as_slice() else { return Err("Select one source object".into()) };
                        let sheets = state
                            .sheets
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::parse)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| "Use comma-separated sheet numbers")?;
                        apply_master(doc, *id, state.master.trim(), &sheets, matches!(action, Action::Detach), false)?;
                    }
                    Action::Template => unreachable!(),
                }
                Ok(())
            })();
            match result {
                Ok(()) => return,
                Err(error) => state.error = error,
            }
        }
        self.automation_dialog = Some(state);
    }
}
