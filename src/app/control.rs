//! Control adapter - runs control requests on the UI thread.
//!
//! Drains the bounded control queue each frame and maps requests onto the normal
//! app operations (actions, Session, Arrangement, worker requests). Never bypasses
//! session/signature edit guards; transports never touch the document directly.
//! Assistant renders return PNG attachments separately from read metadata.
//!
//! PATH: src/app/control.rs
//! CONSUMED BY: App frame loop (src/app/mod.rs); requests arrive from src/mcp
use super::*;
mod demo;
mod operations;
mod reads;
mod scale;
mod render;
mod findings;
mod layers;
mod markups;
mod pins;
mod sheets;
mod tools;
mod vectors;
mod views;
use crate::control::{self as api, DocumentRevision, DocumentTarget, Error, ErrorCode};
use operations::{Pending, Wait};
use views::checked_rect;

pub(super) struct Control {
    #[cfg(feature = "mcp")]
    pub(super) server: Option<crate::mcp::Server>,
    #[cfg(feature = "mcp")]
    pub(super) port: u16,
    pub(super) client: api::Client,
    inbox: api::Inbox,
    operations: Vec<Pending>,
    next_operation: u64,
    renders: render::Renders,
    demo: Option<crate::demo::Player>,
    pub(super) findings_enabled: bool,
    draft: Option<markups::Draft>,
    next_preview: u64,
    verified_scale: Option<scale::Proposal>,
    failed_scale_check: Option<(DocumentTarget, u32, api::page_scale::AxisRatios)>,
    next_scale: u64,
    replay: api::replay::ReplayCache,
    instance: String,
}

impl Control {
    #[cfg(feature = "mcp")]
    pub(in crate::app) fn revoke(&mut self) {
        self.server = None;
        self.findings_enabled = false;
        self.draft = None;
        self.verified_scale = None;
        self.failed_scale_check = None;
        self.revoke_renders();
        if let Some(player) = &mut self.demo {
            player.cancel();
        }
    }
    pub(super) fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        let (client, inbox) = api::channel(move || ctx.request_repaint());
        static INSTANCE: AtomicU64 = AtomicU64::new(1);
        let instance = format!(
            "{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros(),
            INSTANCE.fetch_add(1, Ordering::Relaxed)
        );
        Self {
            client,
            inbox,
            instance,
            operations: Vec::new(),
            next_operation: 0,
            renders: Default::default(),
            demo: None,
            findings_enabled: false,
            draft: None,
            next_preview: 1,
            verified_scale: None,
            failed_scale_check: None,
            next_scale: 1,
            replay: Default::default(),
            #[cfg(feature = "mcp")]
            server: None,
            #[cfg(feature = "mcp")]
            port: 47831,
        }
    }
}

impl App {
    #[cfg(feature = "mcp")]
    pub(super) fn start_mcp(&mut self) {
        match crate::mcp::Server::start(self.control_client(), self.control.port) {
            Ok(server) => self.control.server = Some(server),
            Err(error) => self.toast(format!("Could not enable MCP: {error}")),
        }
    }
    pub fn control_client(&self) -> api::Client {
        self.control.client.clone()
    }

    pub fn control_state(&self) -> api::State {
        let document = self.doc.as_ref().map(|doc| DocumentTarget {
            instance: self.control.instance.clone(),
            generation: doc.generation,
            revision: DocumentRevision {
                edits: doc.session.revision(),
                arrangement: doc.arrange.revision(),
                file: format!("{:016x}", doc.snapshot.file()),
            },
        });
        api::State {
            instance: self.control.instance.clone(),
            document,
            path: self
                .doc
                .as_ref()
                .map(|d| d.path.to_string_lossy().into_owned()),
            pages: self.doc.as_ref().map_or(0, |d| d.arrange.len()),
            current_page: if self.doc.is_some() {
                self.current_page + 1
            } else {
                0
            },
            zoom: self.zoom,
            scroll: [self.scroll_offset.x, self.scroll_offset.y],
            viewport: [
                self.viewer_rect.width().max(0.0),
                self.viewer_rect.height().max(0.0),
            ],
            findings_enabled: self.control.findings_enabled,
            dirty: self.has_unsaved_work(),
            busy: self.lifecycle.status() != Status::Idle,
            view_ready: self.view_is_sharp()
                && self.scroll_x.is_none()
                && self.scroll_y.is_none()
                && self.zoom_anchor.is_none()
                && !self.fit_requested,
            palette_open: self.palette.open,
            active_tool: self.held_tool().map(|k| k.stored()),
            active_layer: self.doc.as_ref().map(|d| d.session.active_layer().to_nm()),
            selected: self
                .picked_rows()
                .into_iter()
                .map(|row| match row {
                    quantities::RowId::Measure(id) => id.to_nm(),
                    quantities::RowId::Note(id) | quantities::RowId::Drawing(id) => id.to_string(),
                })
                .chain(self.pins.selected.iter().cloned())
                .collect(),
            search_query: self.search.query.clone(),
            search_complete: self.search.done,
            can_undo: self
                .doc
                .as_ref()
                .is_some_and(|d| d.session.can_undo() || d.arrange.can_undo()),
            can_redo: self
                .doc
                .as_ref()
                .is_some_and(|d| d.session.can_redo() || d.arrange.can_redo()),
        }
    }

    pub(super) fn drain_control(&mut self) {
        self.refresh_operations();
        // A bounded amount per frame leaves input and drawing responsive.
        for _ in 0..8 {
            let Some(envelope) = self.control.inbox.next() else {
                break;
            };
            if envelope.can_start() {
                let result = self.execute_control(envelope.request.clone());
                envelope.finish(result);
            }
        }
    }

    pub(super) fn execute_control(&mut self, request: api::Request) -> api::Result {
        if self
            .control
            .demo
            .as_ref()
            .is_some_and(crate::demo::Player::running)
            && !matches!(
                request.command,
                api::Command::Inspect
                    | api::Command::DemoStatus
                    | api::Command::CancelDemo
                    | api::Command::PollOperation { .. }
            )
        {
            return Err(Error::new(
                ErrorCode::Busy,
                "Cancel the active demo before issuing commands",
            ));
        }
        if let api::Command::Once { key, write } = request.command {
            let inner = api::Request {
                command: *write,
                target: request.target,
            };
            let fingerprint = api::replay::fingerprint(&key, &inner)?;
            if let Some(response) = self.control.replay.lookup(&key, &fingerprint)? {
                return Ok(response);
            }
            let response = self.execute_control(inner)?;
            self.control
                .replay
                .remember(key, fingerprint, response.clone());
            return Ok(response);
        }
        if let Some(target) = &request.target {
            if self.control_state().document.as_ref() != Some(target) {
                return Err(Error::new(
                    ErrorCode::StaleDocument,
                    "The document or its contents changed; inspect it again",
                ));
            }
        }
        if let api::Command::Sequence { steps } = request.command {
            return self.control_sequence(steps, request.target);
        }
        self.control_dispatch(request)
    }

    /// Runs steps in order, threading each step's resulting target into the next so a
    /// caller needs no round trip per edit. Every step passes the usual guards.
    fn control_sequence(&mut self, steps: Vec<api::Command>, target: Option<DocumentTarget>) -> api::Result {
        if target.is_none() {
            return Err(invalid("A document target from inspect is required for this operation"));
        }
        if steps.is_empty() || steps.len() > 64 {
            return Err(invalid("A sequence takes 1 to 64 steps"));
        }
        if steps.iter().any(|s| matches!(s, api::Command::Sequence { .. } | api::Command::Once { .. } | api::Command::Open { .. } | api::Command::RunDemo { .. })) {
            return Err(invalid("sequence, once, open and run_demo cannot be steps of a sequence"));
        }
        let (mut results, mut error, mut operation, mut image_png) = (Vec::with_capacity(steps.len()), None, None, None);
        for command in steps {
            match self.execute_control(api::Request { command, target: self.control_state().document }) {
                Ok(response) => {
                    results.push(response.data);
                    image_png = response.image_png.or(image_png);
                    if response.operation.as_ref().is_some_and(|o| o.status == api::OperationStatus::Pending) {
                        operation = response.operation;
                        break;
                    }
                }
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        Ok(api::Response {
            state: self.control_state(),
            data: Some(api::Data::Sequence { completed: results.len(), results, error }),
            operation,
            image_png,
        })
    }

    fn control_dispatch(&mut self, request: api::Request) -> api::Result {
        use api::Command as C;
        if requires_target(&request.command) && request.target.is_none() {
            return Err(invalid(
                "A document target from inspect is required for this operation",
            ));
        }
        let mut data = None;
        let mut operation = None;
        let mut image_png = None;
        match request.command {
            C::Inspect => {}
            C::Sequence { .. } => unreachable!("sequences are unrolled before dispatch"),
            C::Markups { request } => data = Some(self.control_markups(request)?),
            C::Vectors { request } => data = Some(self.control_vectors(request)?),
            C::Layers { request } => data = Some(self.control_layers_area(request)?),
            C::Sheets { request } => data = Some(self.control_sheets(request)?),
            C::Pins { request } => data = Some(self.control_pins(request)?),
            C::RememberPdfFinding { page, point, label, note, source } => {
                data = Some(self.remember_pdf_finding(page, point, label, note, source)?);
            }
            C::ListPdfFindings { page, offset } => data = Some(self.list_pdf_findings(page, offset)?),
            C::Once { .. } => unreachable!("replay wrapper is handled before target validation"),
            C::RunDemo { script } => {
                self.control_start_demo(script)?;
                data = Some(api::Data::Demo(
                    self.control.demo.as_ref().map(|p| p.progress.clone()),
                ));
            }
            C::CancelDemo => {
                if let Some(player) = &mut self.control.demo {
                    player.cancel();
                }
                data = Some(api::Data::Demo(
                    self.control.demo.as_ref().map(|p| p.progress.clone()),
                ));
            }
            C::DemoStatus => {
                data = Some(api::Data::Demo(
                    self.control.demo.as_ref().map(|p| p.progress.clone()),
                ));
            }
            C::PollOperation { id } => {
                self.refresh_operations();
                if let Some(render) = self.control.renders.latest.as_ref().filter(|r| r.id == id) {
                    data = Some(api::Data::Render(render.metadata.clone()));
                    image_png = Some(render.png.clone());
                    operation = Some(api::Operation { id, status: api::OperationStatus::Complete, error: None });
                } else {
                    let pending = self.control.operations.iter().find(|p| p.operation.id == id)
                        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Operation is no longer in the recent history"))?;
                    if matches!(pending.wait, Wait::Render) && pending.operation.status == api::OperationStatus::Complete {
                        return Err(Error::new(ErrorCode::NotFound, "Render image expired or was superseded; render the sheet again"));
                    }
                    operation = Some(pending.operation.clone());
                }
            }
            C::RenderPage { page, region, from_render, dpi, include_unsaved } => {
                operation = Some(self.control_render(page, region, from_render, dpi, include_unsaved)?);
            }
            C::GoToPage { page } => {
                self.control_idle()?;
                self.control_page(page)?;
                self.go_to_page(page as usize - 1);
            }
            C::ListPages => {
                let doc = self.control_document()?;
                data = Some(api::Data::Pages(
                    doc.arrange
                        .sheets()
                        .iter()
                        .enumerate()
                        .map(|(position, sheet)| api::Page {
                            position: position + 1,
                            file_page: sheet.page() + 1,
                            label: doc
                                .session
                                .page_labels()
                                .get(sheet.page())
                                .cloned()
                                .flatten(),
                            size: arrange::sheet_size(doc, position)
                                .map_or([0.0, 0.0], |s| [s.x, s.y]),
                            turns: sheet.turns(),
                        })
                        .collect(),
                ));
            }
            C::Open { path } => {
                self.control_idle()?;
                if self.has_unsaved_work() {
                    return Err(Error::new(
                        ErrorCode::NeedsConfirmation,
                        "Save or resolve unsaved work in the app before opening another file",
                    ));
                }
                if self.has_unsealed_drafts() {
                    return Err(Error::new(
                        ErrorCode::NeedsConfirmation,
                        "Finish or discard the signature drafts in the app before opening another file",
                    ));
                }
                let path = checked_path(&path, true)?;
                self.control.operation_slot()?;
                self.open(path);
                operation = Some(self.control.begin(Wait::Open, self.generation));
            }
            C::Save | C::SaveAs { .. } => {
                self.control_editable()?;
                let generation = self.generation;
                let overwrite = !matches!(
                    request.command,
                    C::SaveAs {
                        overwrite: false,
                        ..
                    }
                );
                let target = match request.command {
                    C::SaveAs { path, overwrite } => {
                        let path = checked_path(&path, false)?;
                        if path.exists() && !overwrite {
                            return Err(Error::new(ErrorCode::NeedsConfirmation, "Destination exists; set overwrite explicitly or choose another path"));
                        }
                        Some(path)
                    }
                    _ => {
                        if self.doc.as_ref().is_some_and(|d| self.is_untitled(&d.path)) {
                            return Err(invalid(
                                "An untitled document needs save_as with an explicit destination",
                            ));
                        }
                        None
                    }
                };
                self.control.operation_slot()?;
                self.save_to_checked(target, overwrite);
                if self.lifecycle.status() == Status::Saving {
                    operation = Some(self.control.begin(Wait::Save, generation));
                } else if self.has_unsaved_work() {
                    return Err(Error::new(ErrorCode::Failed, "The save could not start"));
                }
            }
            C::ReadText {
                page,
                detail,
                region,
                offset,
                limit,
            } => {
                let options = api::text::Options {
                    detail,
                    region: region.map(checked_rect).transpose()?,
                    offset,
                    limit,
                };
                (data, operation) = self.control_read_text(page, options)?;
            }
            C::ListAnnotations {
                page,
                region,
                offset,
                limit,
            } => {
                data = Some(self.control_annotations(page, region, offset, limit)?);
            }
            C::ListLayers => {
                self.want_measurements();
                data = Some(self.control_layers()?);
            }
            C::CreateLayer { name } => {
                checked_name(&name)?;
                self.control_measurements()?;
                let doc = self.doc.as_mut().unwrap();
                let (command, id) = crate::layering::add(&doc.session, &name);
                doc.session.apply(command);
                data = Some(api::Data::Identifiers(vec![id.to_nm()]));
            }
            C::RenameLayer { id, name } => {
                checked_name(&name)?;
                self.control_measurements()?;
                let id = self.control_layer(&id)?;
                let doc = self.doc.as_mut().unwrap();
                let mut layers = doc.session.layers().clone();
                if !layers.rename(id, &name) {
                    return Err(invalid("Layer cannot be renamed to that name"));
                }
                doc.session.apply(Command::SetLayers(layers));
            }
            C::SelectLayer { id } => {
                self.control_measurements()?;
                let id = self.control_layer(&id)?;
                self.doc.as_mut().unwrap().session.set_active_layer(id);
            }
            C::GetPageScale { page } => data = Some(self.control_get_scale(page)?),
            C::VerifyPageScale { page, calibration, checks, tolerance_percent } => {
                data = Some(self.control_verify_scale(page, calibration, checks, tolerance_percent)?);
            }
            C::SetPageScale { page, verification_id } => data = Some(self.control_set_scale(page, &verification_id)?),
            C::SetUnverifiedPageScale { page, horizontal, vertical } => data = Some(self.control_set_printed_scale(page, horizontal, vertical)?),
            C::SetPageLabel { page, label } => {
                self.control_editable()?;
                let sheet = self.control_page(page)?;
                if let Some(label) = &label {
                    if label.len() > 1024 {
                        return Err(invalid("Page label is too long"));
                    }
                }
                let doc = self.doc.as_mut().unwrap();
                let file_page = doc.sheet_page(sheet).unwrap();
                let mut labels = doc.session.page_labels().to_vec();
                labels.resize(doc.sizes.len(), None);
                labels[file_page] = label;
                doc.session.apply(Command::SetPageLabels(labels));
            }
            C::InsertBlankPage { at, size } => {
                self.control_editable()?;
                if at == 0
                    || at as usize > self.control_document()?.arrange.len() + 1
                    || size
                        .iter()
                        .any(|v| !v.is_finite() || !(1.0..=14400.0).contains(v))
                {
                    return Err(invalid(
                        "Invalid insertion position or page size in PDF points",
                    ));
                }
                self.sheets_mut(|a| {
                    a.insert_blank(at as usize - 1, size);
                });
            }
            C::ListTools => data = Some(self.control_tools()),
            C::ToolSchema => {
                data = Some(api::Data::ToolSchema(
                    serde_json::from_str(&super::tools::Tools::schema_json())
                        .map_err(|e| Error::new(ErrorCode::Failed, e.to_string()))?,
                ))
            }
            C::SavePreset(spec) => {
                let preset = api::markups::PresetRef { name: spec.name.trim().into(), group: spec.group.trim().into() };
                let placeable = self.control_configure_tool(spec.name, spec.group, spec.kind.clone(), spec.settings, spec.replace)?;
                data = Some(api::Data::SavedPreset { preset, kind: spec.kind, placeable });
            }
            C::ConfigureTool {
                name,
                group,
                kind,
                settings,
                replace,
            } => {
                self.control_configure_tool(name, group, kind, settings, replace)?;
                data = Some(self.control_tools());
            }
            C::SelectTool { kind } => {
                self.control_idle()?;
                self.control_document()?;
                self.control_select_tool(&kind)?;
            }
            C::SelectSavedTool { name, group } => {
                self.control_idle()?;
                self.control_document()?;
                self.control_select_saved(&name, &group)?;
            }
            C::SetZoom { zoom } => {
                self.control_idle()?;
                self.control_document()?;
                if !zoom.is_finite() || !(ZOOMS[0]..=ZOOMS[ZOOMS.len() - 1]).contains(&zoom) {
                    return Err(invalid("Zoom must be between 0.05 and 8.0"));
                }
                self.zoom_mode = ZoomMode::Custom;
                self.fit_requested = false;
                self.change_zoom(zoom, None);
            }
            C::Pan { delta } => {
                self.control_idle()?;
                self.control_document()?;
                if delta
                    .iter()
                    .any(|v| !v.is_finite() || v.abs() > 1_000_000.0)
                {
                    return Err(invalid("Pan delta must be finite logical pixels"));
                }
                self.zoom_anchor = None;
                self.scroll_x = Some(self.scroll_x.unwrap_or(self.scroll_offset.x) + delta[0]);
                self.scroll_y = Some(self.scroll_y.unwrap_or(self.scroll_offset.y) + delta[1]);
            }
            C::CentreOn { page, point } => {
                self.control_idle()?;
                self.control_centre(page, point)?;
            }
            C::ZoomToRegion { page, region } => {
                self.control_idle()?;
                self.control_region(page, region)?;
            }
            C::Find { query } => {
                self.control_idle()?;
                self.control_document()?;
                if query.is_empty() || query.len() > 4096 {
                    return Err(invalid("Search needs between 1 and 4096 bytes of text"));
                }
                self.control.operation_slot()?;
                self.search.query = query;
                self.start_search();
                operation = Some(
                    self.control
                        .begin(Wait::Search(self.search.id), self.generation),
                );
            }
            C::SearchResults { offset, limit } => {
                data = Some(self.control_search_results(offset, limit)?);
            }
            C::GoToResult { result } => {
                self.control_idle()?;
                if result == 0 || result as usize > self.search.hits.len() {
                    return Err(invalid("Search result is outside the result list"));
                }
                let hit = &self.search.hits[result as usize - 1];
                if self
                    .control_document()?
                    .first_sheet_showing(hit.page)
                    .is_none()
                {
                    return Err(Error::new(
                        ErrorCode::Unavailable,
                        "The matching page is no longer displayed",
                    ));
                }
                self.go_to_hit(result as usize - 1);
            }
            C::Invoke { action } => self.control_invoke(action)?,
            C::PaletteQuery { query } => {
                if !self.palette.open || query.len() > 4096 {
                    return Err(invalid(
                        "Open the palette first and use a query of at most 4096 bytes",
                    ));
                }
                self.palette.set_query(query);
            }
            C::PaletteChoose { label } => {
                self.control_editable()?;
                self.choose_palette_label(&label).map_err(invalid)?;
            }
            C::AddHighlight { page, quads, comment, color } => {
                data = Some(self.control_highlights(vec![api::HighlightPlacement { page, quads }], comment, color)?);
            }
            C::AddHighlights { placements, comment, color } => {
                data = Some(self.control_highlights(placements, comment, color)?);
            }
            C::EditNote { id, comment } => {
                self.control_editable()?;
                if comment.len() > 100000 {
                    return Err(invalid("Note is too long"));
                }
                let doc = self.doc.as_mut().unwrap();
                let color = doc
                    .session
                    .highlight(id)
                    .map(|h| h.hl.color)
                    .or_else(|| doc.session.markup(id).map(|m| m.markup.color))
                    .ok_or_else(|| Error::new(ErrorCode::NotFound, "Annotation ID not found"))?;
                doc.session.apply(Command::EditNote {
                    uid: id,
                    comment,
                    color,
                });
            }
        }
        self.ctx.request_repaint();
        Ok(api::Response {
            state: self.control_state(),
            data,
            operation,
            image_png,
        })
    }

    /// Validate every placement before handing one command to Session (one undo).
    fn control_highlights(&mut self, placements: Vec<api::HighlightPlacement>, comment: String, color: [f32; 3]) -> Result<api::Data, Error> {
        self.control_editable()?;
        if placements.is_empty() || placements.len() > 128 || placements.iter().map(|p| p.quads.len()).sum::<usize>() > 2048
            || comment.len().saturating_mul(placements.len()) > 100000 || color.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) {
            return Err(invalid("Invalid highlights: maximum 128 placements, 2048 quads and 100000 total note bytes; RGB must be in [0,1]"));
        }
        let doc = self.control_document()?;
        let mut highlights = Vec::with_capacity(placements.len());
        for p in placements {
            if p.quads.is_empty() { return Err(invalid("Each highlight needs visible quads")); }
            let sheet = self.control_page(p.page)?;
            let bounds = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Page geometry has not loaded"))?.bounds;
            let quads = p.quads.into_iter().map(checked_rect).collect::<Result<Vec<_>,_>>()?;
            if quads.iter().any(|q| !bounds.contains(q.left,q.bottom) || !bounds.contains(q.right,q.top)) {
                return Err(invalid("Highlight is outside page bounds"));
            }
            highlights.push(Highlight { key: None, page: doc.sheet_page(sheet).unwrap(), quads, color, comment: comment.clone(), author: self.author.clone(), snippet: String::new() });
        }
        let ids = self.doc.as_mut().unwrap().session.apply(Command::AddHighlights(highlights));
        Ok(api::Data::Identifiers(ids.iter().map(u64::to_string).collect()))
    }

    fn control_document(&self) -> std::result::Result<&Doc, Error> {
        self.doc
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Unavailable, "No document is open"))
    }
    fn control_idle(&self) -> std::result::Result<(), Error> {
        if self.lifecycle.status() != Status::Idle || self.compare.is_some() {
            Err(Error::new(
                ErrorCode::Busy,
                "The app is opening, saving, unavailable or comparing documents",
            ))
        } else {
            Ok(())
        }
    }
    fn control_editable(&self) -> std::result::Result<(), Error> {
        self.control_idle()?;
        if !self.control_document()?.session.can_edit() {
            return Err(Error::new(ErrorCode::Busy, "Editing is currently blocked"));
        }
        Ok(())
    }
    fn control_page(&self, page: u32) -> std::result::Result<usize, Error> {
        if page == 0 || page as usize > self.control_document()?.arrange.len() {
            Err(invalid("Page is outside the displayed document"))
        } else {
            Ok(page as usize - 1)
        }
    }
    fn control_measurements(&mut self) -> std::result::Result<(), Error> {
        self.control_editable()?;
        self.control_measurements_ready()
    }
    fn control_measurements_ready(&mut self) -> std::result::Result<(), Error> {
        self.want_measurements();
        match &self.control_document()?.measurements {
            MeasureRead::Ready => Ok(()),
            MeasureRead::Failed(message) => Err(Error::new(ErrorCode::Failed, message.clone())),
            _ => Err(Error::new(
                ErrorCode::Busy,
                "Layers and measurements are loading; inspect and retry",
            )),
        }
    }
    fn control_layer(&self, id: &str) -> std::result::Result<markup_model::LayerId, Error> {
        let id = markup_model::LayerId::from_nm(id).ok_or_else(|| invalid("Invalid layer ID"))?;
        if self.control_document()?.session.layers().get(id).is_none() {
            return Err(Error::new(ErrorCode::NotFound, "Layer ID not found"));
        }
        Ok(id)
    }
    fn control_layers(&self) -> std::result::Result<api::Data, Error> {
        let doc = self.control_document()?;
        Ok(api::Data::Layers(
            doc.session
                .layers()
                .layers()
                .iter()
                .map(|l| api::Layer {
                    id: l.id.to_nm(),
                    name: l.name.clone(),
                    path: doc.session.layers().path(l.id),
                    visible: l.visible,
                    locked: l.locked,
                    active: doc.session.active_layer() == l.id,
                })
                .collect(),
        ))
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidParameters, message)
}
fn checked_name(name: &str) -> std::result::Result<(), Error> {
    if name.trim().is_empty() || name.len() > 256 {
        Err(invalid("Name must be nonempty and at most 256 bytes"))
    } else {
        Ok(())
    }
}
fn checked_path(path: &str, existing: bool) -> std::result::Result<PathBuf, Error> {
    let path = PathBuf::from(path);
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        return Err(invalid("Use an absolute PDF path"));
    }
    if existing {
        return path
            .canonicalize()
            .map_err(|e| Error::new(ErrorCode::NotFound, e.to_string()));
    }
    if !path.parent().is_some_and(|p| p.is_dir()) {
        return Err(invalid("Destination directory does not exist"));
    }
    Ok(path)
}
fn requires_target(command: &api::Command) -> bool {
    match command {
        api::Command::Markups { request } => return request.requires_target(),
        api::Command::Vectors { request } => return request.mutates(),
        api::Command::Layers { request } => return request.mutates(),
        api::Command::Sheets { request } => return request.mutates(),
        api::Command::Pins { request } => return request.mutates(),
        _ => {}
    }
    matches!(
        command,
        api::Command::RememberPdfFinding { .. } | api::Command::ListPdfFindings { .. } | api::Command::RenderPage { .. }
            | api::Command::Save
            | api::Command::SaveAs { .. }
            | api::Command::CreateLayer { .. }
            | api::Command::RenameLayer { .. }
            | api::Command::SelectLayer { .. }
            | api::Command::VerifyPageScale { .. }
            | api::Command::SetPageScale { .. }
            | api::Command::SetUnverifiedPageScale { .. }
            | api::Command::SetPageLabel { .. }
            | api::Command::InsertBlankPage { .. }
            | api::Command::AddHighlights { .. }
            | api::Command::AddHighlight { .. }
            | api::Command::EditNote { .. }
            | api::Command::Invoke {
                action: api::Action::Undo | api::Action::Redo
            }
            | api::Command::PaletteChoose { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::app_with_a_document;
    use super::*;
    #[test]
    fn replayed_writes_are_not_reapplied_even_with_the_original_stale_target() {
        let (mut app, _) = app_with_a_document();
        let target = app.control_state().document;
        let request = api::Request {
            command: api::Command::Once {
                key: "insert-1".into(),
                write: Box::new(api::Command::InsertBlankPage {
                    at: 2,
                    size: [300.0, 400.0],
                }),
            },
            target: target.clone(),
        };
        let first = app.execute_control(request.clone()).unwrap();
        app.execute_control(request).unwrap();
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 4);
        assert_eq!(app.control_state().document, first.state.document);
        let conflict = api::Request {
            command: api::Command::Once {
                key: "insert-1".into(),
                write: Box::new(api::Command::InsertBlankPage {
                    at: 3,
                    size: [300.0, 400.0],
                }),
            },
            target,
        };
        assert_eq!(
            app.execute_control(conflict).unwrap_err().code,
            ErrorCode::InvalidParameters
        );
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 4);
    }
    #[test]
    fn replay_history_is_bounded_and_transient_errors_can_be_retried() {
        let (mut app, _) = app_with_a_document();
        let command = api::Command::Once {
            key: "layer-1".into(),
            write: Box::new(api::Command::CreateLayer {
                name: "Walls".into(),
            }),
        };
        assert_eq!(
            run(&mut app, command.clone()).unwrap_err().code,
            ErrorCode::Busy
        );
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        run(&mut app, command).unwrap();
        for i in 0..65 {
            run(
                &mut app,
                api::Command::Once {
                    key: format!("label-{i}"),
                    write: Box::new(api::Command::SetPageLabel {
                        page: 1,
                        label: Some(i.to_string()),
                    }),
                },
            )
            .unwrap();
        }
        assert!(app
            .control
            .replay
            .lookup("layer-1", b"any")
            .unwrap()
            .is_none());
    }
    #[test]
    fn navigation_uses_the_live_app_and_rejects_replaced_documents() {
        let (mut app, _) = app_with_a_document();
        let target = app.control_state().document;
        let state = app
            .execute_control(api::Request {
                command: api::Command::GoToPage { page: 3 },
                target: target.clone(),
            })
            .unwrap();
        assert_eq!(state.state.current_page, 3);
        app.doc.as_mut().unwrap().generation += 1;
        assert_eq!(
            app.execute_control(api::Request {
                command: api::Command::GoToPage { page: 1 },
                target
            })
            .unwrap_err()
            .code,
            ErrorCode::StaleDocument
        );
        assert_eq!(app.current_page, 2);
    }
    #[test]
    fn queued_work_is_cancelled_when_the_client_drops_it() {
        let (mut app, _) = app_with_a_document();
        let ticket = app
            .control_client()
            .submit(
                api::Request {
                    command: api::Command::GoToPage { page: 3 },
                    target: None,
                },
                Duration::from_secs(1),
            )
            .unwrap();
        drop(ticket);
        app.drain_control();
        assert_eq!(app.current_page, 0);
    }

    fn run(app: &mut App, command: api::Command) -> api::Result {
        app.execute_control(api::Request {
            command,
            target: app.control_state().document,
        })
    }

    #[test]
    fn signature_protected_documents_refuse_writes_but_stay_readable() {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().session.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
        let blocked = [
            api::Command::SetPageLabel { page: 1, label: Some("Test".into()) },
            api::Command::InsertBlankPage { at: 1, size: [300.0, 400.0] },
            api::Command::Save,
        ];
        for command in blocked {
            assert!(run(&mut app, command).is_err());
        }
        let doc = app.doc.as_ref().unwrap();
        assert!(!doc.session.is_dirty() && !doc.arrange.can_undo());
        assert!(matches!(app.lifecycle.status(), Status::Idle));
        run(&mut app, api::Command::ListPages).unwrap();
        run(&mut app, api::Command::GoToPage { page: 1 }).unwrap();
    }

    #[test]
    fn a_sequence_threads_targets_and_stops_at_the_first_error() {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        let label = |page, text: &str| api::Command::SetPageLabel { page, label: Some(text.into()) };
        // Two edits from one starting target: without threading the second would be stale.
        let done = run(&mut app, api::Command::Sequence { steps: vec![label(1, "A-100"), label(2, "A-101"), api::Command::ListPages] }).unwrap();
        let Some(api::Data::Sequence { completed, results, error }) = done.data else { panic!("missing sequence") };
        assert_eq!((completed, results.len()), (3, 3));
        assert!(error.is_none() && matches!(results[2], Some(api::Data::Pages(_))));
        assert_eq!(app.doc.as_ref().unwrap().session.page_labels()[1].as_deref(), Some("A-101"));
        assert_eq!(done.state.document, app.control_state().document);
        // A failing step keeps earlier steps and skips later ones.
        let stopped = run(&mut app, api::Command::Sequence { steps: vec![label(1, "B-1"), label(99, "nope"), label(2, "B-2")] }).unwrap();
        let Some(api::Data::Sequence { completed, error, .. }) = stopped.data else { panic!("missing sequence") };
        assert_eq!(completed, 1);
        assert_eq!(error.unwrap().code, ErrorCode::InvalidParameters);
        let labels = app.doc.as_ref().unwrap().session.page_labels();
        assert_eq!((labels[0].as_deref(), labels[1].as_deref()), (Some("B-1"), Some("A-101")));
        // Guards: a target is required, and wrappers cannot nest.
        let no_target = app.execute_control(api::Request { command: api::Command::Sequence { steps: vec![api::Command::ListPages] }, target: None });
        assert_eq!(no_target.unwrap_err().code, ErrorCode::InvalidParameters);
        let nested = run(&mut app, api::Command::Sequence { steps: vec![api::Command::Sequence { steps: vec![api::Command::ListPages] }] });
        assert_eq!(nested.unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn labels_layers_and_blank_pages_use_normal_history_and_stale_guards() {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        let old = app.control_state().document;
        run(
            &mut app,
            api::Command::SetPageLabel {
                page: 2,
                label: Some("A-101".into()),
            },
        )
        .unwrap();
        assert_eq!(
            app.doc.as_ref().unwrap().session.page_labels()[1].as_deref(),
            Some("A-101")
        );
        assert!(app.has_unsaved_work());
        let stale = app.execute_control(api::Request {
            command: api::Command::SetPageLabel {
                page: 2,
                label: None,
            },
            target: old,
        });
        assert_eq!(stale.unwrap_err().code, ErrorCode::StaleDocument);
        run(
            &mut app,
            api::Command::Invoke {
                action: api::Action::Undo,
            },
        )
        .unwrap();
        assert!(app.doc.as_ref().unwrap().session.page_labels()[1].is_none());
        assert!(!app.has_unsaved_work());
        run(
            &mut app,
            api::Command::Invoke {
                action: api::Action::Redo,
            },
        )
        .unwrap();
        let layer = run(
            &mut app,
            api::Command::CreateLayer {
                name: "Walls".into(),
            },
        )
        .unwrap();
        let Some(api::Data::Identifiers(ids)) = layer.data else {
            panic!("missing layer ID")
        };
        run(
            &mut app,
            api::Command::RenameLayer {
                id: ids[0].clone(),
                name: "Structure".into(),
            },
        )
        .unwrap();
        run(&mut app, api::Command::SelectLayer { id: ids[0].clone() }).unwrap();
        assert_eq!(
            app.doc
                .as_ref()
                .unwrap()
                .session
                .layers()
                .name(app.doc.as_ref().unwrap().session.active_layer()),
            "Structure"
        );
        run(
            &mut app,
            api::Command::InsertBlankPage {
                at: 2,
                size: [300.0, 400.0],
            },
        )
        .unwrap();
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 4);
        assert_eq!(
            arrange::sheet_size(app.doc.as_ref().unwrap(), 1),
            Some(vec2(300.0, 400.0))
        );
    }

    #[test]
    fn configured_tools_can_be_selected_through_the_visible_quick_access_menu() {
        let (mut app, _) = app_with_a_document();
        app.tools = super::super::tools::Tools::default();
        let config = || api::Command::ConfigureTool {
            name: "Demo pen".into(),
            group: "Demo".into(),
            kind: "draw.pen".into(),
            settings: Some(serde_json::json!({"style":{"width":3.0,"stroke":[0.1,0.2,0.3]}})),
            replace: false,
        };
        run(&mut app, config()).unwrap();
        assert_eq!(
            run(&mut app, config()).unwrap_err().code,
            ErrorCode::NeedsConfirmation
        );
        run(
            &mut app,
            api::Command::Invoke {
                action: api::Action::QuickAccess,
            },
        )
        .unwrap();
        run(
            &mut app,
            api::Command::PaletteQuery {
                query: "Demo pen".into(),
            },
        )
        .unwrap();
        run(
            &mut app,
            api::Command::PaletteChoose {
                label: "Demo pen".into(),
            },
        )
        .unwrap();
        assert_eq!(app.control_state().active_tool.as_deref(), Some("draw.pen"));
        assert_eq!(
            app.tools
                .settings(super::super::tools::ToolKey::Draw(MarkupKind::Pen))
                .style
                .width,
            3.0
        );
        assert!(!app.palette.open);
        assert!(run(
            &mut app,
            api::Command::ConfigureTool {
                name: "Bad".into(),
                group: String::new(),
                kind: "draw.pen".into(),
                settings: Some(serde_json::json!({"style":{"widht":1}})),
                replace: false
            }
        )
        .is_err());
        assert!(run(
            &mut app,
            api::Command::ConfigureTool {
                name: "Bad".into(),
                group: String::new(),
                kind: "draw.pen".into(),
                settings: Some(serde_json::json!({"style":{"width":-1}})),
                replace: false
            }
        )
        .is_err());
        assert_eq!(app.tools.saved_count(), 1);
    }

    #[test]
    fn navigation_handles_rotated_page_geometry_and_validates_before_changing_zoom() {
        let (mut app, _) = app_with_a_document();
        app.viewer_rect = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        app.fit_requested = false;
        for turn in 0..4 {
            app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry {
                rotation: turn,
                bounds: PdfBox {
                    left: 0.0,
                    bottom: 0.0,
                    right: 600.0,
                    top: 800.0,
                },
            });
            run(
                &mut app,
                api::Command::CentreOn {
                    page: 1,
                    point: [300.0, 400.0],
                },
            )
            .unwrap();
            let region = api::PdfRect {
                left: 100.0,
                bottom: 100.0,
                right: 300.0,
                top: 300.0,
            };
            run(&mut app, api::Command::ZoomToRegion { page: 1, region }).unwrap();
            assert!(app.zoom >= 1.0);
            assert!(app.scroll_x.is_some() && app.scroll_y.is_some());
        }
        let zoom = app.zoom;
        assert!(run(&mut app, api::Command::SetZoom { zoom: f32::NAN }).is_err());
        assert_eq!(app.zoom, zoom);
        app.lifecycle.start_save(false);
        assert_eq!(
            run(&mut app, api::Command::Pan { delta: [1.0, 1.0] })
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
    }

    #[test]
    fn open_completes_only_after_lazy_document_data_settles_the_target() {
        let (mut app, ctx) = app_with_a_document();
        let (replies, rx) = std::sync::mpsc::channel();
        app.rx = rx;
        assert!(matches!(app.doc.as_ref().unwrap().measurements, MeasureRead::Reading));
        let operation = app.control.begin(Wait::Open, 1);
        app.control.observe_reply(&Reply::Opened {
            generation: 1,
            path: PathBuf::from("tools-test.pdf"),
            snapshot: crate::document::Snapshot::new(vec![]),
            page_sizes: vec![[600.0, 800.0]; 3],
            page_labels: vec![None; 3],
        });
        let poll = |app: &mut App| run(app, api::Command::PollOperation { id: operation.id }).unwrap().operation.unwrap().status;
        assert_eq!(poll(&mut app), api::OperationStatus::Pending, "layers and measurements are still loading");
        let early = app.control_state().document;
        let file = app.doc.as_ref().unwrap().snapshot.file();
        replies.send(Reply::Measured { generation: 1, file, measurements: Box::default() }).unwrap();
        app.drain_replies(&ctx);
        assert_ne!(app.control_state().document, early, "loading them advances the target, which is why open waits");
        assert_eq!(poll(&mut app), api::OperationStatus::Complete);
        let settled = app.control_state().document;
        run(&mut app, api::Command::GoToPage { page: 2 }).unwrap();
        assert_eq!(app.control_state().document, settled);
    }

    #[test]
    fn a_save_operation_reports_worker_failure_instead_of_success_on_submission() {
        let (mut app, ctx) = app_with_a_document();
        let (tx, requests) = std::sync::mpsc::channel();
        app.tx = tx;
        let (replies, rx) = std::sync::mpsc::channel();
        app.rx = rx;
        run(
            &mut app,
            api::Command::SetPageLabel {
                page: 1,
                label: Some("Test".into()),
            },
        )
        .unwrap();
        let operation = run(&mut app, api::Command::Save)
            .unwrap()
            .operation
            .unwrap();
        assert_eq!(operation.status, api::OperationStatus::Pending);
        assert!(matches!(
            requests.recv_timeout(Duration::from_secs(1)).unwrap(),
            Request::Save { .. }
        ));
        replies
            .send(Reply::SaveFailed {
                generation: 1,
                error: "Read-only destination".into(),
            })
            .unwrap();
        app.drain_replies(&ctx);
        let response = run(&mut app, api::Command::PollOperation { id: operation.id }).unwrap();
        assert_eq!(
            response.operation.unwrap().status,
            api::OperationStatus::Failed
        );
        assert!(app.has_unsaved_work());
    }
}
