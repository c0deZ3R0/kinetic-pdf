//! The read/write tool pair shared by the MCP area tools (markups, layers,
//! sheets, pins, workspace), and the wait for pages still being read.
//!
//! Each area has a read-only tool and a write tool over one `operation`-tagged
//! request enum: arguments are `{target, request}`, each tool's schema lists only
//! its own operations, and a call for the other tool's operation is refused before
//! it reaches the app. Replies are `{target, dirty, data}` from `Handler::area`.
//! Requests that need a page's vector shapes wait while the app answers `busy`
//! (`Handler::submit_waiting`, also used by the vectors tool) rather than
//! handing the wait to the client.
//!
//! PATH: src/mcp/area.rs
//! CONSUMED BY: src/mcp/{markups,layers,sheets,pins,workspace,vectors}.rs
use super::*;
use control::DocumentTarget;
use rmcp::schemars::{self, JsonSchema};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{Map, Value};

/// How long a call waits for a page's vectors to be read.
const WAIT: Duration = Duration::from_secs(25);
/// How often it asks again meanwhile.
const RETRY: Duration = Duration::from_millis(50);

/// Arguments of every area tool: the target and one area request.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Call<R> {
    /// The document target from the latest inspect or reply. Required for writes
    /// and render-pixel anchors; optional for reads.
    target: Option<DocumentTarget>,
    request: R,
}

/// One area's pair of tools: names, descriptions and the read operations.
pub(super) struct Split {
    pub(super) read: (&'static str, &'static str),
    pub(super) write: (&'static str, &'static str),
    pub(super) reads: &'static [&'static str],
}

/// The `operation` tag of a request.
fn operation_of<R: Serialize>(request: &R) -> String {
    let value = serde_json::to_value(request).unwrap_or_default();
    value.get("operation").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The `operation` a request variant's schema fixes.
fn tag(variant: &Value) -> Option<&str> {
    let tag = variant.pointer("/properties/operation")?;
    tag.get("const").or_else(|| tag.pointer("/enum/0"))?.as_str()
}

/// The `Call<R>` schema with only the operations `keep` accepts.
fn schema<R: JsonSchema>(keep: impl Fn(&str) -> bool) -> Arc<Map<String, Value>> {
    let mut value = schemars::schema_for!(Call<R>).to_value();
    let variants = value.pointer_mut("/$defs/Request/oneOf").and_then(Value::as_array_mut).expect("tagged request schema");
    variants.retain(|variant| tag(variant).is_some_and(&keep));
    Arc::new(serde_json::from_value(value).expect("object schema"))
}

impl Split {
    /// The read-only tool and the write tool for request type `R`.
    pub(super) fn tools<R: JsonSchema>(&self) -> Vec<Tool> {
        let reads = |name: &str| self.reads.contains(&name);
        let mut read = Tool::new(self.read.0, self.read.1, schema::<R>(reads));
        read.annotations = Some(ToolAnnotations::new().read_only(true));
        let write = Tool::new(self.write.0, self.write.1, schema::<R>(|name| !reads(name)));
        vec![read, write]
    }

    pub(super) fn owns(&self, name: &str) -> bool {
        name == self.read.0 || name == self.write.0
    }

    /// Parses a call, checks it came to the right tool, and returns the request
    /// with its target.
    fn parse<R: DeserializeOwned + Serialize>(&self, name: &str, args: Map<String, Value>) -> Result<(R, Option<DocumentTarget>), ErrorData> {
        let call: Call<R> = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let operation = operation_of(&call.request);
        let readable = self.reads.contains(&operation.as_str());
        if readable != (name == self.read.0) {
            let other = if readable { self.read.0 } else { self.write.0 };
            return Err(ErrorData::invalid_params(format!("Use {other} for the {operation} operation"), None));
        }
        Ok((call.request, call.target))
    }
}

impl Handler {
    /// Submits `request`, asking again while the app answers `busy`, for up to
    /// 25 seconds. Only for requests that wait on background reads: a `busy`
    /// answer means nothing was done, so asking again is safe.
    pub(super) async fn submit_waiting(&self, request: control::Request, cancel: &CancellationToken) -> control::Result {
        let deadline = Instant::now() + WAIT;
        loop {
            match self.submit(request.clone(), deadline, cancel).await {
                Err(e) if e.code == control::ErrorCode::Busy && Instant::now() + RETRY < deadline => {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(cancelled()),
                        _ = tokio::time::sleep(RETRY) => {}
                    }
                }
                other => return other,
            }
        }
    }

    /// Runs a call to one of `split`'s tools as the area command `command` makes.
    pub(super) async fn area_tool<R: DeserializeOwned + Serialize>(
        &self,
        split: &Split,
        name: &str,
        args: Map<String, Value>,
        cancel: &CancellationToken,
        command: impl FnOnce(R) -> control::Command,
    ) -> Result<CallToolResponse, ErrorData> {
        let (request, target) = split.parse(name, args)?;
        Ok(self.area(command(request), target, cancel).await)
    }

    /// As `area_tool`, waiting while the app reads what `waits` says the
    /// request needs.
    pub(super) async fn area_tool_waiting<R: DeserializeOwned + Serialize>(
        &self,
        split: &Split,
        name: &str,
        args: Map<String, Value>,
        cancel: &CancellationToken,
        waits: impl FnOnce(&R) -> bool,
        command: impl FnOnce(R) -> control::Command,
    ) -> Result<CallToolResponse, ErrorData> {
        let (request, target) = split.parse(name, args)?;
        if !waits(&request) {
            return Ok(self.area(command(request), target, cancel).await);
        }
        let request = control::Request { command: command(request), target };
        Ok(area_reply(self.submit_waiting(request, cancel).await))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The operations a tool's schema offers.
    pub(in crate::mcp) fn operations(tool: &Tool) -> Vec<String> {
        let value = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        let variants = value.pointer("/$defs/Request/oneOf").unwrap().as_array().unwrap();
        variants.iter().filter_map(|v| tag(v).map(str::to_owned)).collect()
    }

    /// Asserts that `split`'s read tool refuses the write call `write` and that
    /// nothing reaches the app.
    pub(in crate::mcp) fn refuses_write_on_read_tool<R: DeserializeOwned + Serialize>(split: &Split, write: Value) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let Value::Object(args) = write else { panic!("arguments must be an object") };
        let handler = Handler { client };
        let cancel = CancellationToken::new();
        let call = handler.area_tool(split, split.read.0, args, &cancel, |_: R| control::Command::Inspect);
        assert!(runtime.block_on(call).is_err(), "the read tool must refuse a write");
        assert!(inbox.next().is_none(), "a refused call never reaches the app");
    }

    #[test]
    fn calls_parse_strictly() {
        let call = serde_json::json!({"request": {"operation": "list", "page": 1}});
        assert!(serde_json::from_value::<Call<control::markups::Request>>(call).is_ok());
        let typo = serde_json::json!({"request": {"operation": "list"}, "targte": null});
        assert!(serde_json::from_value::<Call<control::markups::Request>>(typo).is_err());
    }
}
