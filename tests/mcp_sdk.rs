//! Independent protocol check against a real window queue using the Python MCP SDK.
//!
//! PATH: tests/mcp_sdk.rs
//! CONSUMED BY: cargo test --test mcp_sdk -- --ignored (see tests/mcp_sdk/README.md)
#![cfg(all(windows, feature = "mcp"))]
use eframe::{egui, App as _};
use kinetic_pdf::{app::App, mcp::TestConnection};
use std::{
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
#[ignore = "set KINETIC_MCP_TEST_PYTHON to a Python interpreter with mcp==1.26.0"]
fn independent_client_negotiates_discovers_and_calls_two_tools() {
    let python = std::env::var_os("KINETIC_MCP_TEST_PYTHON").expect("Python interpreter with MCP SDK");
    kinetic_pdf::worker::bind().unwrap();
    let directory = tempfile::tempdir().unwrap();
    for key in ["APPDATA", "LOCALAPPDATA"] {
        std::env::set_var(key, directory.path());
    }
    for key in ["KINETIC_PDF_CACHE", "KINETIC_PDF_HELPERS", "KINETIC_PDF_UPDATE"] {
        std::env::set_var(key, "0");
    }
    let ctx = egui::Context::default();
    let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    let mut frame = eframe::Frame::_new_kittest();
    let profile = TestConnection::new().unwrap();
    let server = profile.enable(app.control_client(), app.control_state().instance).unwrap();
    let mut child = Command::new(python).arg("tests/mcp_sdk/client.py").stdin(Stdio::piped()).spawn().unwrap();
    // Credentials never appear in argv, logs or on disk.
    writeln!(child.stdin.take().unwrap(), "{}\n{}", server.url(), profile.bearer().unwrap().as_str()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui, &mut frame));
        output.textures_delta.clear();
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "MCP SDK rejected the exchange: {status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Independent MCP client timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
