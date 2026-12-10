//! Translate external continuation handles only in declared tool/command/result shapes.
//!
//! PATH: src/mcp/broker/operations.rs
//! CONSUMED BY: destination grant, around the whole local tool invocation
use serde_json::{Map, Value};
use std::collections::VecDeque;
#[derive(Default)]
struct Table(VecDeque<(u64, u64)>);
impl Table {
    fn publish(&mut self, value: &mut Value) -> Result<(), String> {
        let local = value.as_u64().ok_or("Invalid internal continuation")?;
        if let Some((_, handle)) = self.0.iter().find(|(v, _)| *v == local) {
            *value = (*handle).into();
            return Ok(());
        }
        let handle = getrandom::u64().map_err(|e| e.to_string())? & ((1 << 53) - 1);
        if self.0.iter().any(|(_, h)| *h == handle) {
            return Err("Handle collision; inspect again".into());
        }
        if self.0.len() == 64 {
            self.0.pop_front();
        }
        self.0.push_back((local, handle));
        *value = handle.into();
        Ok(())
    }
    fn resolve(&self, value: &mut Value) -> Result<(), String> {
        let (local, _) = value
            .as_u64()
            .and_then(|handle| self.0.iter().find(|(_, h)| *h == handle))
            .ok_or("Continuation expired or belongs to another window; inspect again")?;
        *value = (*local).into();
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Handles {
    operations: Table,
    lifts: Table,
}
impl Handles {
    pub fn reply(&mut self, body: &mut Value, id: &str) -> Result<(), String> {
        for field in ["operation", "render_operation", "text_operation"] {
            if let Some(v) = body.get_mut(field).and_then(|op| op.get_mut("id")) {
                self.operations.publish(v)?;
            }
        }
        for field in ["started", "data"] {
            if let Some(data) = body.get_mut(field) {
                self.data(data)?;
            }
        }
        for field in ["next_call", "example_next_call"] {
            if let Some(args) = body
                .get_mut(field)
                .and_then(|v| v.get_mut("arguments"))
                .and_then(Value::as_object_mut)
            {
                args.insert("window_id".into(), id.into());
            }
        }
        body["window_id"] = id.into();
        Ok(())
    }
    fn data(&mut self, data: &mut Value) -> Result<(), String> {
        match data["kind"].as_str() {
            Some("content") => {
                if let Some(id) = data.pointer_mut("/value/render/id") {
                    self.operations.publish(id)?;
                }
                if let Some(id) = data.pointer_mut("/value/lift") {
                    self.lifts.publish(id)?;
                }
            }
            Some("sequence") => {
                if let Some(rows) = data.pointer_mut("/value/results").and_then(Value::as_array_mut) {
                    for r in rows {
                        self.data(r)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn request(&self, name: &str, args: &mut Map<String, Value>) -> Result<(), String> {
        match name {
            "kinetic_content" => {
                if let Some(req) = args.get_mut("request") {
                    self.content(req)?;
                }
            }
            "kinetic_control" => {
                if let Some(cmd) = args.get_mut("command") {
                    self.command(cmd)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn content(&self, req: &mut Value) -> Result<(), String> {
        if req["operation"] == "status" {
            self.lifts.resolve(&mut req["lift"])?;
        } else if req["operation"] == "cancel_batch" {
            self.operations.resolve(&mut req["id"])?;
        }
        Ok(())
    }
    fn command(&self, cmd: &mut Value) -> Result<(), String> {
        match cmd["command"].as_str() {
            Some("poll_operation") => self.operations.resolve(&mut cmd["id"])?,
            Some("content") => self.content(&mut cmd["request"])?,
            Some("sequence") => {
                if let Some(steps) = cmd["steps"].as_array_mut() {
                    for step in steps {
                        self.command(step)?;
                    }
                }
            }
            Some("once") => {
                if let Some(cmd) = cmd.get_mut("write") {
                    self.command(cmd)?;
                }
            }
            Some("run_demo") => {
                if let Some(steps) = cmd.pointer_mut("/script/steps").and_then(Value::as_array_mut) {
                    for step in steps {
                        if step["step"] == "command" {
                            if let Some(cmd) = step.get_mut("command") {
                                self.command(cmd)?;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn cancelling_a_clip_batch_resolves_only_an_operation_from_this_window() {
        let mut h = Handles::default();
        let mut reply = json!({"operation":{"id":123,"status":"pending"}});
        h.reply(&mut reply, "window").unwrap();
        let mut request = json!({"request":{"operation":"cancel_batch", "id":reply["operation"]["id"]}});
        assert!(Handles::default().request("kinetic_content", request.as_object_mut().unwrap()).is_err());
        h.request("kinetic_content", request.as_object_mut().unwrap()).unwrap();
        assert_eq!(request["request"]["id"], 123);
    }

    #[test]
    fn continuations_are_typed_and_every_next_call_keeps_its_window() {
        let mut h = Handles::default();
        let content = json!({"kind":"content","value":{"lift":1,"render":{"id":2}}});
        let mut result = json!({"error":{},"started":content,"data":{"kind":"sequence","value":{"results":[content]}},"operation":{"id":2},"render_operation":{"id":2},"text_operation":{"id":3},"example_next_call":{"arguments":{}},"next_call":{"arguments":{}}});
        h.reply(&mut result, "a").unwrap();
        let op = &result["operation"]["id"];
        let lift = &result["started"]["value"]["lift"];
        for ptr in [
            "/started/value/render/id",
            "/data/value/results/0/value/render/id",
            "/render_operation/id",
        ] {
            assert_eq!(result.pointer(ptr), Some(op));
        }
        assert_eq!(&result["data"]["value"]["results"][0]["value"]["lift"], lift);
        for field in ["next_call", "example_next_call"] {
            assert_eq!(result[field]["arguments"]["window_id"], "a");
        }
        let mut command = json!({"command":"sequence","steps":[{"command":"poll_operation","id":result["text_operation"]["id"]},{"command":"content","request":{"operation":"status","lift":lift}}]});
        assert!(Handles::default().command(&mut command.clone()).is_err());
        h.command(&mut command).unwrap();
        assert_eq!(command["steps"][0]["id"], 3);
        assert_eq!(command["steps"][1]["request"]["lift"], 1);
    }
}
