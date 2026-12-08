//! MCP handler - exposes the control contract as MCP tools.
//!
//! An adapter to `control`, not an owner of application state: lists the
//! inspect/control tools with the generated request schema and forwards calls
//! through the bounded control queue. Render calls briefly poll for a PNG
//! attachment without blocking the UI or including image bytes in metadata.
//!
//! PATH: src/mcp/mod.rs
//! CONSUMED BY: src/mcp/server.rs (HTTP transport), src/app (enables per window)
mod server;
use base64::{Engine, prelude::BASE64_STANDARD};
use crate::control;
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler};
pub use server::Server;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Handler {
    client: control::Client,
}

impl Handler {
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

    async fn finish_render(&self, mut response: control::Response, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        loop {
            let Some(op) = &response.operation else {
                return Err(control::Error::new(control::ErrorCode::Failed, "Render did not return an operation"));
            };
            match op.status {
                control::OperationStatus::Complete => return Ok(response),
                control::OperationStatus::Failed => return Err(op.error.clone().unwrap_or_else(|| control::Error::new(control::ErrorCode::Failed, "Render failed"))),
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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = rmcp::schemars::schema_for!(control::Request).to_value();
        let mut inspect = Tool::new("kinetic_inspect", "Inspect the connected Kinetic PDF window and get the document target for subsequent commands.", Arc::new(serde_json::from_value(serde_json::json!({"type":"object","properties":{},"additionalProperties":false})).unwrap()));
        inspect.annotations = Some(ToolAnnotations::new().read_only(true));
        let control = Tool::new("kinetic_control", "Control this Kinetic PDF window. Pages are one-based displayed sheets. Coordinates are PDF points (unrotated user space, bottom-left origin, crop offsets included). Text line/word bounds from read_text and quads from search_results lie on the visible page and can be passed unchanged to add_highlight; items marked off_page have none. Annotation bounds are extents, not highlight quads. Long reads are paged: follow next_offset with the same arguments. Use render_page for a page image or cropped detail; if pending, poll_operation returns its PNG and pixel transforms. Supply the target returned by inspect to guard against a changed document. Inspect after errors before retrying writes.", Arc::new(serde_json::from_value(schema).map_err(|e| ErrorData::internal_error(e.to_string(), None))?));
        Ok(ListToolsResult {
            tools: vec![inspect, control],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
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
            Ok(response) if render => self.finish_render(response, deadline, &context.ct).await,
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
                zoom: 1.0, scroll: [0.0; 2], viewport: [0.0; 2], dirty: false, busy: false,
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
            let result = handler.finish_render(pending(), Instant::now() + Duration::from_millis(5), &access).await.unwrap();
            let operation = result.operation.unwrap();
            assert_eq!((operation.id, operation.status), (42, OperationStatus::Pending));
            assert!(result.image_png.is_none() && inbox.next().is_none());
            access.cancel();
            let error = handler.finish_render(pending(), Instant::now() + Duration::from_secs(25), &access).await.unwrap_err();
            assert_eq!(error.code, control::ErrorCode::Cancelled);
        });
    }
}
