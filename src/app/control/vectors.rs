//! Vector contract - a page's drawn fills and strokes, for tracing and takeoff - UI-thread execution.
//!
//! Runs `control::vectors::Request` through the normal Session and document guards.
//! Scaffold: the owning workstream implements the operations.
//!
//! PATH: src/app/control/vectors.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;

impl App {
    pub(super) fn control_vectors(&mut self, request: api::vectors::Request) -> std::result::Result<api::Data, Error> {
        let _ = request;
        Err(Error::new(ErrorCode::Unsupported, "Not implemented in this build"))
    }
}
