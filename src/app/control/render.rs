//! Assistant render control - bounds work, image delivery and pixel anchors.
//! Pending erasures prevent new images and invalidate retained image bytes.
//! With `include_unsaved`, the page's unsaved markups and measurements go to
//! the worker to be drawn as a save would write them; pins and labels don't show.
//!
//! PATH: src/app/control/render.rs
//! CONSUMED BY: control dispatch and markup previews; PDF work stays on the worker.

use super::*;
use crate::control::{Operation, OperationStatus, RenderOmission, RenderRead, RenderRegion};
use crate::protocol::{AssistantImage, AssistantRender};
use crate::raster::assistant::{self as raster, Plan, Region, project};
use std::{collections::VecDeque, sync::atomic::AtomicBool, time::Instant};

const TRANSFORMS: usize = 64;
const ANCHOR_TTL: Duration = Duration::from_secs(600);
const IMAGE_TTL: Duration = Duration::from_secs(30);

/// What a render with unsaved markups still leaves out: neither is drawn on
/// the page.
const STILL_OMITTED: [RenderOmission; 2] = [RenderOmission::Pins, RenderOmission::PageLabel];

/// Every unsaved change a save would write that shows on file page `page`:
/// its highlights, markups and measurements, the scales and layers they're
/// drawn with. Never erasures (a page with one isn't rendered), pins or labels.
fn unsaved_on(all: crate::domain::Changes, page: usize) -> crate::domain::Changes {
    let on_page = |p: usize| p == page;
    let mut measures = all.measures;
    measures.written.retain(|m| on_page(m.page as usize));
    measures.removed.retain(|(p, _)| on_page(*p));
    let scales = all.scales.map(|mut scales| {
        scales.pages.retain(|&p| on_page(p));
        scales
    });
    crate::domain::Changes {
        page_labels: None,
        pins: None,
        adds: all.adds.into_iter().filter(|a| on_page(a.page)).collect(),
        markups: all.markups.into_iter().filter(|m| on_page(m.page)).collect(),
        deletes: all.deletes.into_iter().filter(|k| on_page(k.page)).collect(),
        edits: all.edits.into_iter().filter(|e| on_page(e.key.page)).collect(),
        author: all.author,
        scales,
        layers: all.layers,
        measures,
        erasures: Vec::new(),
    }
}

fn erased() -> Error {
    Error::new(ErrorCode::Unavailable, "An erasure prevents delivering this image. Render again once the sheet has no unsaved erasures")
}

/// Per-window binding. The instance is implicit: only the issuing Control can
/// look up this ID. Ordinary Session edits don't affect a sheet's transform.
#[derive(Clone, Copy)]
struct SheetRevision {
    generation: u64,
    file: u64,
    arrangement: u64,
    position: usize,
    sheet: crate::arrange::Sheet,
}

impl SheetRevision {
    fn matches(self, doc: &Doc, generation: u64) -> bool {
        self.generation == generation && self.generation == doc.generation && self.file == doc.snapshot.file()
            && self.arrangement == doc.arrange.revision() && doc.arrange.sheets().get(self.position) == Some(&self.sheet)
    }
}

struct PendingRender {
    id: u64,
    binding: SheetRevision,
    target: DocumentTarget,
    omissions: Vec<RenderOmission>,
    erasure_version: u64,
    cancelled: Arc<AtomicBool>,
}

struct Anchor {
    id: String,
    binding: SheetRevision,
    plan: Plan,
    created: Instant,
}

impl Anchor {
    fn point(&self, pixel: [f64; 2]) -> std::result::Result<[f64; 2], Error> {
        let [w, h] = self.plan.size.map(f64::from);
        if !(0.0..=w).contains(&pixel[0]) || !(0.0..=h).contains(&pixel[1]) {
            return Err(invalid("Pixel coordinates must lie inside the rendered image"));
        }
        let [x, y] = project(self.plan.pixel_to_pdf, pixel);
        let b = self.plan.geometry.bounds;
        Ok([x.clamp(f64::from(b.left), f64::from(b.right)), y.clamp(f64::from(b.bottom), f64::from(b.top))])
    }
}

pub(super) struct Completed {
    pub(super) id: u64,
    pub(super) metadata: RenderRead,
    pub(super) png: Arc<[u8]>,
    binding: SheetRevision,
    erasure_version: u64,
    created: Instant,
}

#[derive(Default)]
pub(super) struct Renders {
    pending: Option<PendingRender>,
    anchors: VecDeque<Anchor>,
    pub(super) latest: Option<Completed>,
}

impl Control {
    fn fail_render(&mut self, id: u64, error: Error) {
        if let Some(op) = self.operations.iter_mut().find(|p| p.operation.id == id && p.operation.status == OperationStatus::Pending) {
            op.operation.status = OperationStatus::Failed;
            op.operation.error = Some(error);
        }
    }

    fn cancel_render(&mut self, error: Error) {
        if let Some(pending) = self.renders.pending.take() {
            pending.cancelled.store(true, Ordering::Relaxed);
            self.fail_render(pending.id, error);
        }
    }

    #[cfg(feature = "mcp")]
    pub(super) fn revoke_renders(&mut self) {
        self.cancel_render(Error::new(ErrorCode::Cancelled, "Assistant access was revoked"));
        self.renders.anchors.clear();
        self.renders.latest = None;
    }
}

impl App {
    pub(super) fn control_render(&mut self, page: u32, region: Option<api::PdfRect>, from_render: Option<RenderRegion>, dpi: Option<f64>, include_unsaved: bool) -> std::result::Result<Operation, Error> {
        self.control_idle()?;
        self.refresh_operations();
        if self.control.renders.pending.is_some() {
            return Err(Error::new(ErrorCode::Busy, "An assistant render is already pending; poll it first"));
        }
        raster::check_dpi(dpi)?;
        let position = self.control_page(page)?;
        let region = match (region, from_render) {
            (None, None) => None,
            (Some(r), None) => {
                let r = checked_rect(r)?;
                Some([r.left, r.bottom, r.right, r.top].map(f64::from))
            }
            (None, Some(input)) => Some(self.region_from_render(position, input)?),
            _ => return Err(invalid("Use region or from_render, not both")),
        };
        let doc = self.control_document()?;
        let sheet = doc.arrange.sheets()[position];
        if doc.session.has_render_erasure(sheet.page()) { return Err(erased()); }
        let erasure_version = doc.session.render_erasure_version(sheet.page());
        let file = doc.snapshot.file();
        let binding = SheetRevision { generation: doc.generation, file, arrangement: doc.arrange.revision(), position, sheet };
        let blank = if doc.in_file(sheet.page()) { None } else {
            Some(doc.geometry.get(sheet.page()).copied().flatten().ok_or_else(|| invalid("The inserted sheet has no page geometry"))?)
        };
        let (mut changes, mut omissions) = doc.session.render_changes(sheet.page(), self.author.clone());
        if include_unsaved {
            changes = unsaved_on(doc.session.changes(self.author.clone()), sheet.page());
            if blank.is_some() {
                // The worker writes just this inserted sheet to page zero of a temporary PDF.
                for add in &mut changes.adds { add.page = 0; }
                for markup in &mut changes.markups { markup.page = 0; }
                for measure in &mut changes.measures.written { measure.page = 0; }
                changes.measures.removed.clear(); // no existing annotations on the synthetic page
                if let Some(s) = &mut changes.scales {
                    let mut store = crate::domain::ScaleStore::default();
                    for scale in s.scales.scales() { store.set_scale(scale.clone()); }
                    for mut viewport in s.scales.viewports(sheet.page() as u32).to_vec() {
                        viewport.page = 0;
                        store.set_viewport(viewport);
                    }
                    s.scales = store;
                    s.pages.fill(0);
                }
            }
            omissions.retain(|omitted| STILL_OMITTED.contains(omitted));
        }
        let target = self.control_state().document.unwrap();
        self.control.operation_slot()?;
        let operation = self.control.begin(Wait::Render, binding.generation);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.control.renders.pending = Some(PendingRender { id: operation.id, binding, target, omissions, erasure_version, cancelled: cancelled.clone() });
        let job = AssistantRender { id: operation.id, generation: binding.generation, file, page: sheet.page(), turns: sheet.turns(), blank, region, dpi, changes, cancelled };
        if self.tx.send(Request::AssistantRender(Box::new(job))).is_err() {
            let error = Error::new(ErrorCode::Unavailable, "The PDF worker has stopped");
            self.control.cancel_render(error.clone());
            return Err(error);
        }
        self.ctx.request_repaint_after(operations::OPERATION_TIMEOUT);
        Ok(operation)
    }

    pub(super) fn refresh_renders(&mut self) {
        let current = |b: SheetRevision| self.doc.as_ref().is_some_and(|doc| b.matches(doc, self.generation));
        let page_erased = |b: SheetRevision, captured| self.doc.as_ref().is_some_and(|doc| doc.session.render_erasure_version(b.sheet.page()) != captured);
        let renders = &mut self.control.renders;
        if let Some(ready) = &renders.latest {
            if current(ready.binding) && page_erased(ready.binding, ready.erasure_version) {
                // Do not hand out previously rendered pixels on a later poll.
                // The transform contains no pixels and can still be reused.
                if let Some(op) = self.control.operations.iter_mut().find(|p| p.operation.id == ready.id) {
                    op.operation.status = OperationStatus::Failed;
                    op.operation.error = Some(erased());
                }
                renders.latest = None;
            } else if ready.created.elapsed() >= IMAGE_TTL || !current(ready.binding) {
                renders.latest = None;
            }
        }
        // All retained transforms belong to one arrangement/file revision.
        if renders.anchors.back().is_some_and(|a| !current(a.binding)) {
            renders.anchors.clear();
        }
        if let Some(p) = &renders.pending {
            let active = self.control.operations.iter().find(|op| op.operation.id == p.id && op.operation.status == OperationStatus::Pending);
            if current(p.binding) && page_erased(p.binding, p.erasure_version) {
                self.control.cancel_render(erased());
            } else if let Some(op) = active.filter(|_| current(p.binding)) {
                // Request the expiry frame even if a native call never replies.
                self.ctx.request_repaint_after(operations::OPERATION_TIMEOUT.saturating_sub(op.started.elapsed()));
            } else {
                self.control.cancel_render(Error::new(ErrorCode::StaleDocument, "The sheet or file changed during rendering"));
            }
        }
    }

    pub(in crate::app) fn receive_assistant_render(&mut self, id: u64, result: std::result::Result<AssistantImage, Error>) {
        self.refresh_operations();
        if !self.control.renders.pending.as_ref().is_some_and(|p| p.id == id) { return; }
        let pending = self.control.renders.pending.take().unwrap();
        let image = match result {
            Ok(image) => image,
            Err(error) => { self.control.fail_render(id, error); return; }
        };
        let created = Instant::now();
        let render_id = format!("{}-render-{id}", self.control.instance);
        let plan = image.plan;
        let metadata = RenderRead {
            render_id: render_id.clone(), target: pending.target, page: pending.binding.position as u32 + 1,
            size_px: plan.size, page_bounds: api::text::rect(plan.geometry.bounds), region: plan.region,
            rotation_quarters: plan.rotation_quarters, pixels_per_pt: plan.pixels_per_pt, limited: plan.limited,
            pixel_to_pdf_pt: plan.pixel_to_pdf, pdf_to_pixel: plan.pdf_to_pixel, unsaved_not_shown: pending.omissions,
        };
        let binding = pending.binding;
        let renders = &mut self.control.renders;
        if renders.anchors.len() == TRANSFORMS { renders.anchors.pop_front(); }
        renders.anchors.push_back(Anchor { id: render_id, binding, plan, created });
        renders.latest = Some(Completed { id, metadata, png: image.png, binding, erasure_version: pending.erasure_version, created });
        if let Some(op) = self.control.operations.iter_mut().find(|p| p.operation.id == id) {
            op.operation.status = OperationStatus::Complete;
        }
    }

    fn render_anchor(&self, id: &str, position: usize) -> std::result::Result<&Anchor, Error> {
        let anchor = self.control.renders.anchors.iter().find(|a| a.id == id && a.created.elapsed() < ANCHOR_TTL)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Render ID expired or is unknown; render the sheet again"))?;
        if !anchor.binding.matches(self.control_document()?, self.generation) {
            return Err(Error::new(ErrorCode::StaleDocument, "The sheet or file changed; render it again"));
        }
        if anchor.binding.position != position {
            return Err(invalid("The render ID belongs to a different displayed sheet"));
        }
        Ok(anchor)
    }

    fn region_from_render(&self, position: usize, input: RenderRegion) -> std::result::Result<Region, Error> {
        let [l, t, r, b] = input.rect_px;
        if l >= r || t >= b { return Err(invalid("Pixel rectangle must have positive extents")); }
        let anchor = self.render_anchor(&input.render_id, position)?;
        Ok(raster::rect(anchor.point([l, t])?, anchor.point([r, b])?))
    }

    pub(super) fn points_from_render(&self, position: usize, id: &str, points: Vec<[f64; 2]>) -> std::result::Result<Vec<[f32; 2]>, Error> {
        if points.len() > 4096 { return Err(invalid("A pixel anchor may contain at most 4096 points")); }
        let anchor = self.render_anchor(id, position)?;
        points.into_iter().map(|p| anchor.point(p).map(|p| p.map(|n| n as f32))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::markups::{Anchor as PlacementAnchor, Placement, Reply, Request as Markups};

    fn setup() -> (App, Receiver<Request>, PageGeometry) {
        let (mut app, _) = crate::app::tests::app_with_a_document();
        let (tx, rx) = std::sync::mpsc::channel();
        app.tx = tx;
        let geometry = PageGeometry { rotation: 1, bounds: PdfBox { left: 30.125, bottom: 50.375, right: 430.25, top: 650.0625 } };
        let doc = app.doc.as_mut().unwrap();
        doc.geometry[0] = Some(geometry);
        doc.measurements = MeasureRead::Ready;
        (app, rx, geometry)
    }

    fn call(app: &mut App, command: api::Command) -> api::Result {
        let target = app.control_state().document;
        app.execute_control(api::Request { command, target })
    }

    fn command(page: u32) -> api::Command {
        api::Command::RenderPage { page, region: None, from_render: None, dpi: Some(72.), include_unsaved: false }
    }

    fn image(geometry: PageGeometry) -> AssistantImage {
        AssistantImage { plan: Plan::new(geometry, 0, None, Some(72.)).unwrap(), png: Arc::from([42u8]) }
    }

    fn finish(app: &mut App, rx: &Receiver<Request>, g: PageGeometry) -> (u64, RenderRead) {
        let id = call(app, command(1)).unwrap().operation.unwrap().id;
        assert!(matches!(rx.try_recv(), Ok(Request::AssistantRender(job)) if job.id == id));
        app.receive_assistant_render(id, Ok(image(g)));
        let result = call(app, api::Command::PollOperation { id }).unwrap();
        assert_eq!(result.operation.unwrap().status, OperationStatus::Complete);
        assert_eq!(result.image_png.as_deref(), Some(&[42u8][..]));
        let Some(api::Data::Render(metadata)) = result.data else { panic!("missing render metadata") };
        (id, metadata)
    }

    #[test]
    fn the_same_render_anchors_multiple_edits_but_not_another_sheet_or_rotation() {
        let (mut app, rx, g) = setup();
        let doc = app.doc.as_mut().unwrap();
        doc.arrange.click(0, false, false);
        assert!(doc.arrange.duplicate());
        let (id, render) = finish(&mut app, &rx, g);
        let preview = |page, x| api::Command::Markups { request: Markups::Preview { item: Placement {
            settings: None, name: None, kind: Some("highlight".into()), preset: None, page, label: "image".into(), colour: None,
            anchor: PlacementAnchor::RenderPixels { render_id: render.render_id.clone(), points: vec![[x, 20.], [x + 20., 40.]] },
        } } };
        assert_eq!(call(&mut app, preview(2, 0.)).unwrap_err().code, ErrorCode::InvalidParameters);
        let stale = app.control_state().document;
        for x in [0., 50.] {
            let Some(api::Data::Markups(Reply::Previewed { preview: draft })) = call(&mut app, preview(1, x)).unwrap().data else { panic!("missing preview") };
            assert!(g.bounds.contains(draft.points[0][0], draft.points[0][1]));
            call(&mut app, api::Command::Markups { request: Markups::Commit { preview: draft.id } }).unwrap();
        }
        assert_eq!(app.doc.as_ref().unwrap().session.highlights().len(), 2);
        let outcome = app.execute_control(api::Request { command: preview(1, 90.), target: stale });
        assert_eq!(outcome.unwrap_err().code, ErrorCode::StaleDocument);
        let first = call(&mut app, api::Command::PollOperation { id }).unwrap().image_png.unwrap();
        let second = call(&mut app, api::Command::PollOperation { id }).unwrap().image_png.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(app.points_from_render(0, &render.render_id, vec![[f64::from(render.size_px[0]), f64::from(render.size_px[1])]]).unwrap(), vec![[g.bounds.right, g.bounds.top]]);
        assert!(app.points_from_render(0, &render.render_id, vec![[-1., 0.]]).is_err());
        app.doc.as_mut().unwrap().arrange.rotate(1);
        assert_eq!(call(&mut app, preview(1, 0.)).unwrap_err().code, ErrorCode::StaleDocument);
        assert!(call(&mut app, api::Command::PollOperation { id }).is_err());
    }

    #[test]
    fn renders_are_bounded_and_late_replies_do_not_replace_the_image() {
        let (mut app, rx, g) = setup();
        let pending = call(&mut app, command(1)).unwrap().operation.unwrap();
        let Ok(Request::AssistantRender(old_job)) = rx.try_recv() else { panic!("missing render job") };
        assert_eq!(call(&mut app, command(1)).unwrap_err().code, ErrorCode::Busy);
        app.doc.as_mut().unwrap().arrange.click(0, false, false);
        app.doc.as_mut().unwrap().arrange.rotate(1);
        let result = call(&mut app, api::Command::PollOperation { id: pending.id }).unwrap();
        assert_eq!(result.operation.unwrap().status, OperationStatus::Failed);
        assert!(old_job.cancelled.load(Ordering::Relaxed));
        let expired = call(&mut app, command(1)).unwrap().operation.unwrap();
        let Ok(Request::AssistantRender(expiring_job)) = rx.try_recv() else { panic!("missing render job") };
        app.control.operations.iter_mut().find(|op| op.operation.id == expired.id).unwrap().started -= operations::OPERATION_TIMEOUT;
        let result = call(&mut app, api::Command::PollOperation { id: expired.id }).unwrap();
        assert_eq!(result.operation.unwrap().error.unwrap().code, ErrorCode::Timeout);
        assert!(expiring_job.cancelled.load(Ordering::Relaxed));
        let (id, old) = finish(&mut app, &rx, g);
        app.receive_assistant_render(pending.id, Ok(image(g)));
        assert_eq!(app.control.renders.latest.as_ref().unwrap().id, id);
        for _ in 0..TRANSFORMS { finish(&mut app, &rx, g); }
        assert_eq!(app.control.renders.anchors.len(), TRANSFORMS);
        assert!(app.render_anchor(&old.render_id, 0).is_err());
        let active = app.control.renders.anchors.back_mut().unwrap();
        active.created -= ANCHOR_TTL;
        let key = active.id.clone();
        assert!(app.render_anchor(&key, 0).is_err());
        let last = app.control.renders.latest.as_mut().unwrap();
        last.created -= IMAGE_TTL;
        let id = last.id;
        assert_eq!(call(&mut app, api::Command::PollOperation { id }).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn page_delta_distinguishes_live_highlights_and_omitted_edits() {
        let (mut app, rx, g) = setup();
        let doc = app.doc.as_mut().unwrap();
        let quad = PdfBox { left: 100., bottom: 100., right: 130., top: 110. };
        doc.session.apply(Command::AddHighlights(vec![Highlight {
            key: None, page: 0, quads: vec![quad], color: [1., 1., 0.], comment: "live".into(), author: String::new(), snippet: String::new(),
        }]));
        let saved = Highlight { key: Some(crate::domain::AnnotKey { page: 0, index: 2 }), page: 0, quads: vec![quad], color: [1., 0., 0.], comment: "saved".into(), author: String::new(), snippet: String::new() };
        doc.session.load(vec![saved], vec![]);
        let id = doc.session.highlights().iter().find(|e| e.hl.key.is_some()).unwrap().uid;
        doc.session.apply(Command::Remove(id));
        doc.session.apply(Command::SetPageLabels(vec![Some("changed".into()), None, None]));
        let measure = markup_model::Markup::new(0, markup_model::MarkupKind::Length, markup_model::Geometry::Line { a: markup_model::Pt::new(80., 80.), b: markup_model::Pt::new(140., 80.) });
        doc.session.apply(Command::AddMeasure(Box::new(measure)));
        let render = call(&mut app, command(1)).unwrap().operation.unwrap();
        let Request::AssistantRender(job) = rx.try_recv().unwrap() else { panic!("missing render job") };
        assert_eq!(job.changes.adds.len(), 1);
        assert_eq!(job.changes.deletes, [crate::domain::AnnotKey { page: 0, index: 2 }]);
        assert!(job.changes.erasures.is_empty() && job.changes.measures.written.is_empty());
        app.receive_assistant_render(render.id, Ok(image(g)));
        let ready = call(&mut app, api::Command::PollOperation { id: render.id }).unwrap();
        let Some(api::Data::Render(data)) = ready.data else { panic!("missing render metadata") };
        assert_eq!(data.unsaved_not_shown, [RenderOmission::Measurements, RenderOmission::PageLabel]);
        assert!(ready.state.dirty && ready.state.can_undo);
    }

    #[test]
    fn including_unsaved_sends_this_pages_markups_and_measurements_to_draw() {
        let (mut app, rx, g) = setup();
        let doc = app.doc.as_mut().unwrap();
        let line = |page| markup_model::Markup::new(page, markup_model::MarkupKind::Length, markup_model::Geometry::Line { a: markup_model::Pt::new(80., 80.), b: markup_model::Pt::new(140., 80.) });
        doc.session.apply(Command::AddMeasure(Box::new(line(0))));
        doc.session.apply(Command::AddMeasure(Box::new(line(1))));
        doc.session.apply(Command::SetPageLabels(vec![Some("changed".into()), None, None]));
        let with_unsaved = api::Command::RenderPage { page: 1, region: None, from_render: None, dpi: Some(72.), include_unsaved: true };
        let render = call(&mut app, with_unsaved).unwrap().operation.unwrap();
        let Request::AssistantRender(job) = rx.try_recv().unwrap() else { panic!("missing render job") };
        assert_eq!(job.changes.measures.written.len(), 1, "only this page's");
        assert_eq!(job.changes.measures.written[0].page, 0);
        assert!(job.changes.page_labels.is_none() && job.changes.pins.is_none() && job.changes.erasures.is_empty());
        app.receive_assistant_render(render.id, Ok(image(g)));
        let ready = call(&mut app, api::Command::PollOperation { id: render.id }).unwrap();
        let Some(api::Data::Render(data)) = ready.data else { panic!("missing render metadata") };
        assert_eq!(data.unsaved_not_shown, [RenderOmission::PageLabel], "the measurement is drawn now");
        // Erasure safeguards are unchanged: no job at all.
        app.doc.as_mut().unwrap().session.apply(Command::Erase(crate::domain::Erasure { page: 0, region: vec![[80., 80.], [90., 80.], [90., 90.]], layer: None }));
        let refused = api::Command::RenderPage { page: 1, region: None, from_render: None, dpi: Some(72.), include_unsaved: true };
        assert_eq!(call(&mut app, refused).unwrap_err().code, ErrorCode::Unavailable);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn erasures_refuse_new_renders_and_invalidate_retained_or_in_flight_pixels() {
        let (mut app, rx, g) = setup();
        let (old, read) = finish(&mut app, &rx, g);
        // Another render has started while the earlier PNG is still retained.
        let active = call(&mut app, command(1)).unwrap().operation.unwrap().id;
        let Request::AssistantRender(job) = rx.try_recv().unwrap() else { panic!("missing render job") };
        let erase = |page| Command::Erase(crate::domain::Erasure {
            page, region: vec![[80., 80.], [90., 80.], [90., 90.]], layer: Some((42, 0)),
        });
        app.doc.as_mut().unwrap().session.apply(erase(1));
        assert!(call(&mut app, api::Command::PollOperation { id: old }).unwrap().image_png.is_some(), "another page doesn't invalidate the image");
        app.doc.as_mut().unwrap().session.apply(erase(0));
        assert_eq!(call(&mut app, command(1)).unwrap_err().code, ErrorCode::Unavailable);
        assert!(rx.try_recv().is_err(), "refusal schedules no render or save");
        for id in [old, active] {
            let poll = call(&mut app, api::Command::PollOperation { id }).unwrap();
            assert!(poll.data.is_none() && poll.image_png.is_none());
            assert_eq!(poll.operation.unwrap().error.unwrap().code, ErrorCode::Unavailable);
        }
        assert!(job.cancelled.load(Ordering::Relaxed));
        app.receive_assistant_render(active, Ok(image(g)));
        assert!(app.control.renders.latest.is_none());
        assert!(app.render_anchor(&read.render_id, 0).is_ok(), "transform contains no erased pixels");
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert!(call(&mut app, api::Command::PollOperation { id: old }).unwrap().image_png.is_none(), "undo doesn't restore the retained PNG");
        let (after_undo, _) = finish(&mut app, &rx, g);
        // A transient erasure between polls also invalidates captured pixels.
        app.doc.as_mut().unwrap().session.apply(erase(0));
        assert!(app.doc.as_mut().unwrap().session.undo());
        let poll = call(&mut app, api::Command::PollOperation { id: after_undo }).unwrap();
        assert!(poll.image_png.is_none());
        assert_eq!(poll.operation.unwrap().error.unwrap().code, ErrorCode::Unavailable);
    }
}
