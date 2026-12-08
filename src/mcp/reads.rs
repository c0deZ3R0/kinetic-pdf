//! Task-oriented MCP reads. Hide worker polling, not document changes.
//!
//! PATH: src/mcp/reads.rs
//! CONSUMED BY: MCP tool discovery and dispatch. All reads still go through the UI queue.

use super::*;
use control::{Command, DocumentTarget, Error, ErrorCode, PdfRect, TextDetail};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const PAGE: &str = "kinetic_read_page";
pub(super) const SEARCH: &str = "kinetic_search";

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Page {
    /// One-based displayed sheet.
    page: u32,
    /// Plain text by default; request lines or words when you need positions.
    #[serde(default)] detail: TextDetail,
    /// Optional rectangle in unrotated PDF points, bottom-left origin.
    region: Option<PdfRect>,
    /// Continue at the previous result's next_offset with the same target and options.
    #[serde(default)] offset: u32,
    /// Characters for text, lines otherwise. Defaults to 4000 characters or 50 lines.
    limit: Option<u32>,
    target: Option<DocumentTarget>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    /// Text to find across the open PDF. Updates the window's Find query.
    query: String,
    /// Continue the same search without rescanning. Supply the returned target.
    #[serde(default)] offset: u32,
    /// Maximum matches to return; defaults to 20.
    limit: Option<u32>,
    target: Option<DocumentTarget>,
}

pub(super) fn tools() -> [Tool; 2] {
    let schema = |v: Value| Arc::new(serde_json::from_value(v).expect("object schema"));
    let mut page = Tool::new(PAGE, "Read a known sheet or region. Use lines or words for highlight-ready bounds. Returns text and a document target; no initial inspect needed.", schema(schemars::schema_for!(Page).to_value()));
    page.annotations = Some(ToolAnnotations::new().read_only(true));
    let search = Tool::new(SEARCH, "Find a label or phrase across sheets. Returns page numbers, snippets and highlight-ready quads. Changes the Find query, not the PDF. No initial inspect needed.", schema(schemars::schema_for!(Search).to_value()));
    [page, search]
}

impl Handler {
    pub(super) async fn task_read(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse,ErrorData> {
        let parse_error = |e: serde_json::Error| ErrorData::invalid_params(e.to_string(), None);
        let (start, fetch, target, offset, query) = if name == PAGE {
            let p: Page = serde_json::from_value(Value::Object(args)).map_err(parse_error)?;
            let cmd = Command::ReadText { page:p.page, detail:p.detail, region:p.region, offset:p.offset, limit:p.limit.or(Some(if p.detail == TextDetail::Text { 4000 } else { 50 })) };
            (cmd.clone(), cmd, p.target, p.offset, None)
        } else {
            let s: Search = serde_json::from_value(Value::Object(args)).map_err(parse_error)?;
            if s.query.trim().is_empty() || s.query.len()>4096 || s.limit.is_some_and(|n| !(1..=1000).contains(&n)) {
                return Ok(CallToolResult::structured_error(json!({"error":{"code":"invalid_parameters","message":"Supply a nonblank query (max 4096 bytes) and a limit from 1 to 1000"}})).into());
            }
            let results = Command::SearchResults { offset:s.offset, limit:s.limit.or(Some(20)) };
            let start = if s.offset==0 { Command::Find {query:s.query.clone()} } else { results.clone() };
            (start, results, s.target, s.offset, Some(s.query))
        };
        let result = async {
            if offset != 0 && target.is_none() { return Err(Error::new(ErrorCode::InvalidParameters,"Supply the document target returned with the first page of results")); }
            let deadline = Instant::now()+Duration::from_secs(25);
            let mut r = self.submit(control::Request {command:start,target},deadline,cancel).await?;
            let captured = r.state.document.clone().ok_or_else(|| Error::new(ErrorCode::Unavailable,"No open document"))?;
            if r.operation.is_some() {
                r = self.wait_operation(r,deadline,cancel).await?;
                if r.operation.as_ref().is_some_and(|o| o.status == control::OperationStatus::Pending) || Instant::now() >= deadline {
                    return Ok(json!({"target":captured,"operation":r.operation,"next":"Use kinetic_control poll_operation with this id; when complete, fetch the results with kinetic_control and this target.","fetch":fetch,"expected_query":query}));
                }
                r = self.submit(control::Request {command:fetch,target:Some(captured.clone())}, deadline,cancel).await?;
            }
            if query.as_ref().is_some_and(|q| q != &r.state.search_query || !r.state.search_complete) {
                return Err(Error::new(ErrorCode::Cancelled,"The window's search changed or restarted. Start a new search."));
            }
            let data = r.data.ok_or_else(|| Error::new(ErrorCode::Busy,"Page data is not ready. Retry with the same target."))?;
            Ok(json!({"target":captured,"data":data}))
        }.await;
        Ok(match result { Ok(v) => CallToolResult::structured(v), Err(e) => CallToolResult::structured_error(json!({"error":e})) }.into())
    }
}
