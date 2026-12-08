//! App preferences: unit defaults, window or standing assistant consent and client setup.
//! Only native local UI may grant access, pause a window or change the shared credential.
//!
//! PATH: src/app/settings.rs
//! CONSUMED BY: the app's Settings dialog.
use super::*;
#[cfg(feature="mcp")]
pub(super) mod enrollment;
#[cfg(all(windows, feature="mcp", bundled_mcpb))]
mod extension;

#[cfg(feature="mcp")]
fn assistant_setup(url:&str)->[(&'static str,String);3]{
    let claude=serde_json::json!({"mcpServers":{"kinetic_pdf":{"type":"http","url":url,"headers":{"Authorization":"Bearer ${KINETIC_MCP_TOKEN}"}}}});
    [("Copy Codex setup",format!("codex mcp add kinetic_pdf --url {url} --bearer-token-env-var KINETIC_MCP_TOKEN")),
     ("Copy Claude .mcp.json",serde_json::to_string_pretty(&claude).expect("literal JSON")),
     ("Copy Pi setup",format!("pi mcp add kinetic_pdf --url {url} --bearer-token-env-var KINETIC_MCP_TOKEN"))]
}
#[cfg(all(test,feature="mcp"))]
#[test]
fn setup_uses_host_resolved_references_only(){
    let [(_,codex),(_,claude),(_,pi)]=assistant_setup("http://127.0.0.1:1/mcp");
    for cmd in [codex,pi]{assert!(cmd.ends_with("--bearer-token-env-var KINETIC_MCP_TOKEN"));assert!(!cmd.contains('$'));}
    let config:serde_json::Value=serde_json::from_str(&claude).unwrap();
    assert_eq!(config.pointer("/mcpServers/kinetic_pdf/headers/Authorization").unwrap(),"Bearer ${KINETIC_MCP_TOKEN}");
}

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
        use crate::mcp::CredentialAction;
        let profile = self.control.connection_profile.clone();
        let view = self.assistant_view();
        // Cache only public status. Another window may revoke the token while this tab is open.
        type Status = Result<Option<(String, bool)>, String>;
        let key = Id::unique("assistant-public-endpoint");
        let job = Id::unique("assistant-credential-change");
        if let Some(result) = ctx.data_mut(|d| d.remove_temp::<Option<Result<(), String>>>(job)).flatten() {
            ctx.data_mut(|d| { d.remove::<bool>(job); d.remove::<(std::time::Instant, Status)>(key); });
            if let Some(access) = &self.control.enrollment { access.changed(); }
            self.toast(result.err().unwrap_or_else(|| "Assistant connection settings updated".into()));
        }
        let status = ctx.data(|d| d.get_temp::<(std::time::Instant, Status)>(key))
            .filter(|(at, _)| at.elapsed().as_secs() < 2).map(|(_, value)| value).unwrap_or_else(|| {
                let status = profile.status();
                ctx.data_mut(|d| d.insert_temp(key, (std::time::Instant::now(), status.clone())));
                status
            });
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let idle = !ctx.data(|d| d.get_temp::<bool>(job)).unwrap_or(false);
        ui.strong(if !idle { "Updating access…" } else if view.paused { "This window is paused" } else if view.reachable { "This window is shared" } else if view.registered { "Connecting this window…" } else { "This window is not shared" });
        ui.small(if view.every { "Every window is enabled, including after restart." } else { "Enable MCP to share all current and future windows, including after restart." });
        ui.add_enabled_ui(idle, |ui| ui.horizontal_wrapped(|ui| {
            if view.every {
                if view.paused {
                    if ui.button("Resume this window").clicked() { if let Some(access) = &self.control.enrollment { access.resume(); } }
                } else if ui.button("Pause this window").clicked() { self.control.revoke(); }
                if ui.button("Turn off for every window").clicked() { self.change_assistant_profile(ctx,CredentialAction::ThisWindowOnly); }
            } else {
                if view.registered {
                    if ui.button("Disable this window").clicked() { self.control.revoke(); }
                }
                if styled_button(ui, "Enable MCP", Tone::Primary, false).clicked() { Self::ask_assistant_consent(ctx); }
            }
        }));
        if !view.reachable && !view.message.is_empty() { ui.label(&view.message); }
        if let Some(error) = &self.control.broker_error { ui.label(error); }
        ui.separator();
        if let Err(error) = &status { ui.label(error); }
        if matches!(&status, Ok(Some((_, false)))) { ui.label("No active credential. Open Access options to reconnect."); }
        let clients = ["Claude Desktop", "Claude Code", "Codex", "Pi", "Other MCP client"];
        let client_key = Id::unique("settings-assistant-client");
        let mut selected = ctx.data(|d| d.get_temp::<usize>(client_key));
        egui::ComboBox::from_id_salt("assistant-client-picker")
            .selected_text(selected.map_or("Connect an MCP client…", |i| clients[i]))
            .show_ui(ui, |ui| {
                for (i, client) in clients.iter().enumerate() { ui.selectable_value(&mut selected, Some(i), *client); }
            });
        if let Some(i) = selected { ctx.data_mut(|d| d.insert_temp(client_key, i)); }
        if selected == Some(0) {
            ui.strong("How to install the Claude Desktop extension");
            #[cfg(all(windows, bundled_mcpb))]
            {
                ui.small("1. In Kinetic PDF, confirm Enable MCP, then click Show extension in folder to locate Kinetic-PDF.mcpb.");
                ui.small("2. In Claude Desktop, go to Settings → Extensions → Advanced settings → Install Extension…");
                ui.small("3. Select Kinetic-PDF.mcpb and confirm the installation. No token is needed.");
                if ui.add_enabled(view.every, egui::Button::new("Show extension in folder")).on_disabled_hover_text("Confirm Enable MCP first to prepare the installer.").clicked() {
                    if let Err(e) = extension::reveal() { self.toast(format!("Could not show Claude extension: {e}")); }
                }
            }
            #[cfg(not(all(windows, bundled_mcpb)))]
            ui.small("This build does not include the installer. Use a Kinetic PDF build that bundles the Claude Desktop extension.");
        } else if let Some(i) = selected {
            if let Ok(Some((url, has_token))) = status {
            if i == 4 { ui.monospace(&url); }
            ui.horizontal_wrapped(|ui| {
                if i == 4 {
                    if ui.button("Copy URL").clicked() { ctx.copy_text(url.clone()); }
                } else {
                    let setups = assistant_setup(&url);
                    let (label, snippet) = &setups[match i { 1 => 1, 2 => 0, _ => 2 }];
                    if ui.button(*label).clicked() { ctx.copy_text(snippet.clone()); }
                }
                if ui.add_enabled(has_token, egui::Button::new("Copy token")).clicked() {
                    match profile.info() {
                        Ok(Some((_, Some(token)))) => { ctx.copy_text(token.to_string()); self.toast("Bearer copied to clipboard; keep it private".into()); }
                        Ok(_) => self.toast("No credential. Create one first".into()),
                        Err(e) => self.toast(e),
                    }
                }
            });
            ui.small(match i {
                1 => "Merge the JSON into a trusted project's .mcp.json. Set KINETIC_MCP_TOKEN privately.",
                4 => "Use Streamable HTTP with bearer authentication.",
                _ => "Set KINETIC_MCP_TOKEN privately for your client, then run the setup command.",
            });
            } else if status.is_ok() { ui.small("Enable assistant access to get connection details."); }
        }
        ui.collapsing("Access options", |ui| {
        if view.reachable {
            ui.checkbox(&mut self.control.findings_enabled, "Store assistant findings locally").on_hover_text("Turning access off keeps existing local notes.");
        }
        ui.horizontal_wrapped(|ui| {
            for (label, action) in [("Create / rotate credential", CredentialAction::Rotate), ("Revoke for all clients", CredentialAction::Revoke)] {
                let idle = !ctx.data(|d| d.get_temp::<bool>(job)).unwrap_or(false);
                if ui.add_enabled(idle, egui::Button::new(label)).clicked() {
                    self.change_assistant_profile(ctx,action);
                }
            }
        });
        ui.small("On shared PCs, another program could claim the port while Kinetic is closed and capture a reconnecting client's token. If in doubt, stop the client and rotate the credential.");
        });
    }
    #[cfg(feature="mcp")]
    pub(super) fn assistant_view(&self) -> enrollment::View {
        self.control.enrollment.as_ref().map(|s|s.view()).unwrap_or_default()
    }
    #[cfg(feature="mcp")]
    pub(super) fn open_assistant_settings(&mut self, ctx:&egui::Context) {
        ctx.data_mut(|d|d.insert_temp(Id::unique("settings-tab"),SettingsTab::Assistant));
        self.show_settings = true;
    }
    #[cfg(feature="mcp")]
    fn ask_assistant_consent(ctx:&egui::Context) {
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("confirm-assistant-access"),true);
        });
        ctx.request_repaint();
    }
    #[cfg(feature="mcp")]
    fn change_assistant_profile(&mut self,ctx:&egui::Context, action:crate::mcp::CredentialAction) {
        let job = Id::unique("assistant-credential-change");
        ctx.data_mut(|d| d.insert_temp(job,true));
        let ctx=ctx.clone();
        let profile=self.control.connection_profile.clone();
        std::thread::spawn(move || {
            let result=profile.manage(action);
            #[cfg(all(windows, bundled_mcpb))]
            let result = result.and_then(|()| {
                if matches!(action, crate::mcp::CredentialAction::EveryWindow) {
                    extension::prepare().map_err(|e| format!("MCP enabled, but the Claude installer could not be prepared: {e}"))?;
                }
                Ok(())
            });
            ctx.data_mut(|d|d.insert_temp(job,Some(result)));
            ctx.request_repaint();
        });
    }

    #[cfg(feature = "mcp")]
    fn confirm_assistant_access(&mut self, ctx: &egui::Context) {
        let modal = egui::Modal::new(Id::unique("assistant-access-notice")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Enable MCP for every window?");
            ui.label("This shares every Kinetic window this Windows user opens, now and after restarts, until you turn it off. Anyone with the credential can reach any document in an unpaused window.");
            ui.label("A connected MCP client with the bearer token can:");
            ui.label("• List your enabled windows, their document names, full paths and unsaved state. Open local PDFs and read text, page images, drawn shapes, annotations and recent files.");
            ui.label("• Navigate this window; add, change and remove markups, measurements, pins and layers; set page scales; rearrange pages; erase, cut or clip parts of a page's drawing; and save PDFs.");
            ui.label("• Create new PDFs, change your units, author name and saved tool presets, and copy markups to the clipboard.");
            ui.add_space(8.0);
            ui.label("Only connect clients you trust. They may send PDF content to their AI provider. Keep the token private and review any changes.");
            ui.label(RichText::new("Pause excludes this window until resumed or closed. Turn off for every window withdraws all windows. Revoke also invalidates the credential.").small().color(MUTED));
            ui.label(RichText::new("To the extent permitted by law, Kinetic PDF is not responsible for third-party clients’ actions or handling of your data.").small());
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let enable = styled_button(ui, "Enable MCP", Tone::Primary, false).clicked();
                (enable, ui.button("Cancel").clicked())
            }).inner
        });
        let (enable, cancel) = modal.inner;
        if enable {
            self.change_assistant_profile(ctx,crate::mcp::CredentialAction::EveryWindow);
        }
        if enable || cancel || modal.should_close() {
            ctx.data_mut(|data| data.remove::<bool>(Id::unique("confirm-assistant-access")));
            ctx.request_repaint();
        }
    }
}
