//! Serial clip capture with a single UI-thread commit, never using the clipboard.
//! The same frame drain advances pending imports after queued requests.
//!
//! Prepare all source inputs and destinations together. Only finished art crosses back
//! from the worker. Dropping a batch releases its queue and cannot trigger an edit.
//!
//! PATH: src/app/control/content_batch.rs
//! CONSUMED BY: app::control (content dispatch, frame drain and operation history)
use super::content::{checked_region, clip_corners};
use super::*;
use crate::app::clip::{AreaTool, Capture, Lifted, PreparedLift};
use api::content_batch::{Item, Placed, MAX_ART_BYTES, MAX_ITEMS, MAX_VERTICES};
use markup_model::{Geometry, LayerId, Markup, MarkupKind, Pt};
use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::JoinHandle,
    time::Instant,
};

#[derive(Default)]
pub(super) struct Batches {
    pub(super) images: super::content::image::Imports,
    active: Option<Job>,
    // A cancelled in-flight PDF parse or capture can finish but can never publish.
    // Don't start another thread until this one exits.
    worker: Option<JoinHandle<()>>,
}
type Work = (Capture, Option<PageGeometry>);
struct Destination {
    sheet: u32,
    page: u32,
    layer: LayerId,
    corners: [Pt; 4],
}
struct Plan {
    capture: PreparedLift,
    destination: Destination,
}
struct Job {
    id: u64,
    target: DocumentTarget,
    admission: Option<api::Admission>,
    deadline: Instant,
    todo: VecDeque<Plan>,
    sender: Sender<Work>,
    current: (Receiver<Result<Lifted, String>>, Destination),
    staged: Vec<(Markup, Placed)>,
    bytes: usize,
}

fn at(index: usize, error: Error) -> Error {
    Error::new(error.code, format!("items[{index}]: {}", error.message))
}
fn usable(doc: &Doc, layer: LayerId) -> Result<(), Error> {
    let layers = doc.session.layers();
    if layers.get(layer).is_none() || layers.is_locked(layer) || !layers.is_visible(layer) {
        return Err(invalid("The destination layer must exist, be visible and unlocked"));
    }
    Ok(())
}
fn retained(previous: usize, next: usize) -> Result<usize, Error> {
    previous.checked_add(next).filter(|&bytes| bytes <= MAX_ART_BYTES).ok_or_else(|| invalid("Captured art exceeds 32 MiB; use a smaller batch"))
}
fn send_one(sender: &Sender<Work>, plan: Plan) -> Result<(Receiver<Result<Lifted, String>>, Destination), Error> {
    let PreparedLift { capture, result, blank, .. } = plan.capture;
    sender.send((capture, blank)).map_err(|_| Error::new(ErrorCode::Failed, "Clip worker stopped"))?;
    Ok((result, plan.destination))
}
fn worker(snapshot: crate::document::Snapshot, rx: Receiver<Work>, ctx: egui::Context) {
    let mut parsed = None;
    for (capture, blank) in rx {
        match blank {
            Some(g) => capture.run(Ok(&crate::annots::blank_sheet(g))),
            None => {
                let file = parsed.get_or_insert_with(|| gpu_lines::lopdf::Document::load_mem(snapshot.bytes()).map_err(|e| e.to_string()));
                capture.run(file.as_ref().map_err(Clone::clone));
            }
        }
        ctx.request_repaint();
    }
}

impl Job {
    /// Consume at most one worker reply. Only after charging its bytes do we
    /// ask the worker for another capture. `true` means every item is staged.
    fn collect(&mut self) -> Result<bool, Error> {
        let i = self.staged.len();
        let lifted = match self.current.0.try_recv() {
            Ok(Ok(art)) => art,
            Ok(Err(why)) => return Err(at(i, Error::new(ErrorCode::Failed, why))),
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => {
                return Err(at(i, Error::new(ErrorCode::Failed, "Clip worker stopped before delivering its capture")))
            }
        };
        self.bytes = retained(self.bytes, lifted.art.pdf.len()).map_err(|e| at(i, e))?;
        let dst = &self.current.1;
        let geometry = Geometry::Polygon { pts: dst.corners.to_vec(), holes: Vec::new() };
        let b = geometry.bounds().expect("preflight checked all four corners");
        let bounds = api::PdfRect { left: b.min.x as f32, bottom: b.min.y as f32, right: b.max.x as f32, top: b.max.y as f32 };
        let mut clip = Markup::new(dst.page, MarkupKind::Clip, geometry);
        clip.layer = dst.layer;
        clip.extras.clip = Some(lifted.art);
        let receipt = Placed { effects: None, index: i, id: clip.id.to_nm(), page: dst.sheet, bounds };
        self.staged.push((clip, receipt));
        let Some(plan) = self.todo.pop_front() else { return Ok(true) };
        self.current = send_one(&self.sender, plan).map_err(|e| at(i + 1, e))?;
        Ok(false)
    }
}

impl App {
    fn plan_batch_clip(&self, item: Item) -> Result<Plan, Error> {
        let src = self.content_sheet(item.page)?;
        let dst = self.content_sheet(item.place_at.page)?;
        let doc = self.control_document()?;
        let region = checked_region(item.region)?;
        let source = doc.sheet_geometry(src).unwrap();
        if region.points.iter().any(|&(x, y)| !source.bounds.contains(x, y)) {
            return Err(invalid("Source region must fit on its sheet"));
        }
        let corners = clip_corners(source, doc.sheet_geometry(dst).unwrap(), region.bounds, &item.place_at)?;
        let layer = match item.layer {
            Some(ref name) => self.layer_by_name(name)?,
            None => doc.session.active_layer(),
        };
        usable(doc, layer)?;
        let destination = Destination { sheet: item.place_at.page, page: doc.sheet_page(dst).unwrap() as u32, layer, corners };
        let capture = self
            .prepare_lift(AreaTool::Clip, src, &region.points, region.outline)
            .ok_or_else(|| invalid("The source region needs at least 2 points across and down"))?;
        Ok(Plan { capture, destination })
    }

    pub(super) fn start_clip_batch(&mut self, items: Vec<Item>) -> Result<api::Operation, Error> {
        if items.is_empty() || items.len() > MAX_ITEMS {
            return Err(invalid("A clip batch needs 1 to 16 items"));
        }
        let batches = &self.control.clip_batches;
        if batches.active.is_some() || batches.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Err(Error::new(ErrorCode::Busy, "A clip batch is still active or stopping"));
        }
        self.control_measurements()?;
        self.control.operation_slot()?;
        let target = self.control_target().expect("checked document");
        let mut todo = VecDeque::with_capacity(items.len());
        let mut vertices: usize = 0;
        for (i, item) in items.into_iter().enumerate() {
            let count = match &item.region {
                api::content::Region::Rect(_) => 4,
                api::content::Region::Outline(points) => points.len(),
            };
            vertices = vertices.saturating_add(count);
            if vertices > MAX_VERTICES {
                return Err(at(i, invalid("At most 4000 source vertices per batch")));
            }
            todo.push_back(self.plan_batch_clip(item).map_err(|e| at(i, e))?);
        }
        let snapshot = self.control_document()?.snapshot.clone();
        let (sender, rx) = mpsc::channel();
        let current = send_one(&sender, todo.pop_front().unwrap()).map_err(|e| at(0, e))?;
        let ctx = self.ctx.clone();
        let thread = std::thread::Builder::new()
            .name("batch-clip".into())
            .spawn(move || worker(snapshot, rx, ctx))
            .map_err(|_| at(0, Error::new(ErrorCode::Failed, "Could not start the clip worker")))?;
        let operation = self.control.begin(Wait::ClipBatch, target.generation);
        self.control.clip_batches.worker = Some(thread);
        self.control.clip_batches.active = Some(Job {
            id: operation.id,
            target,
            admission: self.control.admission.clone(),
            deadline: Instant::now() + operations::OPERATION_TIMEOUT,
            todo,
            sender,
            current,
            staged: Vec::new(),
            bytes: 0,
        });
        self.ctx.request_repaint();
        Ok(operation)
    }

    pub(super) fn cancel_clip_batch(&mut self, id: u64) -> Result<(), Error> {
        if !self.control.clip_batches.active.as_ref().is_some_and(|job| job.id == id) {
            return Err(Error::new(ErrorCode::NotFound, "No pending clip batch with that operation id; poll to check its outcome"));
        }
        let job = self.control.clip_batches.active.take().unwrap();
        self.finish_clip_batch(id, Err(at(job.staged.len(), Error::new(ErrorCode::Cancelled, "Clip batch cancelled"))));
        Ok(())
    }

    fn finish_clip_batch(&mut self, id: u64, result: Result<Vec<Placed>, Error>) {
        let pending = self.control.operations.iter_mut().find(|p| p.operation.id == id).expect("pending operation cannot be evicted");
        match result {
            Ok(items) => {
                pending.clips = Some(items);
                pending.operation.status = api::OperationStatus::Complete;
            }
            Err(e) => {
                pending.operation.error = Some(e);
                pending.operation.status = api::OperationStatus::Failed;
            }
        }
    }
    fn batch_ready(&self, job: &Job) -> Result<(), Error> {
        if self.control_target().as_ref() != Some(&job.target) {
            return Err(Error::new(ErrorCode::StaleDocument, "Document or sheet arrangement changed; inspect again"));
        }
        self.control_editable()?;
        if Instant::now() >= job.deadline {
            return Err(Error::new(ErrorCode::Timeout, "Clip batch timed out"));
        }
        if job.admission.as_ref().is_some_and(|grant| !grant.active()) {
            return Err(Error::new(ErrorCode::Cancelled, "Assistant access changed"));
        }
        Ok(())
    }

    /// Once per frame, after queued requests (including cancellation), never as a poll side effect.
    pub(super) fn advance_clip_batch(&mut self) {
        self.advance_image_import();
        let Some(mut job) = self.control.clip_batches.active.take() else { return };
        let id = job.id;
        let ready = self.batch_ready(&job).map_err(|e| at(job.staged.len(), e));
        match ready.and_then(|()| job.collect()) {
            Ok(false) => {
                self.control.clip_batches.active = Some(job);
                self.ctx.request_repaint_after(Duration::from_millis(100));
            }
            Ok(true) => {
                let result = self.commit_clip_batch(job);
                self.finish_clip_batch(id, result);
            }
            Err(error) => self.finish_clip_batch(id, Err(error)),
        }
    }

    fn commit_clip_batch(&mut self, mut job: Job) -> Result<Vec<Placed>, Error> {
        let doc = self.control_document()?;
        let author = self.author_name();
        let now = chrono::Utc::now().timestamp_millis();
        let mut commands = Vec::with_capacity(job.staged.len());
        let mut receipts = Vec::with_capacity(job.staged.len());
        for (mut clip, receipt) in job.staged.drain(..) {
            usable(doc, clip.layer).map_err(|e| at(receipt.index, e))?;
            clip.meta.author.clone_from(&author);
            clip.meta.created_ms = Some(now);
            clip.meta.modified_ms = Some(now);
            commands.push(Command::AddMeasure(Box::new(clip)));
            receipts.push(receipt);
        }
        // Nothing else that can fail or run on another frame between this guard and apply.
        self.batch_ready(&job).map_err(|e| at(receipts.len() - 1, e))?;
        self.doc.as_mut().unwrap().session.apply(Command::Batch(commands));
        Ok(receipts)
    }
}

#[cfg(test)]
mod tests;
