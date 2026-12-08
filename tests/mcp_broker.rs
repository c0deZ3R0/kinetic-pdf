//! Two real headless app windows behind one authenticated HTTP broker.
//!
//! PATH: tests/mcp_broker.rs
//! CONSUMED BY: cargo test --test mcp_broker (isolated vault and generated PDFs)
#![cfg(all(windows, feature = "mcp"))]
mod common;
use eframe::{egui, App as _};
use kinetic_pdf::{
    app::App,
    mcp::{CredentialAction, TestConnection},
};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Window {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
}
impl Window {
    fn open(path: PathBuf) -> Self {
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), Some(path));
        Self { app, ctx, frame: eframe::Frame::_new_kittest() }
    }
    fn tick(&mut self) {
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))),
                ..Default::default()
            },
            |ui| self.app.ui(ui, &mut self.frame),
        );
        output.textures_delta.clear();
    }
}
fn post(url: &str, token: &str, host: Option<&str>, extra: &str, body: &str) -> std::io::Result<String> {
    let addr = url.trim_start_matches("http://").trim_end_matches("/mcp");
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(6)))?;
    write!(stream,"POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",host.unwrap_or(addr),body.len())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}
// 100 Continue proves each request has passed authentication/admission and is
// waiting for its body; the ninth must not start schema or document work.
fn ingress_limits(url:&str,token:&str){
    use std::io::{BufRead,BufReader};
    let addr=url.trim_start_matches("http://").trim_end_matches("/mcp");
    for path in ["/health","/.well-known/oauth-protected-resource","/unknown"] {
        let mut s=TcpStream::connect(addr).unwrap();s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s,"GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").unwrap();
        let mut line=String::new();BufReader::new(s).read_line(&mut line).unwrap();assert!(line.starts_with("HTTP/1.1 401"),"{line}");
    }
    // Neither a missing Content-Length nor a single large chunk bypasses the body limit.
    let mut chunked=TcpStream::connect(addr).unwrap();chunked.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(chunked,"POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n200001\r\n").unwrap();
    chunked.write_all(&vec![b' ';2*1024*1024+1]).unwrap();let _=chunked.write_all(b"\r\n0\r\n\r\n");
    let mut line=String::new();BufReader::new(chunked).read_line(&mut line).unwrap();assert!(line.starts_with("HTTP/1.1 413"),"{line}");
    let mut held=Vec::new();
    for _ in 0..8 {
        let mut stream=TcpStream::connect(addr).unwrap();stream.set_read_timeout(Some(Duration::from_secs(7))).unwrap();
        write!(stream,"POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nExpect: 100-continue\r\nContent-Length: 1\r\nConnection: close\r\n\r\n").unwrap();
        let mut reader=BufReader::new(stream);let mut line=String::new();reader.read_line(&mut line).unwrap();assert!(line.starts_with("HTTP/1.1 100"),"{line}");held.push(reader);
    }
    let busy=post(url,token,None,"","{}").unwrap();assert!(busy.starts_with("HTTP/1.1 503"),"{busy}");
    let mut timeout=String::new();held[0].read_to_string(&mut timeout).unwrap();assert!(timeout.contains("HTTP/1.1 408"),"{timeout}");
}
fn call(windows: &mut [Window; 2], url: &str, token: &str, name: &str, args: Value) -> Value {
    let body =
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}).to_string();
    let (url, token) = (url.to_owned(), token.to_owned());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || tx.send(post(&url, &token, None, "MCP-Protocol-Version: 2025-11-25\r\n", &body)).unwrap());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        for w in windows.iter_mut() {
            w.tick();
        }
        if let Ok(r) = rx.try_recv() {
            let reply = r.unwrap();
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            let body: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert!(body["error"].is_null(), "{body}");
            return body["result"]["structuredContent"].clone();
        }
        assert!(Instant::now() < deadline, "timed out waiting for broker");
        thread::sleep(Duration::from_millis(3));
    }
}
#[test]
fn one_endpoint_binds_writes_to_the_selected_document_across_takeover() {
    kinetic_pdf::worker::bind().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for key in ["APPDATA", "LOCALAPPDATA"] {
        std::env::set_var(key, dir.path());
    }
    for key in ["KINETIC_PDF_HELPERS", "KINETIC_PDF_CACHE", "KINETIC_PDF_UPDATE"] {
        std::env::set_var(key, "0");
    }
    let mut windows = [1, 2].map(|pages| {
        let file = dir.path().join(format!("generated-{pages}.pdf"));
        std::fs::write(&file, common::build_pdf(pages, &[])).unwrap();
        Window::open(file)
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    while windows.iter().any(|w| !w.app.control_state().view_ready) {
        for w in &mut windows {
            w.tick();
        }
        assert!(Instant::now() < deadline);
    }
    let group = TestConnection::new().unwrap();
    let ids = windows.each_ref().map(|w| w.app.control_state().instance);
    let first = group.enable(windows[0].app.control_client(), ids[0].clone()).unwrap();
    let url = first.url().to_owned();
    let token = group.bearer().unwrap();
    let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let headers = "MCP-Protocol-Version: 2025-11-25\r\n";
    assert!(post(&url, "incorrect", None, headers, list).unwrap().starts_with("HTTP/1.1 401"));
    assert!(post(&url, &token, None, "Origin: https://untrusted.example\r\n", list)
        .unwrap()
        .starts_with("HTTP/1.1 403"));
    assert!(post(&url, &token, Some("untrusted.example"), headers, list).unwrap().starts_with("HTTP/1.1 403"));
    let schemas = post(&url, &token, None, headers, list).unwrap();
    assert!(schemas.contains("kinetic_list_windows"));
    let oversized = format!("{list}{}", " ".repeat(2 * 1024 * 1024));
    let refused = post(&url, &token, None, headers, &oversized).unwrap();
    assert!(refused.starts_with("HTTP/1.1 413"),"expected body limit refusal: {refused}");
    assert_eq!(call(&mut windows, &url, &token, "kinetic_inspect", json!({}))["window_id"], ids[0]);
    let second = group.enable(windows[1].app.control_client(), ids[1].clone()).unwrap();
    assert_eq!(url, second.url());
    let rows = call(&mut windows, &url, &token, "kinetic_list_windows", json!({}));
    assert_eq!(rows["total"], 2);
    assert!(rows["windows"].as_array().unwrap().iter().any(|w| w["window_id"] == ids[1] && w["pages"] == 2));
    let ambiguous = call(&mut windows, &url, &token, "kinetic_inspect", json!({}));
    assert_eq!(ambiguous["error"]["code"], "invalid_parameters");
    assert_eq!(ambiguous["window_ids"].as_array().unwrap().len(), 2);
    let target = windows[1].app.control_state().document;
    let turn = json!({"operation":"rotate","pages":[1],"quarters":1});
    let rejected =
        call(&mut windows, &url, &token, "kinetic_sheets", json!({"window_id":ids[0],"target":target,"request":turn}));
    assert_eq!(rejected["error"]["code"], "stale_document");
    assert!(windows.iter().all(|w| !w.app.control_state().dirty));
    let placed =
        call(&mut windows, &url, &token, "kinetic_sheets", json!({"window_id":ids[1],"target":target,"request":turn}));
    assert_eq!(placed["dirty"], true, "{placed}");
    assert!(!windows[0].app.control_state().dirty && windows[1].app.control_state().dirty);
    group.manage(CredentialAction::Rotate).unwrap();
    assert!(post(&url, &token, None, headers, list).unwrap().starts_with("HTTP/1.1 401"));
    let fresh = group.bearer().unwrap();
    drop(first);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if post(&url, &fresh, None, headers, list).is_ok_and(|s| s.contains("kinetic_list_windows")) && second.running()
        {
            break;
        }
        assert!(Instant::now() < deadline, "{}", second.status());
        thread::sleep(Duration::from_millis(50));
    }
    let again = post(&url, &fresh, None, headers, list).unwrap();
    assert_eq!(
        schemas.split_once("\r\n\r\n").unwrap().1,
        again.split_once("\r\n\r\n").unwrap().1,
        "tool schemas must survive takeover unchanged"
    );
    let discover = json!({"jsonrpc":"2.0","id":2,"method":"server/discover","params":{"_meta":{
        "io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}});
    let modern = post(
        &url,
        &fresh,
        None,
        "MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: server/discover\r\n",
        &discover.to_string(),
    )
    .unwrap();
    assert!(modern.contains("supportedVersions") && modern.contains("2026-07-28"), "{modern}");
    assert_eq!(call(&mut windows, &url, &fresh, "kinetic_inspect", json!({}))["window_id"], ids[1]);
    assert_eq!(
        call(&mut windows, &url, &fresh, "kinetic_inspect", json!({"window_id":ids[0]}))["error"]["code"],
        "not_found"
    );
    drop(second);
    let deadline=Instant::now()+Duration::from_secs(5);
    while post(&url,&fresh,None,headers,list).is_ok(){assert!(Instant::now()<deadline,"last window did not release the port");thread::yield_now();}
    let reopened = group.enable(windows[0].app.control_client(), ids[0].clone()).unwrap();
    assert_eq!(url, reopened.url());
    assert!(post(&url, &fresh, None, headers, list).unwrap().contains("kinetic_list_windows"));
    ingress_limits(&url,&fresh);
    group.manage(CredentialAction::Revoke).unwrap();
    assert!(post(&url, &fresh, None, headers, list).unwrap().starts_with("HTTP/1.1 401"));
    assert!(group.bearer().is_err());
}
