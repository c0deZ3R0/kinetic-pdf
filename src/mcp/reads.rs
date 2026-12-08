//! Task reads - `kinetic_read_page` and `kinetic_search` in one call each.
//!
//! Each starts the read (`read_text`, or `find` then `search_results`), waits up
//! to 25 seconds for text the worker is still extracting, and returns the data
//! with the target it was read against. Paging continues with `offset` and that
//! target. Hides worker polling, never document changes; every read still goes
//! through the UI queue.
//!
//! PATH: src/mcp/reads.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::{Command, DocumentTarget, Error, ErrorCode, PdfRect, TextDetail};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const PAGE: &str = "kinetic_read_page";
pub(super) const SEARCH: &str = "kinetic_search";

/// How long a read waits for text to be extracted.
const WAIT: Duration = Duration::from_secs(25);
/// Default page sizes, smaller than the control command's to keep replies short.
const DEFAULT_CHARACTERS: u32 = 4000;
const DEFAULT_LINES: u32 = 50;
const DEFAULT_MATCHES: u32 = 20;
/// Longest query, in bytes, and most matches per reply.
const MAX_QUERY: usize = 4096;
const MAX_MATCHES: u32 = 1000;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Page {
    /// One-based displayed sheet.
    page: u32,
    /// Plain text by default; request lines or words when you need positions.
    #[serde(default)]
    detail: TextDetail,
    /// Optional rectangle in unrotated PDF points, bottom-left origin.
    region: Option<PdfRect>,
    /// Continue at the previous result's next_offset with the same target and options.
    #[serde(default)]
    offset: u32,
    /// Characters for text (default 4,000, max 100,000), lines otherwise (default 50, max 1,000).
    limit: Option<u32>,
    target: Option<DocumentTarget>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    /// Text to find across the open PDF, up to 4,096 bytes. Updates the window's Find query.
    query: String,
    /// Continue the same search without rescanning. Supply the returned target.
    #[serde(default)]
    offset: u32,
    /// Maximum matches to return: 1 to 1,000, default 20.
    limit: Option<u32>,
    target: Option<DocumentTarget>,
}

/// One task read: what starts it, what fetches its data once text has loaded,
/// and what it must still match.
struct Read {
    start: Command,
    fetch: Command,
    target: Option<DocumentTarget>,
    offset: u32,
    query: Option<String>,
}

fn schema(value: Value) -> Arc<JsonObject> {
    Arc::new(serde_json::from_value(value).expect("object schema"))
}

pub(super) fn tools() -> [Tool; 2] {
    let page_description = "Read a known sheet or region. Use lines or words for highlight-ready bounds. Returns text and a document target; no initial inspect needed.";
    let mut page = Tool::new(PAGE, page_description, schema(schemars::schema_for!(Page).to_value()));
    page.annotations = Some(ToolAnnotations::new().read_only(true));
    let search_description = "Find a label or phrase across sheets. Returns page numbers, snippets and highlight-ready quads. Changes the Find query, not the PDF. No initial inspect needed.";
    let search = Tool::new(SEARCH, search_description, schema(schemars::schema_for!(Search).to_value()));
    [page, search]
}

fn page_read(p: Page) -> Read {
    let default = if p.detail == TextDetail::Text { DEFAULT_CHARACTERS } else { DEFAULT_LINES };
    let read = Command::ReadText { page: p.page, detail: p.detail, region: p.region, offset: p.offset, limit: Some(p.limit.unwrap_or(default)) };
    Read { start: read.clone(), fetch: read, target: p.target, offset: p.offset, query: None }
}

fn search_read(s: Search) -> Result<Read, Error> {
    let limit_ok = s.limit.is_none_or(|n| (1..=MAX_MATCHES).contains(&n));
    if s.query.trim().is_empty() || s.query.len() > MAX_QUERY || !limit_ok {
        return Err(Error::new(ErrorCode::InvalidParameters, "Supply a nonblank query (max 4096 bytes) and a limit from 1 to 1000"));
    }
    let results = Command::SearchResults { offset: s.offset, limit: Some(s.limit.unwrap_or(DEFAULT_MATCHES)) };
    // Later pages read the running search rather than starting it again.
    let start = if s.offset == 0 { Command::Find { query: s.query.clone() } } else { results.clone() };
    Ok(Read { start, fetch: results, target: s.target, offset: s.offset, query: Some(s.query) })
}

impl Handler {
    pub(super) async fn task_read(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(args);
        let parse_error = |e: serde_json::Error| ErrorData::invalid_params(e.to_string(), None);
        let read = if name == PAGE {
            Ok(page_read(serde_json::from_value(args).map_err(parse_error)?))
        } else {
            search_read(serde_json::from_value(args).map_err(parse_error)?)
        };
        let result = match read {
            Ok(read) => self.run_read(read, cancel).await,
            Err(error) => Err(error),
        };
        let result = match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(json!({"error": error})),
        };
        Ok(result.into())
    }

    async fn run_read(&self, read: Read, cancel: &CancellationToken) -> Result<Value, Error> {
        if read.offset != 0 && read.target.is_none() {
            return Err(Error::new(ErrorCode::InvalidParameters, "Supply the document target returned with the first page of results"));
        }
        let deadline = Instant::now() + WAIT;
        let mut response = self.submit(control::Request { command: read.start, target: read.target }, deadline, cancel).await?;
        let captured = response.state.document.clone().ok_or_else(|| Error::new(ErrorCode::Unavailable, "No open document"))?;
        if response.operation.is_some() {
            response = self.wait_operation(response, deadline, cancel).await?;
            let pending = response.operation.as_ref().is_some_and(|op| op.status == control::OperationStatus::Pending);
            if pending || Instant::now() >= deadline {
                let next = "Use kinetic_control poll_operation with this id; when complete, fetch the results with kinetic_control and this target.";
                return Ok(json!({"target": captured, "operation": response.operation, "next": next, "fetch": read.fetch, "expected_query": read.query}));
            }
            response = self.submit(control::Request { command: read.fetch, target: Some(captured.clone()) }, deadline, cancel).await?;
        }
        let changed = read.query.as_ref().is_some_and(|query| *query != response.state.search_query || !response.state.search_complete);
        if changed {
            return Err(Error::new(ErrorCode::Cancelled, "The window's search changed or restarted. Start a new search."));
        }
        let data = response.data.ok_or_else(|| Error::new(ErrorCode::Busy, "Page data is not ready. Retry with the same target."))?;
        Ok(json!({"target": captured, "data": data}))
    }
}
