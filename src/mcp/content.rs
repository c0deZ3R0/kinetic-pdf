//! MCP tool for the content area: `kinetic_content`, which erases, cuts, clips
//! and pastes regions of a page.
//!
//! A cut or clip is lifted in the background. The tool waits for it (up to
//! 25 seconds, asking `status`), and for a clip asked for as an image, waits
//! for the render and attaches the PNG, so either is one call. Replies are
//! `{target, dirty, data}` as the other area tools give, with `lift` added for
//! a cut or clip. No document logic lives here.
//!
//! PATH: src/mcp/content.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::content::{LiftStatus, Reply, Request as Content};
use control::{Command, Data, DocumentTarget, Error, ErrorCode, Request};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const NAME: &str = "kinetic_content";

/// How long a call waits for a cut or clip to be lifted and rendered.
const WAIT: Duration = Duration::from_secs(25);
/// How often it asks meanwhile.
const POLL: Duration = Duration::from_millis(50);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Call {
    /// The document target from the latest inspect or reply. Required except
    /// for `status`.
    target: Option<DocumentTarget>,
    request: Content,
}

pub(super) fn tools() -> Vec<Tool> {
    let schema = serde_json::from_value(schemars::schema_for!(Call).to_value()).expect("object schema");
    let tool = Tool::new(
        NAME,
        "Change a page's own drawing as the Erase, Cut and Clip tools do. erase covers a region of the drawing with paper (markups stay); cut copies that drawing to the clipboard and erases it, and with place_at puts it down elsewhere; clip copies a region with everything over it, with place_at puts it down as a clip markup, and with image returns a PNG of it; paste puts the clipboard down. Regions are a rect or an outline in unrotated PDF points. place_batch captures up to 16 regions from one initial document state, then places them together as one undo step without changing the clipboard. Poll the returned operation or cancel_batch while pending. Edits are saved only when the file is. After an erase, renders and vector reads of that page are refused until the file is saved.",
        Arc::new(schema),
    );
    vec![tool.annotate(ToolAnnotations::new().destructive(true))]
}

pub(super) fn owns(name: &str) -> bool {
    name == NAME
}

impl Handler {
    pub(super) async fn content_tool(&self, _name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let call: Call = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let deadline = Instant::now() + WAIT;
        let started = self.submit(Request { command: Command::Content { request: call.request }, target: call.target }, deadline, cancel).await;
        let Ok(response) = &started else { return Ok(area_reply(started)) };
        let Some(Data::Content(Reply::Lifting { lift, render, .. })) = &response.data else { return Ok(area_reply(started)) };
        let (lift, render) = (*lift, render.clone());
        let outcome = async {
            let lifted = self.wait_lift(lift, deadline, cancel).await?;
            let image = match render {
                Some(operation) => Some(self.render_png(operation, deadline, cancel).await?),
                None => None,
            };
            Ok::<_, Error>((lifted, image))
        }
        .await;
        let response = started.expect("checked above");
        let result = match outcome {
            Ok((lifted, image)) => {
                let mut result = CallToolResult::structured(json!({"target": lifted.state.document, "dirty": lifted.state.dirty, "data": lifted.data, "started": response.data}));
                if let Some((metadata, png)) = image {
                    if let Some(object) = result.structured_content.as_mut().and_then(Value::as_object_mut) {
                        object.insert("render".into(), metadata);
                    }
                    result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png), "image/png"));
                }
                result
            }
            Err(e) => CallToolResult::structured_error(json!({"error": e, "started": response.data, "next": "Ask kinetic_content status with this lift to see whether it finished"})),
        };
        Ok(result.into())
    }

    /// Asks `status` until lift `lift` is done or failed.
    async fn wait_lift(&self, lift: u64, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        loop {
            let status = Request { command: Command::Content { request: Content::Status { lift } }, target: None };
            let response = self.submit(status, deadline, cancel).await?;
            match &response.data {
                Some(Data::Content(Reply::Lift { status: LiftStatus::Lifting, .. })) => {}
                Some(Data::Content(Reply::Lift { status: LiftStatus::Failed, error, .. })) => {
                    return Err(Error::new(ErrorCode::Failed, error.clone().unwrap_or_else(|| "The lift failed".to_owned())));
                }
                _ => return Ok(response),
            }
            if Instant::now() + POLL >= deadline {
                return Err(Error::new(ErrorCode::Timeout, "Still lifting after 25 seconds"));
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// The finished render `operation`'s metadata and PNG.
    async fn render_png(&self, operation: control::Operation, deadline: Instant, cancel: &CancellationToken) -> std::result::Result<(Value, std::sync::Arc<[u8]>), Error> {
        loop {
            let poll = Request { command: Command::PollOperation { id: operation.id }, target: None };
            let latest = self.submit(poll, deadline, cancel).await?;
            let status = latest.operation.as_ref().map(|o| (o.status.clone(), o.error.clone()));
            match status {
                Some((control::OperationStatus::Complete, _)) => {
                    let png = latest.image_png.ok_or_else(|| Error::new(ErrorCode::Unavailable, "The image expired or was invalidated; clip again"))?;
                    return Ok((serde_json::to_value(&latest.data).unwrap_or_default(), png));
                }
                Some((control::OperationStatus::Failed, error)) => return Err(error.unwrap_or_else(|| Error::new(ErrorCode::Failed, "The image failed"))),
                _ => {}
            }
            if Instant::now() + POLL >= deadline {
                return Err(Error::new(ErrorCode::Timeout, "The image is still rendering; poll its operation with kinetic_control poll_operation"));
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_parses_strictly_and_is_marked_destructive() {
        let [tool]: [Tool; 1] = tools().try_into().ok().unwrap();
        assert_eq!(tool.annotations.as_ref().and_then(|a| a.destructive_hint), Some(true));
        let erase = json!({"request": {"operation": "erase", "page": 1, "region": {"rect": {"left": 0, "bottom": 0, "right": 10, "top": 10}}}});
        assert!(serde_json::from_value::<Call>(erase).is_ok());
        let cut = json!({"request": {"operation": "cut", "page": 1, "region": {"outline": [[0, 0], [10, 0], [5, 8]]}, "place_at": {"page": 2, "at": [100, 100]}}});
        assert!(serde_json::from_value::<Call>(cut).is_ok());
        let typo = json!({"request": {"operation": "erase", "page": 1, "regoin": {}}});
        assert!(serde_json::from_value::<Call>(typo).is_err());
    }

    #[test]
    fn a_cut_waits_for_its_lift_before_answering() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        let state: control::State = serde_json::from_value(json!({
            "instance": "test", "document": null, "path": null, "pages": 1, "current_page": 0, "zoom": 1.0, "scroll": [0, 0],
            "viewport": [0, 0], "dirty": true, "busy": false, "view_ready": true, "palette_open": false, "active_tool": null,
            "active_layer": null, "selected": [], "search_query": "", "search_complete": true, "can_undo": true, "can_redo": false
        }))
        .unwrap();
        let answers = std::thread::spawn(move || {
            let reply = |data: Reply| Ok(control::Response { state: state.clone(), data: Some(Data::Content(data)), operation: None, image_png: None });
            let lifting = |status| Reply::Lift { lift: 1, status, size_pt: Some([10.0, 10.0]), placed: Vec::new(), error: None };
            let replies = [reply(Reply::Lifting { lift: 1, erased: true, render: None }), reply(lifting(LiftStatus::Lifting)), reply(lifting(LiftStatus::Done))];
            for answer in replies {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let envelope = loop {
                    if let Some(envelope) = inbox.next() {
                        break envelope;
                    }
                    assert!(std::time::Instant::now() < deadline, "the tool stopped asking");
                    std::thread::sleep(Duration::from_millis(5));
                };
                envelope.finish(answer);
            }
        });
        let args = json!({"target": null, "request": {"operation": "cut", "page": 1, "region": {"rect": {"left": 0, "bottom": 0, "right": 10, "top": 10}}}});
        let Value::Object(args) = args else { unreachable!() };
        let result = runtime.block_on(handler.content_tool(NAME, args, &CancellationToken::new())).unwrap();
        answers.join().unwrap();
        let text = format!("{result:?}");
        assert!(text.contains("done") && text.contains("lifting"), "the finished lift, and how it started: {text}");
    }
}
