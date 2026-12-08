//! Layer contract - list, create, rename, show, lock, colour, reorder and delete markup layers - UI-thread execution.
//!
//! Scaffold: the owning workstream implements the operations through the normal
//! Session and Arrangement guards.
//!
//! PATH: src/app/control/layers.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_layers_area(&mut self, request: api::layers::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
