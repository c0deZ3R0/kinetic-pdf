//! MCP tools for saved presets and single-shape placement.
//!
//! `kinetic_save_preset` and `kinetic_select_preset_for_user` save and take up the
//! user's presets through the workspace area (`control::workspace`); `kinetic_preview_markup` and `kinetic_commit_markup` place one shape
//! through the markups area's preview and commit (`control::markups`). Selecting a
//! preset and applying it to the document are independent. All calls go through
//! the UI queue; nothing here touches the document.
//!
//! PATH: src/mcp/presets.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::markups::{Anchor, Placement, PresetRef, Reply, Request as Markups};
use control::workspace::{Reply as WorkspaceReply, Request as Workspace};
use control::{Command, Data, DocumentTarget, Error, ErrorCode, Request};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const SAVE: &str = "kinetic_save_preset";
pub(super) const SELECT: &str = "kinetic_select_preset_for_user";
pub(super) const PREVIEW: &str = "kinetic_preview_markup";
pub(super) const COMMIT: &str = "kinetic_commit_markup";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Select {
    preset: PresetRef,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    /// Existing saved tool (group and name from list_tools or save_preset). Supply either preset or kind.
    preset: Option<PresetRef>,
    /// Built-in tool from list_tools, e.g. measure.area; uses the user's current settings for that kind.
    kind: Option<String>,
    /// One-based displayed sheet.
    page: u32,
    /// Box: opposite corners. Callout: box corners then arrow tip. Area: perimeter vertices (3+). Angle: arm, vertex, arm. Count: one or more locations. Pin: one. Pen/polylength: path. Other lines/circles: two endpoints (radius starts at centre).
    anchor: Anchor,
    /// From the latest read, inspect or save_preset. Required for render pixel anchors.
    target: Option<DocumentTarget>,
    /// Visible body for text tools (required); optional label for a pin or markup.
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Commit {
    preview_id: String,
    target: DocumentTarget,
}

fn tool<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    let schema = serde_json::from_value(schemars::schema_for!(T).to_value()).expect("object schema");
    Tool::new(name, description, Arc::new(schema))
}

pub(super) fn tools() -> [Tool; 4] {
    [
        tool::<control::workspace::SavePreset>(SAVE, "Create a reusable Kinetic tool (or update with replace:true). Does not select it or draw. For measure.count, settings.style.count_marker accepts size_pt and symbol (kind plus, x, circle, square, triangle, diamond, or svg with inline svg text); settings.style.width controls stroke boldness independently. SVG and style are validated and saved in this one call. Returns its preset reference, placement capability, and an example next call."),
        tool::<Select>(SELECT, "Select a saved preset for the human to draw with. Does not place a mark. Do not call this before preview_markup."),
        tool::<Preview>(PREVIEW, "Preview one markup using a saved preset or built-in tool, without selecting it or changing the PDF. Replaces any previous preview. For many shapes use kinetic_markups place."),
        tool::<Commit>(COMMIT, "Apply the preview as one undoable edit. Pass its preview_id and target unchanged. Does not save the PDF."),
    ]
}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, ErrorData> {
    serde_json::from_value(args).map_err(|e| ErrorData::invalid_params(e.to_string(), None))
}

/// The command a call runs, and the target it runs against.
fn command_of(name: &str, args: Value) -> Result<(Command, Option<DocumentTarget>), ErrorData> {
    Ok(match name {
        SAVE => (Command::Workspace { request: Workspace::SavePreset(parse(args)?) }, None),
        SELECT => {
            let Select { preset } = parse(args)?;
            (Command::Workspace { request: Workspace::SelectPreset { preset } }, None)
        }
        PREVIEW => {
            let p: Preview = parse(args)?;
            if p.preset.is_some() == p.kind.is_some() {
                return Err(ErrorData::invalid_params("Supply exactly one of preset or kind", None));
            }
            let item = Placement { settings: None, name: None, kind: p.kind, preset: p.preset, page: p.page, anchor: p.anchor, label: p.comment, colour: None };
            (Command::Markups { request: Markups::Preview { item } }, p.target)
        }
        COMMIT => {
            let c: Commit = parse(args)?;
            (Command::Markups { request: Markups::Commit { preview: c.preview_id } }, Some(c.target))
        }
        _ => return Err(ErrorData::invalid_params("Unknown preset tool", None)),
    })
}

/// Example points for a saved preset's first placement, as page fractions.
fn example_points(kind: &str) -> Value {
    match kind {
        "pin" | "measure.count" => json!([[0.25, 0.25]]),
        "measure.area" | "measure.angle" | "text.callout" => json!([[0.25, 0.25], [0.5, 0.5], [0.6, 0.25]]),
        _ => json!([[0.25, 0.25], [0.5, 0.5]]),
    }
}

/// What to call next after saving a preset: a preview with example geometry, or
/// selection for the user when the assistant cannot place this kind.
fn saved_reply(preset: PresetRef, kind: String, placeable: bool, target: Option<DocumentTarget>, page: usize) -> Value {
    let example = if placeable {
        let anchor = json!({"space": "page_fractions", "points": example_points(&kind)});
        let mut args = json!({"preset": preset, "target": target, "page": page.max(1), "anchor": anchor});
        if kind.starts_with("text.") {
            args["comment"] = json!("Replace with the text to display");
        }
        json!({"name": PREVIEW, "arguments": args})
    } else {
        json!({"name": SELECT, "arguments": {"preset": preset}})
    };
    let hint = if placeable {
        "Example geometry only: replace the page and anchor with the intended location. No selection needed."
    } else {
        "Selection only: the assistant cannot place this kind of tool."
    };
    json!({"preset": preset, "kind": kind, "can_place": placeable, "target": target, "example_next_call": example, "hint": hint})
}

/// The compact reply each tool returns.
fn reply_of(name: &str, response: control::Response) -> Result<Value, Error> {
    let target = response.state.document;
    let page = response.state.current_page;
    Ok(match (name, response.data) {
        (SAVE, Some(Data::Workspace(WorkspaceReply::SavedPreset { preset, kind, placeable }))) => saved_reply(preset, kind, placeable, target, page),
        (SELECT, Some(Data::Workspace(WorkspaceReply::Selected))) => json!({"selected_for_user": true, "target": target}),
        (PREVIEW, Some(Data::Markups(Reply::Previewed { preview }))) => {
            let next = json!({"name": COMMIT, "arguments": {"preview_id": preview.id, "target": target}});
            json!({"preview_id": preview.id, "target": target, "preview": preview, "next_call": next})
        }
        (COMMIT, Some(Data::Markups(Reply::Placed { ids, names, .. }))) => json!({"committed": true, "names": names, "ids": ids, "target": target}),
        _ => return Err(Error::new(ErrorCode::Failed, "Unexpected preset operation response")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_count_svg_routes_to_one_workspace_save_without_a_document_target() {
        let svg = r#"<svg viewBox="0 0 10 10"><path d="M0 0 L10 10" stroke="black" fill="none"/></svg>"#;
        let args = json!({"name": "Valve", "kind": "measure.count", "settings": {"style": {
            "width": 1.5, "count_marker": {"size_pt": 12, "symbol": {"kind": "svg", "svg": svg}}
        }}});
        let (command, target) = command_of(SAVE, args.clone()).unwrap();
        assert!(target.is_none());
        let Command::Workspace { request: Workspace::SavePreset(spec) } = command else { panic!("save must not select or place") };
        assert_eq!(spec.name, "Valve");
        assert_eq!(spec.kind, "measure.count");
        assert_eq!(spec.settings.unwrap(), args["settings"]);
        let reply = saved_reply(PresetRef { name: "Valve".into(), group: String::new() }, "measure.count".into(), true, None, 1);
        assert_eq!(reply["example_next_call"]["name"], PREVIEW);
    }

    #[test]
    fn save_preset_discovery_describes_inline_count_artwork() {
        let mut tools = tools();
        super::super::settings_schema::apply(&mut tools);
        let schema = serde_json::to_value(&tools[0].input_schema).unwrap();
        let encoded = schema.to_string();
        for name in ["count_marker", "size_pt", "symbol", "svg", "diamond"] {
            assert!(encoded.contains(name), "save preset schema omits {name}");
        }
    }
}

impl Handler {
    pub(super) async fn preset_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let (command, target) = command_of(name, Value::Object(args))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let result = self.submit(Request { command, target }, deadline, cancel).await.and_then(|response| reply_of(name, response));
        let result = match result {
            Ok(data) => CallToolResult::structured(data),
            Err(error) => CallToolResult::structured_error(json!({"error": error})),
        };
        Ok(result.into())
    }
}
