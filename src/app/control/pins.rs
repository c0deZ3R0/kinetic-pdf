//! Pin contract - list, place, rename, move and remove pins - UI-thread execution.
//!
//! Scaffold: the owning workstream implements the operations through the normal
//! Session and Arrangement guards.
//!
//! PATH: src/app/control/pins.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_pins(&mut self, request: api::pins::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
