//! Claude Desktop stdio adapter for the existing JSON-response HTTP broker.
//! PATH: src/mcp/broker/desktop.rs
//! CONSUMED BY: src/bin/kinetic-claude.rs. Never enrolls a window or creates credentials.
use super::vault::{self, Mode, Status};
use serde_json::{json, Value};
use std::{io::{self, BufRead, Read, Write}, time::Duration};

const UNAVAILABLE: &str = "Open Kinetic PDF and enable Settings → Assistant access. If a write was interrupted, inspect the document before retrying.";

pub fn run_stdio() -> io::Result<()> {
    bridge(vault::TARGET, io::stdin().lock(), io::stdout().lock())
}

fn bridge(target: &str, input: impl BufRead, output: impl Write) -> io::Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).max_redirects(0)
        .timeout_global(Some(Duration::from_secs(75))).build().into();
    let mut version = None;
    serve(input, output, |request| {
        let status = Status::load(target).ok().flatten()?;
        if status.mode != Mode::Ready || status.serving_term.is_none() { return None; }
        let lease = status.lease?.observer().ok()?;
        let profile = vault::load(target).ok().flatten()?;
        if status.port != profile.port || !lease.active() { return None; }
        let mut post = agent.post(format!("http://127.0.0.1:{}/mcp", profile.port))
            .header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream")
            .header("Authorization", format!("Bearer {}", profile.bearer?.as_str()));
        if let Some(v) = version.as_deref() { post = post.header("MCP-Protocol-Version", v); }
        let mut reply = post.send(request.to_string()).ok()?;
        if reply.status().as_u16() != 200 { return None; }
        let body = reply.body_mut().with_config().limit(34 * 1024 * 1024).read_to_vec().ok()?;
        let answer: Value = serde_json::from_slice(&body).ok()?;
        if request.get("id") != answer.get("id") || answer.get("jsonrpc")?.as_str()? != "2.0" { return None; }
        if request["method"] == "initialize" {
            version = answer.pointer("/result/protocolVersion").and_then(Value::as_str).map(String::from);
        }
        Some(answer)
    })
}

fn serve(mut input: impl BufRead, mut output: impl Write, mut send: impl FnMut(&Value) -> Option<Value>) -> io::Result<()> {
    const LIMIT: usize = 2 * 1024 * 1024;
    loop {
        let mut line = Vec::new();
        if (&mut input).take((LIMIT+2) as u64).read_until(b'\n', &mut line)? == 0 { return Ok(()); }
        if line.last() == Some(&b'\n') { line.pop(); }
        if line.len() > LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let reply = match serde_json::from_slice::<Value>(&line) {
            Ok(request) => {
                let reply = send(&request);
                let Some(id) = request.get("id") else { continue };
                reply.unwrap_or_else(|| json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":UNAVAILABLE}}))
            }
            Err(_) => json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid JSON"}}),
        };
        serde_json::to_writer(&mut output, &reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

#[test]
fn initialize_and_discover_through_an_isolated_broker() {
    let fixture = super::TestConnection::new().unwrap();
    let (client, _inbox) = crate::control::channel(|| {});
    let _server = fixture.enable(client, "sample".into()).unwrap();
    let input = [json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"sample","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})].map(|v|v.to_string()).join("\n");
    let mut out = Vec::new();
    bridge(&fixture.profile().0, input.as_bytes(), &mut out).unwrap();
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&out).into_iter().collect::<Result<_,_>>().unwrap();
    assert_eq!(replies.len(),2); assert!(replies[0].pointer("/result/serverInfo").is_some(), "{}", replies[0]);
    assert!(replies[1]["result"]["tools"].as_array().unwrap().iter().any(|t|t["name"]=="kinetic_list_windows"));
}

#[test]
fn notifications_are_silent_and_unavailable_writes_are_not_replayed() {
    let mut calls=0; let mut out=Vec::new();
    serve(&b"{\"method\":\"notifications/initialized\"}\n{\"id\":5,\"method\":\"tools/call\"}\n"[..], &mut out, |_| {calls+=1;None}).unwrap();
    assert_eq!(calls,2); let reply:Value=serde_json::from_slice(&out).unwrap();
    assert_eq!(reply["id"],5); assert_eq!(reply["error"]["code"],-32000);
}
