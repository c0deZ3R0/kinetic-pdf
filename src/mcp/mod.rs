//! MCP handler - exposes the control contract as MCP tools.
//!
//! An adapter to `control`, not an owner of application state: it lists the
//! enabled windows, task tools, each area's read and write pair (`area`) and the general
//! `kinetic_control` schema, and forwards every call through the bounded control
//! queue. Slow work (renders, text, opening a file) is waited for here, up to a
//! deadline, so a client usually gets one answer instead of an id to poll; image
//! bytes travel as MCP image blocks, never inside metadata.
//!
//! PATH: src/mcp/mod.rs
//! CONSUMED BY: src/mcp/server.rs (HTTP transport), src/app (enables per window)
mod area;
#[cfg(windows)]
mod broker;
#[cfg(not(windows))]
#[path = "broker/unsupported.rs"]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::*;
mod content;
mod findings;
mod layers;
mod markups;
mod pins;
mod presets;
mod reads;
mod region;
#[cfg(windows)]
mod server;
mod sheets;
mod settings_schema;
mod vectors;
mod workspace;
use base64::{prelude::BASE64_STANDARD, Engine};
use crate::control;
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler};
#[cfg(windows)]
pub use broker::desktop::run_stdio;
#[cfg(windows)]
pub use broker::{Action as CredentialAction, ConnectionProfile, Server, TestConnection};
#[cfg(windows)]
use broker::routing::RouterHandler;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const INSPECT: &str = "kinetic_inspect";
const CONTROL: &str = "kinetic_control";

/// How long a call waits for the app, and for an operation it starts.
const WAIT: Duration = Duration::from_secs(30);
/// How long a render waits for its image before handing back the operation.
const RENDER_WAIT: Duration = Duration::from_secs(25);
/// How often a waiting call checks its ticket or operation.
const TICK: Duration = Duration::from_millis(10);
const POLL: Duration = Duration::from_millis(75);

/// What the server tells a client about using the tools, once per connection.
fn instructions() -> String {
    let tools = "Use kinetic_search for a phrase across sheets and kinetic_read_page for a known sheet. \
        For visual tasks use kinetic_inspect_region: the image, its text and what is drawn over it in one call. \
        Reuse the returned target for edits. \
        Everything drawn over the pages (measurements, shapes, text boxes, highlights) is read with kinetic_read_markups and changed with kinetic_markups: \
        place many at once (highlights from search quads or text bounds), edit, reshape, delete or copy them. \
        For takeoff from a drawing's coloured fills use kinetic_read_vectors (summary to find the colour, list to pick shapes, outlines for clean polygons), \
        then place areas with a vector_shapes anchor. \
        kinetic_preview_markup and kinetic_commit_markup place one shape the user sees first. \
        kinetic_layers, kinetic_sheets (with its own undo), kinetic_pins and kinetic_content handle layers, sheet order and labels, named points, \
        and erasing, cutting or clipping page content; kinetic_workspace handles new PDFs, layout, units, author and presets. \
        Each area has a read-only kinetic_read_ tool for its reads. \
        For custom Kinetic tools: save_preset, then preview_markup and commit_markup; select_preset_for_user is only for the user to draw.";
    let findings = "Use kinetic_pins remember only for findings the user asks to keep in the PDF. Never save automatically.";
    format!("Use kinetic_list_windows to choose an enabled window; pass window_id when there is more than one. {tools} {} {findings}", findings::INSTRUCTIONS)
}

fn object_schema(value: serde_json::Value) -> Arc<JsonObject> {
    Arc::new(serde_json::from_value(value).expect("object schema"))
}

fn inspect_tool() -> Tool {
    let empty = serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false});
    let mut tool = Tool::new(INSPECT, "Inspect the connected Kinetic PDF window and get the document target for subsequent commands.", object_schema(empty));
    tool.annotations = Some(ToolAnnotations::new().read_only(true));
    tool
}

fn control_tool() -> Tool {
    let mut schema = rmcp::schemars::schema_for!(control::Request).to_value();
    schema["properties"]["include_state"] = serde_json::json!({"type":"boolean", "default":true,
        "description":"False returns only document and dirty in state; operation, data and image are unchanged."});
    narrow_control_discovery(&mut schema);
    let description = "File operations, image rendering and polling, page scales, navigation, command palette, sequences, replay-safe writes and demos. Use dedicated tools for named areas, inspection, text and search. Pages are one-based; coordinates are unrotated PDF points (bottom-left). \
        Writes require the latest document target.";
    Tool::new(CONTROL, description, object_schema(schema))
}

/// Discover a single direct route for each area. Legacy control calls remain
/// decodable. Nested commands reuse the request syntax of their dedicated tool
/// rather than embedding every area union a second time in discovery.
fn narrow_control_discovery(schema: &mut serde_json::Value) {
    use serde_json::{json, Value};
    let defs = schema["$defs"].as_object_mut().expect("command definitions");
    fn nested(v: &mut Value) {
        if v.get("$ref").and_then(Value::as_str) == Some("#/$defs/Command") {
            *v = json!({"type":"object","required":["command"],"properties":{"command":{"type":"string"}},
                "description":"Native command. For area operations use {command: 'markups' (or another area name), request: the dedicated tool's request}. The enclosing command sets nesting restrictions."});
        } else if let Some(o) = v.as_object_mut() { for child in o.values_mut() { nested(child); } }
        else if let Some(a) = v.as_array_mut() { for child in a { nested(child); } }
    }
    for def in defs.values_mut() { nested(def); }
    let variants = defs["Command"]["oneOf"].as_array().expect("command union").iter().filter(|v| {
        let tag = &v["properties"]["command"];
        let name = tag["const"].as_str().or_else(|| tag["enum"][0].as_str());
        !matches!(name, Some("inspect" | "read_text" | "find" | "markups" | "vectors" | "layers" | "sheets" | "pins" | "content" | "workspace"))
    }).cloned().collect();
    defs.get_mut("Command").unwrap()["oneOf"] = Value::Array(variants);
    area::prune_definitions(schema);
}

fn all_tools() -> &'static [Tool] {
    static SCHEMAS: std::sync::OnceLock<Vec<Tool>> = std::sync::OnceLock::new();
    SCHEMAS.get_or_init(build_tools)
}
fn build_tools() -> Vec<Tool> {
    let mut tools: Vec<Tool> = reads::tools().into();
    tools.extend([region::tool(), inspect_tool(), control_tool(), findings::tool()]);
    tools.extend(presets::tools());
    tools.extend(markups::tools());
    tools.extend(vectors::tools());
    tools.extend(layers::tools());
    tools.extend(sheets::tools());
    tools.extend(pins::tools());
    tools.extend(content::tools());
    tools.extend(workspace::tools());
    settings_schema::apply(&mut tools);
    #[cfg(windows)]
    broker::routing::add_window_tools(&mut tools);
    tools
}

/// An area tool's reply: `{target, dirty, data}` (with `operation` while one is still
/// running), or `{error}` flagged as a tool error.
fn area_reply(result: control::Result) -> CallToolResponse {
    match result {
        Ok(r) => {
            let mut reply = serde_json::json!({"target": r.state.document, "dirty": r.state.dirty, "data": r.data});
            if let Some(operation) = r.operation.filter(|op| op.status == control::OperationStatus::Pending) {
                reply["operation"] = serde_json::json!(operation);
            }
            CallToolResult::structured(reply)
        }
        Err(e) => CallToolResult::structured_error(serde_json::json!({"error": e})),
    }
    .into()
}

/// A `kinetic_control` reply: the response as metadata, and its PNG, if any, as an
/// image block.
fn control_reply(result: control::Result, include_state: bool) -> Result<CallToolResponse, ErrorData> {
    let mut response = match result {
        Ok(response) => response,
        Err(error) => return Ok(CallToolResult::structured_error(serde_json::json!({"error": error})).into()),
    };
    let png = response.image_png.take();
    let mut metadata = serde_json::to_value(response).map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
    if !include_state {
        if let Some(state) = metadata["state"].as_object_mut() { state.retain(|key, _| matches!(key.as_str(), "document" | "dirty")); }
    }
    let mut result = CallToolResult::structured(metadata);
    if let Some(png) = png {
        result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png), "image/png"));
    }
    Ok(result.into())
}

fn cancelled() -> control::Error {
    control::Error::new(control::ErrorCode::Cancelled, "Request cancelled; inspect before retrying an operation that may have started")
}

fn timed_out() -> control::Error {
    control::Error::new(control::ErrorCode::Timeout, "App did not answer; queued work is cancelled. Inspect before retrying")
}

#[derive(Clone)]
struct Handler {
    client: control::Client,
}

impl Handler {
    /// Shared by the area tool modules: run one command, wait for an operation it
    /// starts, and return a compact `{target, dirty, data}` result. The full window
    /// state is left to `kinetic_inspect` to keep replies small.
    pub(super) async fn area(&self, command: control::Command, target: Option<control::DocumentTarget>, cancel: &CancellationToken) -> CallToolResponse {
        let deadline = Instant::now() + WAIT;
        let result = match self.submit(control::Request { command, target }, deadline, cancel).await {
            Ok(started) if started.operation.is_some() => self.finish(started, deadline, cancel).await,
            other => other,
        };
        area_reply(result)
    }

    /// Waits for the operation a reply started, keeping the reply's data, so the
    /// client gets one answer rather than an id to poll (unless time runs out).
    async fn finish(&self, started: control::Response, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        let data = started.data.clone();
        let mut done = self.wait_operation(started, deadline, cancel).await?;
        done.data = data;
        Ok(done)
    }

    /// Queues `request` for the app and waits for its answer until `deadline`.
    async fn submit(&self, request: control::Request, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        #[cfg(windows)]
        let remaining = broker::queue_budget(remaining);
        if remaining.is_zero() {
            return Err(timed_out());
        }
        let ticket = self.client.submit(request, remaining)?;
        loop {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            if let Some(result) = ticket.try_result() {
                return result;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep_until(deadline) => return Err(timed_out()),
                _ = tokio::time::sleep(TICK) => {},
            }
        }
    }

    /// Polls the operation `response` started until it ends or `deadline`, when the
    /// pending response is returned for the client to poll.
    async fn wait_operation(&self, mut response: control::Response, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        loop {
            let Some(op) = &response.operation else {
                return Err(control::Error::new(control::ErrorCode::Failed, "Missing operation"));
            };
            match op.status {
                control::OperationStatus::Complete => return Ok(response),
                control::OperationStatus::Failed => {
                    let failed = || control::Error::new(control::ErrorCode::Failed, "Operation failed");
                    return Err(op.error.clone().unwrap_or_else(failed));
                }
                control::OperationStatus::Pending => {}
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep_until(deadline) => return Ok(response),
                _ = tokio::time::sleep(POLL) => {},
            }
            let poll = control::Request { command: control::Command::PollOperation { id: op.id }, target: None };
            match self.submit(poll, deadline, cancel).await {
                Ok(next) => response = next,
                Err(e) if matches!(e.code, control::ErrorCode::Timeout | control::ErrorCode::QueueFull) && !cancel.is_cancelled() => return Ok(response),
                Err(e) => return Err(e),
            }
        }
    }

    async fn inspect(&self, arguments: JsonObject, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        if !arguments.is_empty() {
            return Err(ErrorData::invalid_params("Inspect takes no arguments", None));
        }
        let request = control::Request { command: control::Command::Inspect, target: None };
        control_reply(self.submit(request, Instant::now() + WAIT, cancel).await, true)
    }

    /// `kinetic_control`: one request, waiting for a render's image.
    async fn control(&self, mut arguments: JsonObject, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let include_state = arguments.remove("include_state").map(|v| v.as_bool().ok_or_else(|| ErrorData::invalid_params("include_state must be a boolean", None))).transpose()?.unwrap_or(true);
        let request: control::Request = serde_json::from_value(serde_json::Value::Object(arguments)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let render = matches!(request.command, control::Command::RenderPage { .. });
        let deadline = Instant::now() + if render { RENDER_WAIT } else { WAIT };
        let result = match self.submit(request, deadline, cancel).await {
            Ok(response) if render => self.wait_operation(response, deadline, cancel).await,
            other => other,
        };
        control_reply(result, include_state)
    }
}

impl Handler {
    async fn dispatch(&self, name: &str, arguments: JsonObject, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        match name {
            INSPECT => self.inspect(arguments, cancel).await,
            CONTROL => self.control(arguments, cancel).await,
            region::NAME => self.inspect_region(arguments, cancel).await,
            findings::NAME => self.findings(arguments, cancel).await,
            reads::PAGE | reads::SEARCH => self.task_read(name, arguments, cancel).await,
            presets::SAVE | presets::SELECT | presets::PREVIEW | presets::COMMIT => self.preset_tool(name, arguments, cancel).await,
            _ if markups::owns(name) => self.markups_tool(name, arguments, cancel).await,
            _ if vectors::owns(name) => self.vectors_tool(name, arguments, cancel).await,
            _ if layers::owns(name) => self.layers_tool(name, arguments, cancel).await,
            _ if sheets::owns(name) => self.sheets_tool(name, arguments, cancel).await,
            _ if pins::owns(name) => self.pins_tool(name, arguments, cancel).await,
            _ if content::owns(name) => self.content_tool(name, arguments, cancel).await,
            _ if workspace::owns(name) => self.workspace_tool(name, arguments, cancel).await,
            _ => Err(ErrorData::invalid_params("Unknown tool", None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Operation, OperationStatus, Response, State};

    /// Measure the same serialized discovery result as the broker, without a live endpoint.
    #[cfg(windows)]
    #[test]
    fn window_discovery_contract_and_payload() {
        let tools = all_tools();
        let result = ListToolsResult { tools: tools.to_vec(), ..Default::default() };
        let bytes = serde_json::to_vec(&result).unwrap().len();
        let mut sizes = Vec::new();
        for tool in tools {
            let id = tool.input_schema.get("properties").and_then(|p| p.get("window_id"));
            if tool.name == "kinetic_list_windows" { assert!(id.is_none()); }
            else { assert_eq!(id.and_then(|v| v.get("minLength")).and_then(|v| v.as_u64()),Some(1),"{}",tool.name); }
            sizes.push((serde_json::to_vec(tool).unwrap().len(),tool.name.as_ref()));
        }
        let control = tools.iter().find(|t| t.name == CONTROL).unwrap();
        let variants = control.input_schema["$defs"]["Command"]["oneOf"].as_array().unwrap();
        let tags: Vec<_> = variants.iter().map(|v| { let t = &v["properties"]["command"]; t["const"].as_str().or_else(|| t["enum"][0].as_str()).unwrap() }).collect();
        assert!(tags.contains(&"sequence") && !tags.contains(&"markups"));
        assert!(control.input_schema["$defs"].get("Placement").is_none());
        let markups = tools.iter().find(|t| t.name == "kinetic_markups").unwrap();
        let patch = &markups.input_schema["$defs"]["SettingsPatch"]["properties"];
        assert!(patch["style"]["properties"]["width_unit"]["enum"].as_array().unwrap().contains(&serde_json::json!("ScreenPixels")));
        assert!(patch["text"]["properties"]["align"]["enum"].as_array().unwrap().contains(&serde_json::json!("Centre")));
        assert!(patch["style"].get("required").is_none());
        sizes.sort_unstable_by(|a,b| b.cmp(a));
        println!("Discovery: {} tools, {bytes} JSON bytes; largest: {:?}",tools.len(),&sizes[..3]);
    }

    fn pending() -> Response {
        Response {
            state: State {
                instance: "test".into(), document: None, path: None, pages: 1, current_page: 1,
                zoom: 1.0, scroll: [0.0; 2], viewport: [0.0; 2], findings_enabled: false, dirty: false, busy: false,
                view_ready: false, palette_open: false, active_tool: None, active_layer: None,
                selected: vec![], search_query: String::new(), search_complete: true, can_undo: false, can_redo: false,
            },
            data: None,
            operation: Some(Operation { id: 42, status: OperationStatus::Pending, error: None }),
            image_png: None,
        }
    }

    #[test]
    fn render_wait_deadline_preserves_poll_id_and_cancellation_stops_waiting() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        runtime.block_on(async {
            let access = CancellationToken::new();
            let result = handler.wait_operation(pending(), Instant::now() + Duration::from_millis(5), &access).await.unwrap();
            let operation = result.operation.unwrap();
            assert_eq!((operation.id, operation.status), (42, OperationStatus::Pending));
            assert!(result.image_png.is_none() && inbox.next().is_none());
            access.cancel();
            let error = handler.wait_operation(pending(), Instant::now() + Duration::from_secs(25), &access).await.unwrap_err();
            assert_eq!(error.code, control::ErrorCode::Cancelled);
        });
    }
}
