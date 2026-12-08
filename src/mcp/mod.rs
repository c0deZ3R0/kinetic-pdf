//! MCP handler - exposes the control contract as MCP tools.
//!
//! An adapter to `control`, not an owner of application state: lists the
//! inspect/control tools with the generated request schema and forwards calls
//! through the bounded control queue.
//!
//! PATH: src/mcp/mod.rs
//! CONSUMED BY: src/mcp/server.rs (HTTP transport), src/app (enables per window)
mod server;
use crate::control;
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler};
pub use server::Server;
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
struct Handler {
    client: control::Client,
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
        let control = Tool::new("kinetic_control", "Control this Kinetic PDF window. Pages are one-based displayed sheets. Coordinates are PDF points (unrotated user space, bottom-left origin, crop offsets included). Text line/word bounds from read_text and quads from search_results lie on the visible page and can be passed unchanged to add_highlight; items marked off_page have none. Annotation bounds are extents, not highlight quads. Long reads are paged: follow next_offset with the same arguments. Supply the target returned by inspect to guard against a changed document. Inspect after errors before retrying writes.", Arc::new(serde_json::from_value(schema).map_err(|e| ErrorData::internal_error(e.to_string(), None))?));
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
        let result = match self.client.submit(command, Duration::from_secs(30)) {
            Ok(ticket) => {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                loop {
                    if let Some(result) = ticket.try_result() {
                        break result;
                    }
                    tokio::select! {
                        _ = context.ct.cancelled() => break Err(control::Error::new(control::ErrorCode::Cancelled, "Request cancelled; inspect before retrying an operation that may have started")),
                        _ = tokio::time::sleep_until(deadline) => break Err(control::Error::new(control::ErrorCode::Timeout, "App did not answer; queued work is cancelled. Inspect before retrying")),
                        _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                    }
                }
            }
            Err(error) => Err(error),
        };
        let (value, is_error) = match result {
            Ok(response) => (
                serde_json::to_value(response)
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?,
                false,
            ),
            Err(error) => (serde_json::json!({"error":error}), true),
        };
        let response = if is_error {
            CallToolResult::structured_error(value)
        } else {
            CallToolResult::structured(value)
        };
        Ok(response.into())
    }
}
