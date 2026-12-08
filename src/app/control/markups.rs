//! Markup contract - bulk read, create, edit and delete of markups and measurements - UI-thread execution.
//!
//! Runs `control::markups::Request` through the normal Session and document guards.
//! Scaffold: the owning workstream implements the operations.
//!
//! PATH: src/app/control/markups.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_markups(&mut self, request: api::markups::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
