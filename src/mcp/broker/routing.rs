//! Static MCP schemas and one-time window selection for a whole tool invocation.
//!
//! PATH: src/mcp/broker/routing.rs
//! CONSUMED BY: authenticated HTTP server; never selects on focus or file path
use super::{Op, Owner, Payload};
use crate::mcp::*;
use serde_json::{json, Value};
const LIST: &str = "kinetic_list_windows";
#[derive(Clone)]
pub(in crate::mcp) struct RouterHandler {
    pub owner: Arc<Owner>,
}

pub(in crate::mcp) fn add_window_tools(tools: &mut Vec<Tool>) {
    for tool in tools.iter_mut() {
        let schema = Arc::make_mut(&mut tool.input_schema);
        let properties = schema.entry("properties").or_insert_with(|| json!({}));
        properties["window_id"] = json!({"type":"string","maxLength":128,"description":"Enabled window ID. Required when several windows are enabled; never inferred from focus."});
    }
    let schema = json!({"type":"object","additionalProperties":false,"properties":{
        "offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":64,"default":16}}});
    let mut list = Tool::new(LIST,"List enabled Kinetic windows, ordered by ID. Up to 64 windows; default 16 per page. Pass the chosen window_id to other tools.",object_schema(schema));
    list.annotations = Some(ToolAnnotations::new().read_only(true));
    tools.push(list);
}
impl ServerHandler for RouterHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(instructions())
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult { tools: all_tools(), ..Default::default() })
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let epoch = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.extensions.get::<server::Admission>())
            .ok_or_else(|| ErrorData::invalid_request("Missing broker admission", None))?
            .0;
        let mut args = request.arguments.unwrap_or_default();
        if request.name.as_ref() == LIST {
            return self.list(epoch, args, &context.ct).await;
        }
        let id = args
            .remove("window_id")
            .map(|v| match v {
                Value::String(s) if !s.is_empty() && s.len() <= 128 => Ok(s),
                _ => Err(ErrorData::invalid_params("window_id must be a nonempty ID from kinetic_list_windows", None)),
            })
            .transpose()?;
        let target = args.get("target").and_then(|t| t.get("instance")).and_then(Value::as_str).map(str::to_owned);
        let op = Op::Tool { name: request.name.to_string(), args };
        match self.owner.run(epoch, id.as_deref(), target.as_deref(), op, &context.ct).await {
            Ok((id, Payload::Tool(mut result))) => {
                if let Some(data) = &mut result.structured_content {
                    data["window_id"] = json!(id);
                    if let Some(block @ ContentBlock::Text(_)) = result.content.first_mut() {
                        *block = ContentBlock::text(data.to_string());
                    }
                }
                Ok(result.into())
            }
            Ok((_, Payload::ProtocolError(error))) => Err(error),
            Ok(_) => Err(ErrorData::internal_error("Unexpected window reply", None)),
            Err(e) => {
                let mut data = json!({"error":e});
                if e.code == control::ErrorCode::InvalidParameters && id.is_none() {
                    data["window_ids"] = json!(self.owner.ids(epoch).unwrap_or_default());
                }
                Ok(CallToolResult::structured_error(data).into())
            }
        }
    }
}
impl RouterHandler {
    async fn list(&self, epoch: u64, args: JsonObject, ct: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Page {
            #[serde(default)]
            offset: usize,
            limit: Option<usize>,
        }
        let page: Page =
            serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let limit = page.limit.unwrap_or(16);
        if !(1..=64).contains(&limit) {
            return Err(ErrorData::invalid_params("limit must be 1–64", None));
        }
        let ids = self.owner.ids(epoch).map_err(|e| ErrorData::invalid_request(e.message, None))?;
        let mut windows = Vec::new();
        for chunk in ids.iter().skip(page.offset).take(limit).collect::<Vec<_>>().chunks(4) {
            let mut work = tokio::task::JoinSet::new();
            for &id in chunk {
                let owner = self.owner.clone();
                let id = id.clone();
                let ct = ct.clone();
                work.spawn(async move {
                    let r = owner.run(epoch, Some(&id), None, Op::Inspect, &ct).await;
                    match r {
                        Ok((_, Payload::Row(row))) => Some(row),
                        _ => None,
                    }
                });
            }
            while let Some(row) = work.join_next().await {
                let Some(row) = row.map_err(|_| ErrorData::internal_error("Window read failed", None))? else {
                    return Ok(CallToolResult::structured_error(
                        json!({"error":{"code":"busy","message":"Could not confirm window access; list again"}}),
                    )
                    .into());
                };
                windows.push(row);
            }
        }
        let current = self.owner.ids(epoch).map_err(|e| ErrorData::invalid_request(e.message, None))?;
        if ids != current {
            return Ok(CallToolResult::structured_error(
                json!({"error":{"code":"busy","message":"Enabled windows changed; list again"}}),
            )
            .into());
        }
        windows.sort_by(|a, b| a["window_id"].as_str().cmp(&b["window_id"].as_str()));
        let end = page.offset.saturating_add(windows.len());
        Ok(CallToolResult::structured(
            json!({"windows":windows,"total":ids.len(),"next_offset":(end < ids.len()).then_some(end)}),
        )
        .into())
    }
}
