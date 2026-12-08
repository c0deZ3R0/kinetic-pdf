//! MCP handler - exposes the control contract as MCP tools.
//!
//! An adapter to `control`, not an owner of application state: lists the
//! task-oriented tools and the general control schema, and forwards calls
//! through the bounded control queue. Render calls briefly poll for a PNG
//! attachment without blocking the UI or including image bytes in metadata.
//! Area tools share `area` (read/write pair, `{target, dirty, data}` replies).
//!
//! PATH: src/mcp/mod.rs
//! CONSUMED BY: src/mcp/server.rs (HTTP transport), src/app (enables per window)
mod server;
mod findings;
mod reads;
mod region;
mod presets;
mod area;
mod layers;
mod markups;
mod content;
mod pins;
mod workspace;
mod sheets;
mod vectors;
use base64::{Engine, prelude::BASE64_STANDARD};
use crate::control;
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler};
pub use server::Server;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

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

#[derive(Clone)]
struct Handler {
    client: control::Client,
}

impl Handler {
    /// Shared by the area tool modules (markups, vectors, ...): run one command and return
    /// a compact `{target, dirty, data}` result, or `{error}` flagged as a tool error.
    /// The full window state is left to `kinetic_inspect` to keep replies small.
    pub(super) async fn area(&self, command: control::Command, target: Option<control::DocumentTarget>, cancel: &CancellationToken) -> CallToolResponse {
        let deadline = Instant::now() + Duration::from_secs(30);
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

    async fn submit(&self, request: control::Request, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        let timeout = || control::Error::new(control::ErrorCode::Timeout, "App did not answer; queued work is cancelled. Inspect before retrying");
        let remaining = deadline.saturating_duration_since(Instant::now());
        if cancel.is_cancelled() { return Err(cancelled()); }
        if remaining.is_zero() { return Err(timeout()); }
        let ticket = self.client.submit(request, remaining)?;
        loop {
            if cancel.is_cancelled() { return Err(cancelled()); }
            if let Some(result) = ticket.try_result() { return result; }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep_until(deadline) => return Err(timeout()),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }
    }

    async fn wait_operation(&self, mut response: control::Response, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        loop {
            let Some(op) = &response.operation else {
                return Err(control::Error::new(control::ErrorCode::Failed, "Missing operation"));
            };
            match op.status {
                control::OperationStatus::Complete => return Ok(response),
                control::OperationStatus::Failed => return Err(op.error.clone().unwrap_or_else(|| control::Error::new(control::ErrorCode::Failed, "Operation failed"))),
                control::OperationStatus::Pending => {}
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep_until(deadline) => return Ok(response),
                _ = tokio::time::sleep(Duration::from_millis(75)) => {},
            }
            let poll = control::Request { command: control::Command::PollOperation { id: op.id }, target: None };
            match self.submit(poll, deadline, cancel).await {
                Ok(next) => response = next,
                Err(e) if matches!(e.code, control::ErrorCode::Timeout | control::ErrorCode::QueueFull) && !cancel.is_cancelled() => return Ok(response),
                Err(e) => return Err(e),
            }
        }
    }
}

fn cancelled() -> control::Error {
    control::Error::new(control::ErrorCode::Cancelled, "Request cancelled; inspect before retrying an operation that may have started")
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(format!("Use kinetic_search for a phrase across sheets, kinetic_read_page for a known sheet. For visual tasks use kinetic_inspect_region to get the image, text and annotations together. Reuse the returned target for edits; apply reviewed highlights across sheets in one add_highlights command. For takeoff from a drawing's coloured fills use kinetic_read_vectors (summary to find the colour, list to pick shapes, outlines for clean polygons). For many shapes use kinetic_markups (place, edit, reshape, delete) and read results with kinetic_read_markups; preview_markup is for one shape the user should see first. Use kinetic_layers to organise layers, kinetic_sheets to list, label or rearrange sheets (with its own undo) and kinetic_pins for named points; each has a read-only kinetic_read_ tool. For custom Kinetic tools: save_preset → preview_markup → commit_markup. Skip save for an existing preset; select_preset_for_user is only for manual drawing. {} Use kinetic_pins remember only for findings the user asks to keep in the PDF. Never save automatically.", findings::INSTRUCTIONS))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = rmcp::schemars::schema_for!(control::Request).to_value();
        let mut inspect = Tool::new("kinetic_inspect", "Inspect the connected Kinetic PDF window and get the document target for subsequent commands.", Arc::new(serde_json::from_value(serde_json::json!({"type":"object","properties":{},"additionalProperties":false})).unwrap()));
        inspect.annotations = Some(ToolAnnotations::new().read_only(true));
        let control = Tool::new("kinetic_control", "Render a page or crop, navigate, edit, or manage the open PDF. Pages are one-based; coordinates are unrotated PDF points (bottom-left). Writes require the latest document target. Use add_highlights with quads from kinetic_search or text bounds from kinetic_read_page.", Arc::new(serde_json::from_value(schema).map_err(|e| ErrorData::internal_error(e.to_string(), None))?));
        Ok(ListToolsResult {
            tools: reads::tools().into_iter().chain([region::tool(), inspect, control, findings::tool()]).chain(presets::tools()).chain(markups::tools()).chain(vectors::tools()).chain(layers::tools()).chain(sheets::tools()).chain(pins::tools()).chain(content::tools()).chain(workspace::tools()).collect(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        if matches!(request.name.as_ref(), presets::SAVE | presets::SELECT | presets::PREVIEW | presets::COMMIT) { return self.preset_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if request.name.as_ref() == region::NAME { return self.inspect_region(arguments, &context.ct).await; }
        if matches!(request.name.as_ref(), reads::PAGE | reads::SEARCH) { return self.task_read(request.name.as_ref(), arguments, &context.ct).await; }
        if markups::owns(request.name.as_ref()) { return self.markups_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if layers::owns(request.name.as_ref()) { return self.layers_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if sheets::owns(request.name.as_ref()) { return self.sheets_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if content::owns(request.name.as_ref()) { return self.content_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if workspace::owns(request.name.as_ref()) { return self.workspace_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if pins::owns(request.name.as_ref()) { return self.pins_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if vectors::owns(request.name.as_ref()) { return self.vectors_tool(request.name.as_ref(), arguments, &context.ct).await; }
        if request.name.as_ref() == "kinetic_findings" { return self.findings(arguments, &context.ct).await; }
        let command = match request.name.as_ref() {
            "kinetic_inspect" => {
                if !arguments.is_empty() {
                    return Err(ErrorData::invalid_params(
                        "Inspect takes no arguments",
                        None,
                    ));
                }
                control::Request {
                    command: control::Command::Inspect,
                    target: None,
                }
            }
            "kinetic_control" => serde_json::from_value(serde_json::Value::Object(arguments))
                .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?,
            _ => return Err(ErrorData::invalid_params("Unknown tool", None)),
        };
        let render = matches!(command.command, control::Command::RenderPage { .. });
        let deadline = Instant::now() + Duration::from_secs(if render { 25 } else { 30 });
        let result = match self.submit(command, deadline, &context.ct).await {
            Ok(response) if render => self.wait_operation(response, deadline, &context.ct).await,
            other => other,
        };
        let result = match result {
            Ok(mut response) => {
                let png = response.image_png.take();
                let metadata = serde_json::to_value(response).map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                let mut result = CallToolResult::structured(metadata);
                if let Some(png) = png {
                    result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png), "image/png"));
                }
                result
            }
            Err(error) => CallToolResult::structured_error(serde_json::json!({"error":error})),
        };
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Operation, OperationStatus, Response, State};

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
