//! MCP tools for the markups area: a read-only tool and a write tool.
//!
//! `kinetic_read_markups` lists markups with quantities and reads the Quantities
//! table; `kinetic_markups` places, edits, reshapes, deletes and selects them,
//! previews and commits single shapes, and exports the table as CSV. Both map their
//! arguments onto `control::Command::Markups` and return `{target, dirty, data}`
//! through `Handler::area`. Each tool's schema lists only its own operations.
//!
//! PATH: src/mcp/markups.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::markups::Request as Markups;
use control::DocumentTarget;
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Map, Value};

pub(super) const READ: &str = "kinetic_read_markups";
pub(super) const WRITE: &str = "kinetic_markups";

/// Operations the read tool runs; everything else belongs to the write tool.
const READ_OPERATIONS: [&str; 2] = ["list", "quantities"];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Call {
    /// The document target from the latest inspect or reply. Required for writes
    /// and render-pixel anchors; optional for reads.
    target: Option<DocumentTarget>,
    request: Markups,
}

fn operation_of(request: &Markups) -> &'static str {
    match request {
        Markups::List { .. } => "list",
        Markups::Quantities { .. } => "quantities",
        Markups::Place { .. } => "place",
        Markups::Edit { .. } => "edit",
        Markups::Reshape { .. } => "reshape",
        Markups::Delete { .. } => "delete",
        Markups::Select { .. } => "select",
        Markups::ExportCsv { .. } => "export_csv",
        Markups::Preview { .. } => "preview",
        Markups::Commit { .. } => "commit",
        Markups::Discard => "discard",
    }
}

/// The `Call` schema with only the operations `keep` accepts.
fn schema(keep: impl Fn(&str) -> bool) -> Arc<Map<String, Value>> {
    let mut value = schemars::schema_for!(Call).to_value();
    let variants = value.pointer_mut("/$defs/Request/oneOf").and_then(Value::as_array_mut).expect("tagged request schema");
    variants.retain(|variant| {
        let tag = variant.pointer("/properties/operation");
        let name = tag.and_then(|t| t.get("const").or_else(|| t.pointer("/enum/0"))).and_then(Value::as_str);
        name.is_some_and(&keep)
    });
    Arc::new(serde_json::from_value(value).expect("object schema"))
}

pub(super) fn tools() -> Vec<Tool> {
    let reads = |name: &str| READ_OPERATIONS.contains(&name);
    let mut read = Tool::new(
        READ,
        "Read measurements, drawn shapes and text boxes with quantities (m, m², m³, count, degrees), validity, layer and preset, filtered by page, region, layer, kind, preset or label and paged; optional totals by preset, layer, page or kind. Or read the Quantities table rows. Does not change the PDF. Highlights and imported drawings are in list_annotations.",
        schema(reads),
    );
    read.annotations = Some(ToolAnnotations::new().read_only(true));
    let write = Tool::new(
        WRITE,
        "Place many markups or measurements as one undoable edit (validate_only checks without editing), edit or reshape them by id, delete or select them, preview and commit one shape, or export the Quantities table as CSV. Pass the latest target. Never saves the PDF.",
        schema(|name| !reads(name)),
    );
    vec![read, write]
}

pub(super) fn owns(name: &str) -> bool {
    matches!(name, READ | WRITE)
}

impl Handler {
    pub(super) async fn markups_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let call: Call = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let operation = operation_of(&call.request);
        let readable = READ_OPERATIONS.contains(&operation);
        if readable != (name == READ) {
            let other = if readable { READ } else { WRITE };
            return Err(ErrorData::invalid_params(format!("Use {other} for the {operation} operation"), None));
        }
        Ok(self.area(control::Command::Markups { request: call.request }, call.target, cancel).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operations(tool: &Tool) -> Vec<String> {
        let value = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        let variants = value.pointer("/$defs/Request/oneOf").unwrap().as_array().unwrap();
        variants
            .iter()
            .filter_map(|v| {
                let tag = v.pointer("/properties/operation")?;
                tag.get("const").or_else(|| tag.pointer("/enum/0"))?.as_str().map(str::to_owned)
            })
            .collect()
    }

    #[test]
    fn each_tool_lists_only_its_own_operations() {
        let [read, write]: [Tool; 2] = tools().try_into().ok().unwrap();
        assert_eq!(read.annotations.as_ref().and_then(|a| a.read_only_hint), Some(true));
        assert_eq!(operations(&read), ["list", "quantities"]);
        let writes = operations(&write);
        assert!(writes.contains(&"place".to_owned()) && writes.contains(&"commit".to_owned()));
        assert!(!writes.contains(&"list".to_owned()));
        assert_eq!(writes.len() + 2, 11, "every operation is on exactly one tool");
    }

    #[test]
    fn calls_parse_strictly_and_the_wrong_tool_is_refused() {
        let call = serde_json::json!({"request": {"operation": "list", "page": 1}});
        assert!(serde_json::from_value::<Call>(call).is_ok());
        let typo = serde_json::json!({"request": {"operation": "list"}, "targte": null});
        assert!(serde_json::from_value::<Call>(typo).is_err());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        runtime.block_on(async {
            let cancel = CancellationToken::new();
            let delete = serde_json::json!({"request": {"operation": "delete", "ids": ["1"]}});
            let Value::Object(args) = delete else { unreachable!() };
            assert!(handler.markups_tool(READ, args, &cancel).await.is_err());
        });
        assert!(inbox.next().is_none(), "a refused call never reaches the app");
    }
}
