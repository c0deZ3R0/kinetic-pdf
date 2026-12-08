//! Page content contract - copy, cut and erase regions of a page's own drawing - UI-thread execution.
//!
//! Scaffold: the owning workstream implements the operations through the app's
//! existing actions and guards.
//!
//! PATH: src/app/control/content.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_content(&mut self, request: api::content::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
