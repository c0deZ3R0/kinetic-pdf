//! Window-lifetime consent supervisor: observes the public profile independently of UI frames.
//!
//! PATH: src/app/settings/enrollment.rs
//! CONSUMED BY: native window startup, Assistant Settings and the status indicator
use crate::{
    control::Client,
    mcp::{ConnectionProfile, Server},
};
use eframe::egui;
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct WindowState {
    server: Option<Server>,
    every: bool,
    paused: bool,
    error: Option<String>,
    withdrawals: u64,
    retry_after: Option<std::time::Instant>,
}
impl WindowState {
    fn withdraw(&mut self) {
        if self.server.take().is_some() {
            self.withdrawals += 1;
        }
    }
}
#[derive(Default, PartialEq, Clone)]
pub(in crate::app) struct View {
    pub every: bool,
    pub paused: bool,
    pub registered: bool,
    pub reachable: bool,
    pub message: String,
    pub withdrawals: u64,
}
struct Inner {
    state: Mutex<WindowState>,
    profile: ConnectionProfile,
    client: Client,
    id: String,
}
impl Inner {
    fn refresh(&self) {
        let mut state = self.state.lock().unwrap();
        let (every, ready, generation) = match self.profile.access() {
            Ok(Some(status)) => status,
            Ok(None) => {
                if state.server.is_some() {
                    state.withdraw();
                    state.error = Some(
                        "Connection profile disappeared; access is closed. Check Windows Credential Manager.".into(),
                    );
                }
                state.every = false;
                return;
            }
            Err(error) => {
                state.withdraw();
                state.error = Some(error);
                return;
            }
        };
        state.every = every;
        state.error = None;
        if let Some(server) = state.server.as_ref().filter(|s| s.generation() != generation) {
            // Its credential lease is already fenced. Let the old term finish its
            // management reply before dropping its runtime underneath the caller.
            if !server.finished() {
                state.error = Some("Withdrawing this window…".into());
                return;
            }
            state.withdraw();
        }
        if !ready && (every || state.server.is_some()) {
            state.error =
                Some("Credential unavailable or change incomplete. Rotate in Settings before reconnecting.".into());
        }
        if every && ready && !state.paused && state.server.as_ref().is_some_and(Server::finished) {
            let retry = state
                .retry_after
                .get_or_insert_with(|| std::time::Instant::now() + Duration::from_secs(10));
            if std::time::Instant::now() >= *retry {
                state.withdraw();
                state.retry_after = None;
            }
        }
        if every && ready && !state.paused && state.server.is_none() {
            match self.profile.follow(self.client.clone(), self.id.clone(), generation) {
                Ok(server) => state.server = Some(server),
                Err(error) => state.error = Some(error),
            }
        }
    }
    fn view(&self) -> View {
        let state = self.state.lock().unwrap();
        View {
            every: state.every,
            paused: state.paused,
            registered: state.server.is_some(),
            reachable: state.server.as_ref().is_some_and(Server::reachable),
            message: state
                .error
                .clone()
                .or_else(|| state.server.as_ref().map(Server::status))
                .unwrap_or_default(),
            withdrawals: state.withdrawals,
        }
    }
}
pub(in crate::app) struct Enrollment {
    inner: Arc<Inner>,
    wake: Option<mpsc::SyncSender<()>>,
}
impl Enrollment {
    pub fn start(profile: ConnectionProfile, client: Client, id: String, ctx: egui::Context) -> Result<Self, String> {
        let inner = Arc::new(Inner {
            state: Mutex::new(WindowState::default()),
            profile,
            client,
            id,
        });
        let (wake, rx) = mpsc::sync_channel(1);
        let worker = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("assistant-consent".into())
            .spawn(move || {
                let mut shown = View::default();
                loop {
                    let Some(inner) = worker.upgrade() else { break };
                    inner.refresh();
                    let view = inner.view();
                    if view != shown {
                        ctx.request_repaint();
                        shown = view;
                    }
                    drop(inner);
                    if let Err(mpsc::RecvTimeoutError::Disconnected) = rx.recv_timeout(Duration::from_secs(1)) {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            inner,
            wake: Some(wake),
        })
    }
    pub fn view(&self) -> View {
        self.inner.view()
    }
    pub fn withdrawals(&self) -> u64 {
        self.inner.state.lock().unwrap().withdrawals
    }
    pub fn changed(&self) {
        if let Some(tx) = &self.wake {
            let _ = tx.try_send(());
        }
    }
    pub fn pause(&self) {
        let mut state = self.inner.state.lock().unwrap();
        state.paused = state.every;
        state.withdraw();
    }
    pub fn resume(&self) {
        self.inner.state.lock().unwrap().paused = false;
        self.changed();
    }
    pub fn enable_local(&self) -> Result<(), String> {
        let mut state = self.inner.state.lock().unwrap();
        if state.server.is_none() {
            state.server = Some(
                self.inner
                    .profile
                    .enable(self.inner.client.clone(), self.inner.id.clone())?,
            );
        }
        Ok(())
    }
}
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{
        app::{tests::app_with_a_document, App},
        mcp::{CredentialAction as Action, TestConnection},
    };
    use serde_json::{json, Value};
    use std::{net::TcpStream, thread, time::Instant};

    fn eventually(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !condition() {
            assert!(Instant::now() < deadline, "standing access did not settle");
            thread::yield_now();
        }
    }
    fn window(test: &TestConnection, empty: bool) -> App {
        let (mut app, _) = app_with_a_document();
        if empty {
            app.doc = None;
        }
        app.use_assistant_test_profile(test);
        app
    }
    fn tool(apps: &mut [&mut App], url: &str, token: &str, name: &str, args: Value) -> Value {
        thread::scope(|scope| {
            let call = scope.spawn(|| {
                let body =
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
                let text = ureq::post(url)
                    .header("Authorization", &format!("Bearer {token}"))
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream")
                    .header("MCP-Protocol-Version", "2025-11-25")
                    .send(body.to_string().as_str())
                    .unwrap()
                    .body_mut()
                    .read_to_string()
                    .unwrap();
                serde_json::from_str(&text).unwrap()
            });
            eventually(|| {
                for w in apps.iter_mut() {
                    w.drain_control();
                }
                call.is_finished()
            });
            call.join().unwrap()
        })
    }
    #[test]
    fn standing_access_follows_new_and_empty_windows_but_only_local_ui_can_change_it() {
        let test = TestConnection::new().unwrap();
        let profile = test.profile();
        let mut a = window(&test, false);
        assert!(!a.assistant_view().reachable);
        assert!(profile.status().unwrap().is_none());
        a.start_mcp();
        assert!(
            a.assistant_view().reachable,
            "manual registration needs the same visible indicator"
        );
        let (url, _) = profile.status().unwrap().unwrap();
        let addr = url.trim_start_matches("http://").trim_end_matches("/mcp");
        let initial = test.bearer().unwrap();
        test.manage(Action::EveryWindow).unwrap();
        eventually(|| a.assistant_view().every);
        let mut b = window(&test, true);
        eventually(|| b.assistant_view().reachable);
        let target = a.control_state().document.unwrap();
        let list = tool(&mut [&mut a, &mut b], &url, &initial, "kinetic_list_windows", json!({}));
        let rows = list
            .pointer("/result/structuredContent/windows")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row["pages"] == 0 && row["path"].is_null() && row["document_name"].is_null()));
        for (name, args) in [
            (
                "kinetic_control",
                json!({"window_id":target.instance,"command":{"command":"set_assistant_access","every":false}}),
            ),
            (
                "kinetic_workspace",
                json!({"window_id":target.instance,"operation":"set_preferences","pause":true}),
            ),
            (
                "kinetic_control",
                json!({"window_id":target.instance,"target":target,"command":{"command":"palette_choose","label":"Turn off for every window"}}),
            ),
        ] {
            let denied = tool(&mut [&mut a, &mut b], &url, &initial, name, args);
            assert!(
                denied.get("error").is_some() || denied.pointer("/result/isError") == Some(&json!(true)),
                "expected refusal from {name}: {denied}"
            );
        }
        assert!(a.assistant_view().reachable && b.assistant_view().reachable && profile.access().unwrap().unwrap().0);
        b.control.revoke();
        assert!(!b.assistant_view().reachable && b.assistant_view().paused);
        eventually(|| {
            tool(&mut [&mut a], &url, &initial, "kinetic_list_windows", json!({}))
                .pointer("/result/structuredContent/total")
                == Some(&json!(1))
        });
        test.manage(Action::Rotate).unwrap();
        assert!(profile.access().unwrap().unwrap().0);
        let token = test.bearer().unwrap();
        assert!(initial.as_str() != token.as_str());
        assert!(!b.assistant_view().reachable);
        b.control.enrollment.as_ref().unwrap().resume();
        eventually(|| b.assistant_view().reachable);
        let ctx = b.ctx.clone();
        b.open_assistant_settings(&ctx);
        assert!(
            b.show_settings
                && ctx.data(|d| d.get_temp::<super::super::SettingsTab>(egui::Id::unique("settings-tab")))
                    == Some(super::super::SettingsTab::Assistant)
        );
        b.control.revoke();
        drop(b);
        drop(a);
        eventually(|| TcpStream::connect(addr).is_err());
        let a = window(&test, true);
        let b = window(&test, false);
        eventually(|| a.assistant_view().reachable && b.assistant_view().reachable);
        test.manage(Action::ThisWindowOnly).unwrap();
        // Does not rely on another UI frame or the supervisor's next poll.
        assert!(!a.assistant_view().reachable && !b.assistant_view().reachable);
        eventually(|| TcpStream::connect(addr).is_err());
        eventually(|| !a.assistant_view().registered && !b.assistant_view().registered);
        assert!(!profile.access().unwrap().unwrap().0);
        assert!(test.bearer().unwrap() == token);
        test.manage(Action::EveryWindow).unwrap();
        eventually(|| a.assistant_view().reachable && b.assistant_view().reachable);
        test.manage(Action::Revoke).unwrap();
        assert!(!profile.access().unwrap().unwrap().0 && test.bearer().is_err());
        eventually(|| TcpStream::connect(addr).is_err());
        drop((a, b));
        let fresh = window(&test, true);
        assert!(!fresh.assistant_view().reachable);
    }
}
impl Drop for Enrollment {
    fn drop(&mut self) {
        self.wake.take();
        let mut state = self.inner.state.lock().unwrap();
        state.paused = true;
        state.withdraw();
    }
}
