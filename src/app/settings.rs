//! App preferences - unit defaults and per-window MCP access in a left sidebar.
//! The assistant listener starts only after the user accepts the access notice.
//!
//! PATH: src/app/settings.rs
//! CONSUMED BY: the app's Settings dialog.
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SettingsTab {
    #[default]
    Units,
    #[cfg(feature = "mcp")]
    Assistant,
}

impl App {
    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        #[cfg(feature = "mcp")]
        if ctx.data(|data| data.get_temp::<bool>(Id::unique("confirm-assistant-access"))).unwrap_or(false) {
            self.confirm_assistant_access(ctx);
            return;
        }
        let available = ctx.input(|i| i.content_rect().size());
        let width = (available.x - 64.0).clamp(400.0, 540.0);
        let height = (available.y - 180.0).clamp(190.0, 245.0);
        let tab_id = Id::unique("settings-tab");
        let mut tab = ctx.data(|data| data.get_temp::<SettingsTab>(tab_id)).unwrap_or_default();
        let before = self.units;
        let modal = egui::Modal::new(Id::unique("app-settings")).show(ctx, |ui| {
            ui.set_width(width);
            ui.heading("Settings");
            ui.add_space(8.0);
            let sidebar = 132.0;
            ui.allocate_ui_with_layout(vec2(width, height), Layout::left_to_right(Align::TOP), |ui| {
                ui.vertical(|ui| {
                    ui.set_width(sidebar);
                    let mut category = |category, label| {
                        if ui.add_sized([sidebar, 28.0], egui::Button::selectable(tab == category, label)).clicked() {
                            tab = category;
                        }
                    };
                    category(SettingsTab::Units, "Units");
                    #[cfg(feature = "mcp")]
                    category(SettingsTab::Assistant, "Assistant access");
                });
                ui.separator();
                let content_width = ui.available_width();
                ui.vertical(|ui| {
                    ui.set_width(content_width);
                    egui::ScrollArea::vertical().id_salt(match tab {
                        SettingsTab::Units => "settings-units",
                        #[cfg(feature = "mcp")]
                        SettingsTab::Assistant => "settings-assistant",
                    }).max_height(height).min_scrolled_height(height).show(ui, |ui| {
                        ui.set_min_height(height);
                        match tab {
                            SettingsTab::Units => {
                                ui.label("Default units for new measurement scales");
                                ui.radio_value(&mut self.units, prefs::UnitSystem::Metric, "Metric (mm, m, m², m³)");
                                ui.radio_value(&mut self.units, prefs::UnitSystem::Imperial, "Imperial (in, ft, ft², ft³)");
                                ui.label(RichText::new("Existing scales keep their units. Change them in the Scale panel.").small().color(MUTED));
                            }
                            #[cfg(feature = "mcp")]
                            SettingsTab::Assistant => self.assistant_settings(ctx, ui),
                        }
                    });
                });
            });
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| styled_button(ui, "Done", Tone::Primary, false).clicked()).inner
        });
        ctx.data_mut(|data| data.insert_temp(tab_id, tab));
        if self.units != before {
            prefs::Prefs { units: self.units, ..prefs::Prefs::load() }.save();
            ctx.request_repaint();
        }
        if modal.inner || modal.should_close() {
            self.show_settings = false;
        }
    }

    #[cfg(feature = "mcp")]
    fn assistant_settings(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        if let Some(server) = &self.control.server {
            if server.running() {
                ui.label("MCP access is on for this window.");
                ui.label(RichText::new(server.url()).monospace());
                ui.label(RichText::new("Connect via Streamable HTTP with bearer authentication.").small().color(MUTED));
                let copied = ui.horizontal(|ui| {
                    if ui.button("Copy URL").clicked() {
                        ctx.copy_text(server.url().to_owned());
                        Some("Endpoint URL copied")
                    } else if ui.button("Copy token").clicked() {
                        ctx.copy_text(server.bearer_token().to_owned());
                        Some("Bearer token copied — keep it private")
                    } else { None }
                }).inner;
                if let Some(message) = copied { self.toast(message.into()); }
            } else {
                ui.label("MCP server stopped.");
            }
            if ui.button("Disable and revoke token").clicked() {
                self.control.revoke();
            }
        } else {
            ui.label("MCP access is off for this window.");
            ui.horizontal(|ui| {
                ui.label("Local port");
                ui.add(egui::DragValue::new(&mut self.control.port));
                ui.label(RichText::new("0 = automatic").small().color(MUTED));
            });
            if styled_button(ui, "Enable for this window", Tone::Primary, false).clicked() {
                ctx.data_mut(|data| data.insert_temp(Id::unique("confirm-assistant-access"), true));
                ctx.request_repaint();
            }
        }
        if self.control.server.as_ref().is_some_and(|server| server.running()) {
            ui.checkbox(&mut self.control.findings_enabled, "Store assistant findings locally");
            ui.label(RichText::new("Disabling access does not delete local notes.").small().color(MUTED));
        }
    }

    #[cfg(feature = "mcp")]
    fn confirm_assistant_access(&mut self, ctx: &egui::Context) {
        let modal = egui::Modal::new(Id::unique("assistant-access-notice")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Enable assistant access?");
            ui.label("A connected MCP client with the bearer token can:");
            ui.label("• Open local PDFs and read text, page images, drawn shapes, annotations and recent files.");
            ui.label("• Navigate this window; add, change and remove markups, measurements, pins and layers; set page scales; rearrange pages; erase, cut or clip parts of a page's drawing; and save PDFs.");
            ui.label("• Create new PDFs, change your units, author name and saved tool presets, and copy markups to the clipboard.");
            ui.add_space(8.0);
            ui.label("Only connect clients you trust. They may send PDF content to their AI provider. Keep the token private and review any changes.");
            ui.label(RichText::new("Access ends when you disable it or close this window.").small().color(MUTED));
            ui.label(RichText::new("To the extent permitted by law, Kinetic PDF is not responsible for third-party clients’ actions or handling of your data.").small());
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let enable = styled_button(ui, "Enable MCP", Tone::Primary, false).clicked();
                (enable, ui.button("Cancel").clicked())
            }).inner
        });
        let (enable, cancel) = modal.inner;
        if enable {
            self.start_mcp();
        }
        if enable || cancel || modal.should_close() {
            ctx.data_mut(|data| data.remove::<bool>(Id::unique("confirm-assistant-access")));
            ctx.request_repaint();
        }
    }
}
