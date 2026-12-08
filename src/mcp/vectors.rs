//! MCP tool for the vectors area: `kinetic_read_vectors`, read only.
//!
//! Maps its arguments onto `control::Command::Vectors` and returns
//! `{target, dirty, data}` as the other area tools do. A page's vectors are read
//! in the background the first time they're asked for; while the app answers
//! `busy`, the tool asks again for up to 25 seconds rather than handing the
//! wait to the client.
//!
//! PATH: src/mcp/vectors.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::vectors::Request as Vectors;
use control::{DocumentTarget, ErrorCode};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const READ: &str = "kinetic_read_vectors";

/// How long a call waits for a page's vectors to be read.
const WAIT: Duration = Duration::from_secs(25);
/// How often it asks again meanwhile.
const RETRY: Duration = Duration::from_millis(50);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Call {
    /// The document target from the latest inspect or reply. Optional; when given,
    /// a changed document is refused rather than read.
    target: Option<DocumentTarget>,
    request: Vectors,
}

pub(super) fn tools() -> Vec<Tool> {
    let schema = serde_json::from_value(schemars::schema_for!(Call).to_value()).expect("object schema");
    let mut read = Tool::new(
        READ,
        "Read the filled and stroked shapes a sheet's own drawing paints (not text, images or annotations), in unrotated PDF points. summary groups them by fill or stroke colour and opacity with counts, total area (pt², and m² where the sheet has a scale), bounds and sample ids: start there to find a colour. list gives each shape's id, colours, bounds, area or length and drawing order, filtered by region, colour, paint or size; exclude legend swatches by rectangle. outlines returns clean simple polygons for chosen ids with areas before and after; options take away fills painted on top (subtract_above) or beneath (subtract_below, by colour), or merge shapes (union). Does not change the PDF.",
        Arc::new(schema),
    );
    read.annotations = Some(ToolAnnotations::new().read_only(true));
    vec![read]
}

pub(super) fn owns(name: &str) -> bool {
    name == READ
}

impl Handler {
    pub(super) async fn vectors_tool(&self, _name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let call: Call = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let deadline = Instant::now() + WAIT;
        let command = control::Command::Vectors { request: call.request };
        let result = loop {
            let request = control::Request { command: command.clone(), target: call.target.clone() };
            match self.submit(request, deadline, cancel).await {
                Err(e) if e.code == ErrorCode::Busy && Instant::now() + RETRY < deadline => {
                    tokio::select! {
                        _ = cancel.cancelled() => break Err(cancelled()),
                        _ = tokio::time::sleep(RETRY) => {}
                    }
                }
                other => break other,
            }
        };
        let response = match result {
            Ok(r) => CallToolResult::structured(json!({"target": r.state.document, "dirty": r.state.dirty, "data": r.data})),
            Err(e) => CallToolResult::structured_error(json!({"error": e})),
        };
        Ok(response.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_is_read_only_and_parses_strictly() {
        let [read]: [Tool; 1] = tools().try_into().ok().unwrap();
        assert_eq!(read.annotations.as_ref().and_then(|a| a.read_only_hint), Some(true));
        assert!(owns(READ) && !owns("kinetic_markups"));
        let call = json!({"request": {"operation": "summary", "page": 1, "filter": {"paint": "fills"}}});
        assert!(serde_json::from_value::<Call>(call).is_ok());
        let typo = json!({"request": {"operation": "list", "page": 1, "filtre": {}}});
        assert!(serde_json::from_value::<Call>(typo).is_err());
    }

    #[test]
    fn busy_is_retried_until_the_page_is_read() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        let answers = std::thread::spawn(move || {
            // Busy twice, then an answer: any other outcome ends the wait.
            let reply = |busy: bool| {
                let code = if busy { ErrorCode::Busy } else { ErrorCode::NotFound };
                Err(control::Error::new(code, "answer"))
            };
            for busy in [true, true, false] {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let ticket = loop {
                    if let Some(ticket) = inbox.next() {
                        break ticket;
                    }
                    assert!(std::time::Instant::now() < deadline, "the tool stopped asking");
                    std::thread::sleep(Duration::from_millis(5));
                };
                ticket.finish(reply(busy));
            }
        });
        let args = json!({"request": {"operation": "list", "page": 1}});
        let Value::Object(args) = args else { unreachable!() };
        let result = runtime.block_on(handler.vectors_tool(READ, args, &CancellationToken::new())).unwrap();
        answers.join().unwrap();
        let value = format!("{result:?}");
        assert!(value.contains("not_found"), "the answer after the waits: {value}");
    }
}
