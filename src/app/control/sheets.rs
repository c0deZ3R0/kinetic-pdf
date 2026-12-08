//! Sheet contract - list, label, rotate, reorder, duplicate, insert and delete displayed pages - UI-thread execution.
//!
//! Scaffold: the owning workstream implements the operations through the normal
//! Session and Arrangement guards.
//!
//! PATH: src/app/control/sheets.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_sheets(&mut self, request: api::sheets::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
