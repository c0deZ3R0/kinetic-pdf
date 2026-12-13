//! Control operations - completion tracked from worker replies.
//!
//! An operation completes when the worker reports the work done, never on
//! submission. Opening and saving also wait for the document's layers and
//! measurements to load, since loading them advances the document target: a
//! target read after the operation completes stays valid until something edits.
//! Assistant PNGs are retained separately; the history only tracks their status.
//!
//! PATH: src/app/control/operations.rs
//! CONSUMED BY: src/app/control.rs (begin, poll_operation), src/app/mod.rs (observe_reply)
use super::*;
use api::{Operation, OperationStatus};
use std::time::Instant;

pub(super) const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(super) enum Wait {
    Open,
    Save,
    Text(usize),
    Search(u64),
    Render,
    ClipBatch,
    ImageImport,
}
pub(super) struct Pending {
    pub(super) operation: Operation,
    pub(super) wait: Wait,
    generation: u64,
    pub(super) started: Instant,
    done: bool,
    pub(super) clips: Option<Vec<api::content_batch::Placed>>,
}

impl Control {
    pub(in crate::app) fn observe_reply(&mut self, reply: &Reply) {
        for pending in &mut self.operations {
            if pending.operation.status != OperationStatus::Pending {
                continue;
            }
            match (pending.wait, reply) {
                (Wait::Open, Reply::Opened { generation, .. })
                    if *generation == pending.generation =>
                {
                    pending.done = true
                }
                (Wait::Save, Reply::Saved { generation, .. })
                    if *generation == pending.generation =>
                {
                    pending.done = true
                }
                (
                    Wait::Text(page),
                    Reply::Text {
                        generation,
                        page: read,
                        ..
                    },
                ) if *generation == pending.generation && page == *read => pending.done = true,
                (
                    Wait::Search(id),
                    Reply::Search {
                        generation,
                        id: read,
                        done: true,
                        ..
                    },
                ) if *generation == pending.generation && id == *read => pending.done = true,
                (Wait::Open, Reply::OpenFailed { generation, error })
                | (Wait::Save, Reply::SaveFailed { generation, error })
                    if *generation == pending.generation =>
                {
                    pending.operation.status = OperationStatus::Failed;
                    pending.operation.error = Some(Error::new(ErrorCode::Failed, error.clone()));
                }
                (Wait::Save, Reply::OpenFailed { generation, error })
                    if pending.done && *generation == pending.generation + 1 =>
                {
                    pending.operation.status = OperationStatus::Failed;
                    pending.operation.error = Some(Error::new(
                        ErrorCode::Failed,
                        format!("File saved but reload failed: {error}"),
                    ));
                }
                _ => {}
            }
        }
    }

    pub(super) fn operation_slot(&mut self) -> std::result::Result<(), Error> {
        if self.operations.len() == 64 {
            if let Some(at) = self
                .operations
                .iter()
                .position(|p| p.operation.status != OperationStatus::Pending)
            {
                self.operations.remove(at);
            } else {
                return Err(Error::new(
                    ErrorCode::QueueFull,
                    "Too many unfinished operations",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn begin(&mut self, wait: Wait, generation: u64) -> Operation {
        self.next_operation += 1;
        let operation = Operation {
            id: self.next_operation,
            status: OperationStatus::Pending,
            error: None,
        };
        self.operations.push(Pending {
            operation: operation.clone(),
            wait,
            generation,
            started: Instant::now(),
            done: false,
            clips: None,
        });
        operation
    }
}

impl App {
    pub(super) fn refresh_operations(&mut self) {
        let busy = self.lifecycle.status() != Status::Idle;
        let unavailable = self.lifecycle.status() == Status::Unavailable;
        let settled = self.doc.as_ref().is_some_and(|d| {
            d.generation == self.generation && matches!(d.measurements, MeasureRead::Ready | MeasureRead::Failed(_))
        });
        for pending in &mut self.control.operations {
            if pending.operation.status != OperationStatus::Pending {
                continue;
            }
            // Placement drivers own their deadline, failure and atomic commit.
            if matches!(pending.wait, Wait::ClipBatch | Wait::ImageImport) { continue; }
            if unavailable || matches!(pending.wait, Wait::Search(id) if id != self.search.id) {
                pending.operation.status = OperationStatus::Failed;
                pending.operation.error = Some(Error::new(
                    if unavailable {
                        ErrorCode::Unavailable
                    } else {
                        ErrorCode::Cancelled
                    },
                    "The app became unavailable or this search was replaced",
                ));
            } else if pending.done
                && (!matches!(pending.wait, Wait::Save) || !busy)
                && (matches!(pending.wait, Wait::Text(_) | Wait::Search(_)) || settled)
            {
                pending.operation.status = OperationStatus::Complete;
            } else if self.generation != pending.generation
                && !(matches!(pending.wait, Wait::Save) && pending.done)
            {
                pending.operation.status = OperationStatus::Failed;
                pending.operation.error = Some(Error::new(
                    ErrorCode::StaleDocument,
                    "The document was replaced during the operation",
                ));
            } else if pending.started.elapsed() >= OPERATION_TIMEOUT {
                pending.operation.status = OperationStatus::Failed;
                pending.operation.error = Some(Error::new(
                    ErrorCode::Timeout,
                    "Operation did not finish in 60 seconds; inspect the app before retrying",
                ));
            }
        }
        self.refresh_renders();
    }
}
