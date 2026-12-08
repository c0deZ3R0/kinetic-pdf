//! Broker continuations: nested content/image handles work only in their issuing grant.
//!
//! The synthetic queue endpoint only returns canned metadata. No document, GUI, clipboard or production credential is used.
//! PATH: tests/mcp_broker_review.rs
//! CONSUMED BY: cargo test --test mcp_broker_review (Windows MCP build)
#![cfg(all(windows, feature = "mcp"))]
use kinetic_pdf::{
    control::{self, content, Command, Data, Operation, OperationStatus, Response},
    mcp::TestConnection,
};
use serde_json::{json, Value};
use std::{sync::mpsc, thread, time::Duration};

fn call(url: &str, token: &str, arguments: Value) -> Value {
    tool(url, token, "kinetic_control", arguments)
}
fn tool(url: &str, token: &str, name: &str, arguments: Value) -> Value {
    let body = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name, "arguments":arguments}});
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
    serde_json::from_str::<Value>(&text).unwrap()["result"]["structuredContent"].clone()
}

#[test]
fn the_image_operation_returned_by_content_can_be_polled_in_the_same_window() {
    let id = "review-window";
    let target = json!({"instance":id, "generation":1, "revision":{"edits":0,"arrangement":0,"file":"fixture"}});
    let state: control::State = serde_json::from_value(json!({
        "instance":id, "document":target, "pages":1, "current_page":1, "zoom":1.0, "scroll":[0,0], "viewport":[100,100],
        "dirty":false, "busy":false, "view_ready":true, "palette_open":false, "selected":[], "search_query":"", "search_complete":true,
        "can_undo":false, "can_redo":false
    })).unwrap();
    let profile = TestConnection::new().unwrap();
    let (client, inbox) = control::channel(|| {});
    let server = profile.enable(client, id.into()).unwrap();
    let token = profile.bearer().unwrap();
    let (lift, operation) = thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            let mut first_text_poll = true;
            while stopped.recv_timeout(Duration::from_millis(2)) == Err(mpsc::RecvTimeoutError::Timeout) {
                if let Some(envelope) = inbox.next() {
                    let op = |id, status| {
                        Some(Operation {
                            id,
                            status,
                            error: None,
                        })
                    };
                    if first_text_poll && matches!(envelope.request.command, Command::PollOperation { id: 8 }) {
                        first_text_poll = false;
                        envelope.finish(Err(control::Error::new(
                            control::ErrorCode::QueueFull,
                            "synthetic pending text",
                        )));
                        continue;
                    }
                    let (data, operation) = match envelope.request.command {
                        Command::Sequence { ref steps } => {
                            assert!(matches!(
                                steps[0],
                                Command::Content {
                                    request: content::Request::Status { lift: 1 }
                                }
                            ));
                            let data = Data::Content(content::Reply::Lifting {
                                lift: 1,
                                erased: false,
                                render: op(7, OperationStatus::Pending),
                            });
                            (
                                Some(Data::Sequence {
                                    completed: 1,
                                    results: vec![Some(data)],
                                    error: None,
                                }),
                                None,
                            )
                        }
                        Command::RenderPage { .. } => {
                            let rect = control::PdfRect {
                                left: 0.,
                                bottom: 0.,
                                right: 10.,
                                top: 10.,
                            };
                            let render = control::RenderRead {
                                render_id: "fixture".into(),
                                page: 1,
                                target: state.document.clone().unwrap(),
                                size_px: [10, 10],
                                page_bounds: rect,
                                region: rect,
                                rotation_quarters: 0,
                                pixels_per_pt: [1., 1.],
                                limited: false,
                                pixel_to_pdf_pt: [0.; 6],
                                pdf_to_pixel: [0.; 6],
                                unsaved_not_shown: vec![],
                            };
                            (Some(Data::Render(render)), op(7, OperationStatus::Complete))
                        }
                        Command::ReadText { .. } => (None, op(8, OperationStatus::Pending)),
                        Command::PollOperation { id: 8 } => (None, op(8, OperationStatus::Complete)),
                        Command::Workspace {
                            request: control::workspace::Request::SavePreset(_),
                        } => (
                            Some(Data::Workspace(control::workspace::Reply::SavedPreset {
                                preset: control::markups::PresetRef {
                                    name: "fixture".into(),
                                    group: String::new(),
                                },
                                kind: "pin".into(),
                                placeable: true,
                            })),
                            None,
                        ),
                        Command::Markups {
                            request: control::markups::Request::Preview { .. },
                        } => {
                            let preview = control::markups::Preview {
                                id: "example-preview".into(),
                                page: 1,
                                kind: "pin".into(),
                                name: "fixture".into(),
                                points: vec![],
                                quads: vec![],
                                settings: json!({}),
                            };
                            (
                                Some(Data::Markups(control::markups::Reply::Previewed { preview })),
                                None,
                            )
                        }
                        Command::Content {
                            request: content::Request::Clip { image: true, .. },
                        } => {
                            let render = Some(Operation {
                                id: 7,
                                status: OperationStatus::Pending,
                                error: None,
                            });
                            (
                                Some(Data::Content(content::Reply::Lifting {
                                    lift: 1,
                                    erased: false,
                                    render,
                                })),
                                None,
                            )
                        }
                        Command::Content {
                            request: content::Request::Status { lift: 1 },
                        } => (
                            Some(Data::Content(content::Reply::Lift {
                                lift: 1,
                                status: content::LiftStatus::Done,
                                size_pt: None,
                                placed: vec![],
                                error: None,
                            })),
                            None,
                        ),
                        Command::PollOperation { id: 7 } => (
                            None,
                            Some(Operation {
                                id: 7,
                                status: OperationStatus::Complete,
                                error: None,
                            }),
                        ),
                        _ => panic!("unexpected synthetic operation"),
                    };
                    envelope.finish(Ok(Response {
                        state: state.clone(),
                        data,
                        operation,
                        image_png: None,
                    }));
                }
            }
        });
        let started = call(
            server.url(),
            &token,
            json!({"window_id":id, "target":target, "command":{"command":"content", "request":{
            "operation":"clip", "page":1, "region":{"rect":{"left":10,"bottom":10,"right":20,"top":20}}, "image":true}}}),
        );
        let handle = started
            .pointer("/data/value/render/id")
            .and_then(Value::as_u64)
            .expect("content returned its image operation");
        let done = call(
            server.url(),
            &token,
            json!({"window_id":id, "command":{"command":"poll_operation","id":handle}}),
        );
        assert_eq!(
            done.pointer("/operation/status"),
            Some(&json!("complete")),
            "same-window poll failed: {}",
            done["error"]
        );
        let lift = started.pointer("/data/value/lift").unwrap().as_u64().unwrap();
        let status = tool(
            server.url(),
            &token,
            "kinetic_content",
            json!({"request":{"operation":"status","lift":lift}}),
        );
        assert_eq!(status.pointer("/data/value/lift").unwrap(), lift);
        // The capture finished, but the synthetic responder has no PNG. The error
        // result must still publish the exact same usable lift and render handles.
        let failed = tool(
            server.url(),
            &token,
            "kinetic_content",
            json!({"target":target,"request":{
            "operation":"clip","page":1,"region":{"rect":{"left":10,"bottom":10,"right":20,"top":20}},"image":true}}),
        );
        assert!(failed.get("error").is_some());
        assert_eq!(failed.pointer("/started/value/render/id").unwrap(), handle);
        assert_eq!(failed.pointer("/started/value/lift").unwrap(), lift);
        let sequence = call(
            server.url(),
            &token,
            json!({"target":target,"command":{"command":"sequence","steps":[{"command":"content","request":{"operation":"status","lift":lift}}]}}),
        );
        assert_eq!(
            sequence.pointer("/data/value/results/0/value/render/id").unwrap(),
            handle
        );
        assert_eq!(sequence.pointer("/data/value/results/0/value/lift").unwrap(), lift);
        let region = tool(
            server.url(),
            &token,
            "kinetic_inspect_region",
            json!({"target":target,"page":1}),
        );
        assert_eq!(region.pointer("/render_operation/id").unwrap(), handle);
        let text = region.pointer("/text_operation/id").unwrap();
        let polled = call(
            server.url(),
            &token,
            json!({"command":{"command":"poll_operation","id":text}}),
        );
        assert_eq!(polled.pointer("/operation/id").unwrap(), text);
        let saved = tool(
            server.url(),
            &token,
            "kinetic_save_preset",
            json!({"name":"fixture","kind":"pin"}),
        );
        let args = saved.pointer("/example_next_call/arguments").unwrap();
        assert_eq!(args["window_id"], id);
        let previewed = tool(server.url(), &token, "kinetic_preview_markup", args.clone());
        assert_eq!(previewed.pointer("/next_call/arguments/window_id").unwrap(), id);
        drop(stop);
        (lift, handle)
    });
    drop(server);
    let (client, _inbox) = control::channel(|| {});
    let next = profile.enable(client, "other-window".into()).unwrap();
    let rejected = tool(
        next.url(),
        &token,
        "kinetic_content",
        json!({"window_id":"other-window","request":{"operation":"status","lift":lift}}),
    );
    assert_eq!(rejected.pointer("/error/code").unwrap(), "not_found");
    let rejected = call(
        next.url(),
        &token,
        json!({"window_id":"other-window","command":{"command":"poll_operation","id":operation}}),
    );
    assert_eq!(rejected.pointer("/error/code").unwrap(), "not_found");
}
