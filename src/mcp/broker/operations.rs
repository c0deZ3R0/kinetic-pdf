//! Map numerical app-operation IDs to client handles for exactly one window grant.
//!
//! PATH: src/mcp/broker/operations.rs
//! CONSUMED BY: broker destination before external polls and after tool replies
use serde_json::Value;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Handles(VecDeque<(u64, u64)>);
impl Handles {
    /// App operation histories retain 64 entries. Preserve a handle across repeated polls.
    pub fn publish(&mut self, local: u64) -> Result<u64, String> {
        if let Some((_, handle)) = self.0.iter().find(|(op, _)| *op == local) {
            return Ok(*handle);
        }
        // Exact in JSON implementations using f64 for numbers. Never expose the local counter.
        let handle = getrandom::u64().map_err(|e| e.to_string())? & ((1u64 << 53) - 1);
        if self.0.iter().any(|(_, h)| *h == handle) {
            return Err("Operation handle collision; inspect the window".into());
        }
        if self.0.len() == 64 {
            self.0.pop_front();
        }
        self.0.push_back((local, handle));
        Ok(handle)
    }
    pub fn resolve(&self, cmd: &mut Value) -> Result<(), String> {
        match cmd["command"].as_str() {
            Some("poll_operation") => {
                let id = cmd["id"].as_u64().ok_or("Expected a numerical operation handle")?;
                let (op, _) = self
                    .0
                    .iter()
                    .find(|(_, h)| *h == id)
                    .ok_or("Operation expired or belongs to another window; inspect again")?;
                cmd["id"] = Value::from(*op);
            }
            Some("sequence") => {
                if let Some(steps) = cmd["steps"].as_array_mut() {
                    for step in steps {
                        self.resolve(step)?;
                    }
                }
            }
            Some("once") => {
                if let Some(write) = cmd.get_mut("write") {
                    self.resolve(write)?;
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
    #[test]
    fn same_local_operation_number_does_not_authorize_another_grants_poll() {
        let mut a = Handles::default();
        let mut b = Handles::default();
        let id = a.publish(1).unwrap();
        b.publish(1).unwrap();
        let mut poll = serde_json::json!({"command":"sequence","steps":[{"command":"poll_operation","id":id}]});
        assert!(b.resolve(&mut poll).is_err());
        a.resolve(&mut poll).unwrap();
        assert_eq!(poll["steps"][0]["id"], 1);
        assert_eq!(a.publish(1).unwrap(), id);
    }
}
