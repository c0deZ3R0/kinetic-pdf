//! Describe partial preset and markup settings using the app's tool-file schema.
//! PATH: src/mcp/settings_schema.rs
//! CONSUMED BY: MCP tool discovery in src/mcp/mod.rs
use super::*;
use serde_json::{json, Value};

/// Install one definition per tool, not one copy per operation. Patches merge
/// with stored values: no field from the whole-file schema is mandatory.
pub(super) fn apply(tools: &mut [Tool]) {
    fn partial(v: &mut Value) {
        match v {
            Value::Object(o) => {
                o.remove("required"); o.remove("default"); o.remove("description");
                for child in o.values_mut() { partial(child); }
            }
            Value::Array(a) => for child in a { partial(child); },
            _ => (),
        }
    }
    fn visit(v: &mut Value) -> bool {
        let mut found = false;
        match v {
            Value::Object(o) => {
                if let Some(setting) = o.get_mut("properties").and_then(|p| p.get_mut("settings")) {
                    *setting = json!({"anyOf":[{"$ref":"#/$defs/SettingsPatch"},{"type":"null"}]});
                    found = true;
                }
                for child in o.values_mut() { found |= visit(child); }
            }
            Value::Array(a) => for child in a { found |= visit(child); },
            _ => (),
        }
        found
    }
    let source = crate::app::tool_file_schema();
    let mut patch = source["items"]["properties"]["settings"].clone();
    partial(&mut patch);
    for tool in tools {
        let mut v = Value::Object((*tool.input_schema).clone());
        if visit(&mut v) {
            v["$defs"]["SettingsPatch"] = patch.clone();
            for (k, def) in source["$defs"].as_object().unwrap() {
                assert!(v["$defs"].get(k).is_none(), "duplicate schema name {k}");
                v["$defs"][k] = def.clone();
            }
            tool.input_schema = object_schema(v);
        }
    }
}
