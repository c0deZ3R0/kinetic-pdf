//! Image control jobs — stage uploads, import or adjust art off-thread, then commit
//! one clip edit on the UI thread against the original document and grant.
//!
//! PATH: src/app/control/content/image.rs
//! CONSUMED BY: app::control::content dispatch and content_batch frame drain

use super::rotation::{check_corners, Rotation};
use super::*;
use crate::app::copying::{Copied, Item as CopiedItem};
use crate::image_import::{self, Format, ImageSource, ImportError, MAX_ENCODED_BYTES, MAX_SVG_BYTES};
use api::content::{ImageAdjustments, ImagePayload};
use image_import::effects::{Effects, Raster};
use api::content_batch::Placed;
use markup_model::{ClipArt, Geometry, LayerId, MarkupId, MarkupKind};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::Instant;

#[cfg(feature = "mcp")]
mod upload;

#[derive(Default)]
pub(in crate::app::control) struct Imports {
    #[cfg(feature = "mcp")]
    pub(in crate::app::control) upload: Option<upload::Upload>,
    active: Option<Job>,
    // A stale or revoked job can still be decoding. Don't start another until it exits.
    worker: Option<JoinHandle<()>>,
}

struct Job {
    id: u64,
    target: DocumentTarget,
    admission: Option<api::Admission>,
    deadline: Instant,
    action: Destination,
    result: Receiver<Result<(ClipArt, Option<ImageAdjustments>), ImportError>>,
}

enum Destination {
    Insert { sheet: usize, layer: LayerId, at: [f32; 2], width: Option<f64>, angle: Option<f64> },
    Replace { sheet: usize, id: MarkupId },
    Adjust { sheet: usize, id: MarkupId, validate_only: bool },
}

enum Input {
    New(ImagePayload),
    Raster(ClipArt, ImageAdjustments),
}

fn adjust(art: ClipArt, patch: ImageAdjustments, validate_only: bool) -> Result<(ClipArt, Option<ImageAdjustments>), ImportError> {
    let raster = Raster::read(&art)?;
    let mut effects = if patch.reset { Effects::default() } else { raster.effects.clone() };
    let mut receipt = ImageAdjustments::default();
    macro_rules! apply {
        ($($field:ident),+) => { $(
            if let Some(value) = patch.$field { effects.$field = value; }
            receipt.$field = Some(effects.$field.clone());
        )+ };
    }
    apply!(opacity, brightness, contrast, saturation, tint, strength, mask);
    effects.validate()?;
    let result = if validate_only || effects == raster.effects { art } else { raster.finish(effects)? };
    Ok((result, Some(receipt)))
}

fn import_error(error: ImportError) -> Error {
    let code = match error {
        ImportError::Invalid(_) | ImportError::Limit(_) => ErrorCode::InvalidParameters,
        ImportError::Unsupported(_) => ErrorCode::Unsupported,
        ImportError::Pdf(_) => ErrorCode::Failed,
    };
    Error::new(code, error.to_string())
}

fn source(image: ImagePayload, _state: &mut Imports) -> Result<ImageSource, Error> {
    let (bytes, format) = match image {
        #[cfg(feature = "mcp")]
        ImagePayload::Upload { upload_id } => {
            let bytes = _state.take_upload(&upload_id)?;
            let format = image_import::sniff(&bytes).ok_or_else(|| invalid("Expected PNG, JPEG or SVG image data"))?;
            (bytes, format)
        }
        ImagePayload::Png { bytes } => (bytes, Format::Png),
        ImagePayload::Jpeg { bytes } => (bytes, Format::Jpeg),
        ImagePayload::Svg { bytes } => (bytes, Format::Svg),
    };
    if bytes.is_empty() { return Err(invalid("Image data is empty")); }
    if bytes.len() > MAX_ENCODED_BYTES { return Err(invalid("Encoded image exceeds 32 MiB (MCP request limit is 2 MiB including base64 and JSON)")); }
    if format == Format::Svg && bytes.len() > MAX_SVG_BYTES { return Err(invalid("SVG exceeds 2 MiB")); }
    if image_import::sniff(&bytes) != Some(format) { return Err(invalid("Declared image format does not match the image data")); }
    Ok(match format {
        Format::Png => ImageSource::Png(bytes),
        Format::Jpeg => ImageSource::Jpeg(bytes),
        Format::Svg => ImageSource::Svg(bytes),
    })
}

/// Fit natural size about the requested centre, not by moving it. If the
/// caller specified width it is exact, so refuse an off-sheet rectangle.
fn fitted_corners(art: &ClipArt, geom: PageGeometry, at: [f32; 2], width: Option<f64>, angle: Option<f64>) -> Result<([Pt; 4], f64), Error> {
    let centre = Pt::new(at[0].into(), at[1].into());
    let turn = Rotation::new(angle.unwrap_or(f64::from(geom.rotation % 4) * 90.0))?;
    let right = turn.vector(Pt::new(1.0, 0.0));
    let up = turn.vector(Pt::new(0.0, 1.0));
    let [w, h] = art.size;
    let half_extent = |a: f64, b: f64| (a.abs() * w + b.abs() * h) / 2.0;
    let bounds = geom.bounds;
    let margin_x = (centre.x - f64::from(bounds.left)).min(f64::from(bounds.right) - centre.x);
    let margin_y = (centre.y - f64::from(bounds.bottom)).min(f64::from(bounds.top) - centre.y);
    let scale = width.map(|width| width / w).unwrap_or_else(|| (margin_x / half_extent(right.x, up.x)).min(margin_y / half_extent(right.y, up.y)).min(1.0));
    let (dx, dy) = (right * (w * scale / 2.0), up * (h * scale / 2.0));
    let corners = [centre - dx - dy, centre + dx - dy, centre + dx + dy, centre - dx + dy];
    check_corners(&corners)?;
    if corners.iter().any(|p| !bounds.contains(p.x as f32, p.y as f32)) {
        return Err(invalid("The requested image width and rotation do not fit about that centre on the displayed page"));
    }
    Ok((corners, w * scale))
}

impl App {
    pub(in crate::app::control) fn start_image_insert(&mut self, page: u32, image: ImagePayload, at: [f32; 2], width: Option<f64>, angle: Option<f64>) -> Result<api::Operation, Error> {
        self.control_measurements()?;
        let sheet = self.content_sheet(page)?;
        let doc = self.control_document()?;
        let bounds = doc.sheet_geometry(sheet).unwrap().bounds;
        if !at.iter().all(|v| v.is_finite()) || at[0] <= bounds.left || at[0] >= bounds.right || at[1] <= bounds.bottom || at[1] >= bounds.top {
            return Err(invalid("at must be a finite centre strictly inside the displayed page in unrotated PDF points"));
        }
        if width.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err(invalid("width must be positive and finite")); }
        if let Some(angle) = angle { Rotation::new(angle)?; }
        let layer = doc.session.active_layer();
        if doc.session.layers().is_locked(layer) || !doc.session.layers().is_visible(layer) { return Err(invalid("The active layer must be visible and unlocked")); }
        self.start_image_job(Input::New(image), Destination::Insert { sheet, layer, at, width, angle })
    }

    pub(in crate::app::control) fn start_image_replace(&mut self, id: &str, image: ImagePayload) -> Result<api::Operation, Error> {
        self.control_measurements()?;
        let markup = self.editable_measure(id)?;
        if !matches!((&markup.geometry, &markup.extras.clip), (Geometry::Polygon { pts, holes }, Some(art)) if holes.is_empty() && art.placement(pts).is_some()) || markup.kind != MarkupKind::Clip {
            return Err(invalid("replace_image requires an editable clip"));
        }
        let id = markup.id;
        let sheet = self.control_document()?.first_sheet_showing(markup.page as usize).ok_or_else(|| invalid("No displayed page shows this clip"))?;
        self.start_image_job(Input::New(image), Destination::Replace { sheet, id })
    }

    pub(in crate::app::control) fn start_adjustment(&mut self, name: &str, patch: ImageAdjustments, validate_only: bool) -> Result<api::Operation, Error> {
        self.control_measurements()?;
        let m = self.editable_measure(name)?;
        if !self.can_replace_image(m.id) { return Err(invalid("Expected an editable raster clip")); }
        let sheet = self.control_document()?.first_sheet_showing(m.page as usize).ok_or_else(|| invalid("No displayed sheet shows this image"))?;
        let action = Destination::Adjust { sheet, id: m.id, validate_only };
        let art = m.extras.clip.clone().ok_or_else(|| invalid("Missing raster clip"))?;
        self.start_image_job(Input::Raster(art, patch), action)
    }

    fn start_image_job(&mut self, input: Input, action: Destination) -> Result<api::Operation, Error> {
        let state = &self.control.clip_batches.images;
        if state.active.is_some() || state.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Err(Error::new(ErrorCode::Busy, "An image import is still active or stopping"));
        }
        self.control.operation_slot()?;
        let target = self.control_target().expect("checked document");
        #[cfg(feature = "mcp")]
        self.control.clip_batches.images.expire_upload(Some(&target));
        let work: Box<dyn FnOnce() -> Result<_, ImportError> + Send> = match input {
            Input::New(image) => {
                let source = source(image, &mut self.control.clip_batches.images)?;
                Box::new(move || image_import::import(source).map(|art| (art, None)))
            }
            Input::Raster(art, patch) => {
                let dry_run = matches!(action, Destination::Adjust { validate_only: true, .. });
                Box::new(move || adjust(art, patch, dry_run))
            }
        };
        let (sender, result) = mpsc::channel();
        let ctx = self.ctx.clone();
        let worker = std::thread::Builder::new().name("control-image-import".into()).spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        }).map_err(|e| Error::new(ErrorCode::Failed, format!("Could not start the image import worker: {e}")))?;
        let operation = self.control.begin(Wait::ImageImport, target.generation);
        let images = &mut self.control.clip_batches.images;
        images.worker = Some(worker);
        images.active = Some(Job { id: operation.id, target, admission: self.control.admission.clone(), deadline: Instant::now() + operations::OPERATION_TIMEOUT, action, result });
        self.ctx.request_repaint();
        Ok(operation)
    }

    fn image_ready(&self, job: &Job) -> Result<(), Error> {
        if self.control_target().as_ref() != Some(&job.target) { return Err(Error::new(ErrorCode::StaleDocument, "Document or sheet arrangement changed before image import finished; inspect again")); }
        self.control_editable()?;
        if self.signature_signing() || self.signature_drawing() { return Err(Error::new(ErrorCode::Busy, "Signing is in progress")); }
        if Instant::now() >= job.deadline { return Err(Error::new(ErrorCode::Timeout, "Image import timed out")); }
        if job.admission.as_ref().is_some_and(|grant| !grant.active()) { return Err(Error::new(ErrorCode::Cancelled, "Assistant access changed before image import finished")); }
        Ok(())
    }

    pub(in crate::app::control) fn advance_image_import(&mut self) {
        #[cfg(feature = "mcp")]
        if self.control.clip_batches.images.upload.is_some() {
            let target = self.control_target();
            self.control.clip_batches.images.expire_upload(target.as_ref());
        }
        let Some(job) = self.control.clip_batches.images.active.take() else { return };
        let result = match self.image_ready(&job) {
            Err(error) => Err(error),
            Ok(()) => match job.result.try_recv() {
                Ok(Ok((art, effects))) => self.commit_image(&job, art, effects),
                Ok(Err(error)) => Err(import_error(error)),
                Err(TryRecvError::Disconnected) => Err(Error::new(ErrorCode::Failed, "Image importer stopped before returning the image")),
                Err(TryRecvError::Empty) => {
                    self.control.clip_batches.images.active = Some(job);
                    self.ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
            }
        };
        let pending = self.control.operations.iter_mut().find(|p| p.operation.id == job.id).expect("pending operation cannot be evicted");
        match result {
            Ok(item) => {
                pending.clips = Some(vec![item]);
                pending.operation.status = api::OperationStatus::Complete;
            }
            Err(error) => {
                pending.operation.error = Some(error);
                pending.operation.status = api::OperationStatus::Failed;
            }
        }
    }

    fn commit_image(&mut self, job: &Job, art: ClipArt, effects: Option<ImageAdjustments>) -> Result<Placed, Error> {
        let (sheet, id) = match job.action {
            Destination::Insert { sheet, layer, at, width, angle } => {
                let doc = self.control_document()?;
                if doc.session.active_layer() != layer || doc.session.layers().is_locked(layer) || !doc.session.layers().is_visible(layer) {
                    return Err(invalid("The active layer changed or cannot receive the image"));
                }
                let geometry = doc.sheet_geometry(sheet).ok_or_else(|| invalid("The destination page has no geometry"))?;
                let (corners, width) = fitted_corners(&art, geometry, at, width, angle)?;
                let seen = self.seen_on(sheet, (at[0], at[1])).ok_or_else(|| invalid("The destination sheet is not available"))?;
                let placed = if angle.is_none() && layer == LayerId::DEFAULT {
                    self.image_ready(job)?;
                    self.place_image(art, sheet, Some(seen), Some(width))
                } else {
                    // Keep explicit PDF corners or a non-default destination
                    // layer in the single-edit placement used by clip lifts.
                    // Copied here is only a local value, not the clipboard.
                    let mut copied = Copied::clip(art, [1.0, 1.0], corners.map(|p| [p.x as f32, p.y as f32]));
                    if let CopiedItem::Measure(m) = &mut copied.items[0] { m.layer = layer; }
                    self.image_ready(job)?;
                    match self.put_down_with_corners(copied, sheet, Some(seen), Some(corners)).first() {
                        Some(quantities::RowId::Measure(id)) => Some(*id),
                        _ => None,
                    }
                };
                (sheet, placed.ok_or_else(|| Error::new(ErrorCode::Failed, "The image could not be placed on that sheet"))?)
            }
            Destination::Adjust { sheet, id, validate_only } => {
                self.editable_measure(&id.to_nm())?;
                self.image_ready(job)?;
                if !validate_only && !self.update_image(id, art, true) { return Err(invalid("The clip can no longer be adjusted")); }
                (sheet, id)
            }
            Destination::Replace { sheet, id } => {
                self.editable_measure(&id.to_nm())?;
                self.image_ready(job)?;
                if !self.replace_image(id, art) { return Err(invalid("The clip can no longer be replaced")); }
                (sheet, id)
            }
        };
        let placed = self.doc.as_ref().and_then(|doc| doc.session.measures().get(id)).expect("placed clip exists");
        let b = placed.geometry.bounds().expect("placed clip has bounds");
        Ok(Placed { effects, index: 0, id: id.to_nm(), page: sheet as u32 + 1, bounds: api::PdfRect {
            left: b.min.x as f32, bottom: b.min.y as f32, right: b.max.x as f32, top: b.max.y as f32,
        } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};

    #[test]
    fn raster_control_preflights_reads_and_undoes_masks_and_adjustments() {
        let (mut app, _) = crate::app::tests::app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.measurements = MeasureRead::Ready;
        doc.geometry[0] = Some(PageGeometry { rotation: 1, bounds: PdfBox { left: 36., bottom: 30., right: 500., top: 600. } });
        let art = image_import::import(ImageSource::Rgba { width: 20, height: 10, pixels: [80, 90, 120, 255].repeat(200) }).unwrap();
        let id = app.place_image(art, 0, None, None).unwrap();
        let read = |app: &App| app.doc.as_ref().unwrap().session.measures().get(id).unwrap().extras.clip.clone().unwrap();
        let original = read(&app);
        let apply = |app: &mut App, patch, validate| {
            let op = app.start_adjustment(&id.to_nm(), patch, validate).unwrap();
            let start = Instant::now();
            while app.control.clip_batches.images.active.is_some() || app.control.clip_batches.images.worker.as_ref().is_some_and(|w| !w.is_finished()) {
                assert!(start.elapsed() < Duration::from_secs(10));
                app.advance_image_import();
                std::thread::yield_now();
            }
            let result = app.control.operations.iter().find(|p| p.operation.id == op.id).unwrap();
            result.clips.as_ref().map(|items| items[0].effects.clone().unwrap())
        };
        let patch = ImageAdjustments { brightness: Some(0.3), mask: Some(vec![[0.,0.],[1.,0.],[0.,1.]]), ..Default::default() };
        assert_eq!(apply(&mut app, patch.clone(), true).unwrap().brightness, Some(0.3));
        assert_eq!(read(&app), original);
        assert!(apply(&mut app, ImageAdjustments { opacity: Some(2.), ..Default::default() }, false).is_none());
        apply(&mut app, patch.clone(), false).unwrap();
        assert_eq!(apply(&mut app, Default::default(), true).unwrap().mask, patch.mask);
        assert_ne!(read(&app), original);
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert_eq!(read(&app), original);
    }

    #[test]
    fn image_commit_rechecks_target_grant_and_save_gate_before_any_edit() {
        for expected in [ErrorCode::StaleDocument, ErrorCode::Cancelled, ErrorCode::Busy] {
            let (mut app, _) = crate::app::tests::app_with_a_document();
            let doc = app.doc.as_mut().unwrap();
            doc.measurements = MeasureRead::Ready;
            doc.geometry[0] = Some(PageGeometry { rotation: 1, bounds: PdfBox { left: 36.0, bottom: 30.0, right: 500.0, top: 600.0 } });
            let allowed = Arc::new(AtomicBool::new(true));
            let grant = allowed.clone();
            app.control.admission = Some(api::Admission::new(move || grant.load(Ordering::Acquire)));
            let operation = app.start_image_insert(1, ImagePayload::Svg { bytes: b"<svg width='20' height='30'><rect width='20' height='30'/></svg>".to_vec() }, [150.0, 180.0], Some(60.0), Some(45.0)).unwrap();
            app.control.admission = None;
            match expected {
                ErrorCode::StaleDocument => { app.doc.as_mut().unwrap().arrange.insert_blank(0, [50.0, 50.0]); }
                ErrorCode::Cancelled => allowed.store(false, Ordering::Release),
                ErrorCode::Busy => app.doc.as_mut().unwrap().session.block_editing(true),
                _ => unreachable!(),
            }
            // Polling should not itself commit a pending image.
            let poll = |app: &mut App| app.execute_control(api::Request { command: api::Command::PollOperation { id: operation.id }, target: None }).unwrap().operation.unwrap();
            assert_eq!(poll(&mut app).status, api::OperationStatus::Pending);
            app.advance_image_import();
            let done = poll(&mut app);
            assert_eq!(done.status, api::OperationStatus::Failed);
            assert_eq!(done.error.unwrap().code, expected);
            assert!(app.doc.as_ref().unwrap().session.measures().is_empty());
        }
    }
}
