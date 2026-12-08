//! Focused MCP tools for Kinetic's saved presets and guarded markup placement.
//!
//! PATH: src/mcp/presets.rs
//! CONSUMED BY: MCP discovery and dispatch. All mutations run through the existing
//! UI queue; selecting a preset and applying it to a document are independent.

use super::*;
use control::{Command, Data, DocumentTarget, Error, ErrorCode, Request};
use crate::experiment::{Anchor, Request as Placement, SavedTool};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const SAVE: &str = "kinetic_save_preset";
pub(super) const SELECT: &str = "kinetic_select_preset_for_user";
pub(super) const PREVIEW: &str = "kinetic_preview_markup";
pub(super) const COMMIT: &str = "kinetic_commit_markup";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Select { preset: SavedTool }
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    /// Existing saved tool (group and name from list_tools or save_preset). Supply either preset or kind.
    preset: Option<SavedTool>,
    /// Built-in tool from list_tools, e.g. measure.area; uses the user's current settings for that kind.
    kind: Option<String>,
    /// One-based displayed sheet.
    page: u32,
    /// Box: opposite corners. Callout: box corners then arrow tip. Area: perimeter vertices (3+). Angle: arm, vertex, arm. Count: one or more locations. Pin: one. Pen/polylength: path. Other lines/circles: two endpoints (radius starts at centre).
    anchor: Anchor,
    /// From the latest read, inspect or save_preset. Required for render pixel anchors.
    target: Option<DocumentTarget>,
    /// Visible body for text tools (required); optional label for a pin or markup.
    #[serde(default)] comment: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Commit { preview_id: String, target: DocumentTarget }

fn tool<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    Tool::new(name, description, Arc::new(serde_json::from_value(schemars::schema_for!(T).to_value()).expect("object schema")))
}
pub(super) fn tools() -> [Tool; 4] {
    [tool::<control::SavePreset>(SAVE,"Create a reusable Kinetic tool (or update with replace:true). Does not select it or draw. Returns its preset reference, placement capability, and an example next call."),
     tool::<Select>(SELECT,"Select a saved preset for the human to draw with. Does not place a mark. Do not call this before preview_markup."),
     tool::<Preview>(PREVIEW,"Preview one markup using a saved preset or built-in tool, without selecting it or changing the PDF. Replaces any previous preview."),
     tool::<Commit>(COMMIT,"Apply the preview as one undoable edit. Pass its preview_id and target unchanged. Does not save the PDF.")]
}

impl Handler {
    pub(super) async fn preset_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse,ErrorData> {
        let args = Value::Object(args);
        let invalid = |e: serde_json::Error| ErrorData::invalid_params(e.to_string(), None);
        let (command,target) = match name {
            SAVE => (Command::SavePreset(serde_json::from_value(args).map_err(invalid)?),None),
            SELECT => {
                let Select {preset} = serde_json::from_value(args).map_err(invalid)?;
                (Command::SelectSavedTool { name:preset.name, group:preset.group }, None)
            }
            PREVIEW => {
                let p: Preview = serde_json::from_value(args).map_err(invalid)?;
                if p.preset.is_some() == p.kind.is_some() { return Err(ErrorData::invalid_params("Supply exactly one of preset or kind",None)); }
                (Command::Experiment { request: Placement::Preview { version:1, page:p.page, kind:p.kind.unwrap_or_default(), anchor:p.anchor, saved_tool:p.preset, comment:p.comment } }, p.target)
            }
            COMMIT => {
                let c: Commit = serde_json::from_value(args).map_err(invalid)?;
                (Command::Experiment { request:Placement::Commit {preview:c.preview_id} },Some(c.target))
            }
            _ => return Err(ErrorData::invalid_params("Unknown preset tool",None)),
        };
        let result = self.submit(Request { command,target },Instant::now()+Duration::from_secs(30),cancel).await.and_then(|r| {
            let target = r.state.document;
            Ok(match (name,r.data) {
                (SAVE,Some(Data::SavedPreset { preset,kind,placeable })) => {
                    let example = if placeable {
                        let points = match kind.as_str() {
                            "pin" | "measure.count" => json!([[0.25,0.25]]),
                            "measure.area" | "measure.angle" | "text.callout" => json!([[0.25,0.25],[0.5,0.5],[0.6,0.25]]),
                            _ => json!([[0.25,0.25],[0.5,0.5]]),
                        };
                        let mut args = json!({"preset":preset,"target":target,"page":r.state.current_page.max(1),"anchor":{"space":"page_fractions","points":points}});
                        if kind.starts_with("text.") { args["comment"] = json!("Replace with the text to display"); }
                        json!({"name":PREVIEW,"arguments":args})
                    } else { json!({"name":SELECT,"arguments":{"preset":preset}}) };
                    json!({"preset":preset,"kind":kind,"can_place":placeable,"target":target,"example_next_call":example,"hint":if placeable {"Example geometry only: replace the page and anchor with the intended location. No selection needed."} else {"Selection only: the assistant cannot place this kind of tool."}})
                }
                (SELECT,None) => json!({"selected_for_user":true,"target":target}),
                (PREVIEW,Some(Data::Preview(p))) => json!({"preview_id":p.id,"target":target,"preview":p,"next_call":{"name":COMMIT,"arguments":{"preview_id":p.id,"target":target}}}),
                (COMMIT,Some(Data::Identifiers(ids))) => json!({"committed":true,"ids":ids,"target":target}),
                _ => return Err(Error::new(ErrorCode::Failed,"Unexpected preset operation response")),
            })
        });
        Ok(match result { Ok(data)=>CallToolResult::structured(data),Err(e)=>CallToolResult::structured_error(json!({"error":e})) }.into())
    }
}
