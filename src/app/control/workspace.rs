//! Workspace contract - new documents, layout modes, units, author and saved presets - UI-thread execution.
//!
//! Scaffold: the owning workstream implements the operations through the app's
//! existing actions and guards.
//!
//! PATH: src/app/control/workspace.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_workspace(&mut self, request: api::workspace::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
