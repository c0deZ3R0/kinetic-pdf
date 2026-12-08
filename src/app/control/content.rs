//! Page content control - erase, cut and clip regions of a page, and put what
//! was cut or clipped down, through the area tools' own path (`clip.rs`).
//!
//! Each operation does what its tool does: erase is the session's `Erase`,
//! cut erases and lifts the page's drawing to the clipboard, clip lifts the
//! region with everything over it. Lifting runs off the UI thread as it does
//! for the tools; `status` reports it, and a piece asked to be placed is put
//! down as Ctrl+V would once it's lifted. Edits pass the usual edit guards;
//! an erasure then holds renders and vector reads of the page until saved.
//!
//! PATH: src/app/control/content.rs
//! CONSUMED BY: src/app/control.rs dispatch
use super::*;
use crate::app::clip::{AreaTool, Lift, Then};
use api::content::{LiftStatus, PlaceAt, Region, Reply, Request, MAX_OUTLINE_POINTS};

/// A region checked, in the user space of the page: its corners, and
/// whether they're an outline rather than a box's opposite corners.
struct Checked {
    points: Vec<(f32, f32)>,
    outline: bool,
    bounds: api::PdfRect,
}

fn checked_region(region: Region) -> std::result::Result<Checked, Error> {
    match region {
        Region::Rect(rect) => {
            let r = checked_rect(rect)?;
            Ok(Checked { points: vec![(r.left, r.bottom), (r.right, r.top)], outline: false, bounds: rect })
        }
        Region::Outline(corners) => {
            if !(3..=MAX_OUTLINE_POINTS).contains(&corners.len()) || corners.iter().flatten().any(|v| !v.is_finite()) {
                return Err(invalid(format!("An outline needs 3 to {MAX_OUTLINE_POINTS} finite corners")));
            }
            let ring: Vec<markup_model::Pt> = corners.iter().map(|&[x, y]| markup_model::Pt::new(x.into(), y.into())).collect();
            if !markup_model::geom::is_simple(&ring) {
                return Err(invalid("The outline crosses or touches itself, or has no area"));
            }
            let (mut left, mut bottom, mut right, mut top) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for &[x, y] in &corners {
                (left, bottom, right, top) = (left.min(x), bottom.min(y), right.max(x), top.max(y));
            }
            let points = corners.iter().map(|&[x, y]| (x, y)).collect();
            Ok(Checked { points, outline: true, bounds: api::PdfRect { left, bottom, right, top } })
        }
    }
}

/// A row id as the markups area names it.
fn row_name(row: RowId) -> String {
    match row {
        RowId::Measure(id) => id.to_nm(),
        RowId::Note(uid) | RowId::Drawing(uid) => uid.to_string(),
    }
}

fn too_small() -> Error {
    invalid("The region is narrower than 2 points across or down the sheet as it's shown")
}

impl App {
    pub(super) fn control_content(&mut self, request: Request) -> std::result::Result<api::Data, Error> {
        let reply = match request {
            Request::Erase { page, region } => self.erase_region(page, region)?,
            Request::Cut { page, region, place_at } => self.lift_region(AreaTool::Cut, page, region, place_at, false)?,
            Request::Clip { page, region, place_at, image } => self.lift_region(AreaTool::Clip, page, region, place_at, image)?,
            Request::Paste { place_at } => self.paste_at(place_at)?,
            Request::Status { lift } => self.lift_status(lift)?,
        };
        Ok(api::Data::Content(reply))
    }

    /// Displayed page `page` (from 1) as a sheet, once its geometry is known.
    fn content_sheet(&self, page: u32) -> std::result::Result<usize, Error> {
        let sheet = self.control_page(page)?;
        if self.control_document()?.sheet_geometry(sheet).is_none() {
            return Err(Error::new(ErrorCode::Busy, "Page geometry is loading; read this page and retry"));
        }
        Ok(sheet)
    }

    /// The sheet of a page whose own drawing can be taken out: one of the
    /// file's pages, not an inserted blank.
    fn drawn_sheet(&self, page: u32) -> std::result::Result<usize, Error> {
        let sheet = self.content_sheet(page)?;
        if self.control_document()?.sheet_file_page(sheet).is_none() {
            return Err(invalid("An inserted blank sheet has no drawing of its own to erase or cut"));
        }
        Ok(sheet)
    }

    fn erase_region(&mut self, page: u32, region: Region) -> std::result::Result<Reply, Error> {
        self.control_editable()?;
        let sheet = self.drawn_sheet(page)?;
        let region = checked_region(region)?;
        match self.lift_as(AreaTool::Erase, sheet, &region.points, region.outline) {
            Lift::Erased => {}
            Lift::Nothing => return Err(too_small()),
            Lift::Started | Lift::Failed => unreachable!("erasing lifts nothing"),
        }
        let doc = self.control_document()?;
        let layer = doc.session.erasures().last().and_then(|e| e.layer).map(|(number, generation)| format!("{number} {generation} R"));
        Ok(Reply::Erased { page, bounds: region.bounds, layer })
    }

    /// Starts a cut or clip of `region` on `page`, to be put down at
    /// `place_at` once it's lifted, with a render of it if `image`.
    fn lift_region(&mut self, tool: AreaTool, page: u32, region: Region, place_at: Option<PlaceAt>, image: bool) -> std::result::Result<Reply, Error> {
        self.control_idle()?;
        let cuts = tool == AreaTool::Cut;
        if cuts || place_at.is_some() {
            self.control_editable()?;
        }
        let sheet = if cuts { self.drawn_sheet(page)? } else { self.content_sheet(page)? };
        let region = checked_region(region)?;
        let place = place_at.map(|place| self.placement(&place)).transpose()?;
        if self.is_lifting() {
            return Err(Error::new(ErrorCode::Busy, "A clip or cut is still being lifted; ask its status, then retry"));
        }
        // The image first: a sheet whose render is refused (an unsaved
        // erasure) is refused before anything is changed or lifted.
        let render = match image {
            true => Some(self.control_render(page, Some(region.bounds), None, None, true)?),
            false => None,
        };
        match self.lift_as(tool, sheet, &region.points, region.outline) {
            Lift::Started => {}
            Lift::Nothing => return Err(too_small()),
            Lift::Failed => return Err(Error::new(ErrorCode::Failed, "Couldn't start lifting the region; try again")),
            Lift::Erased => unreachable!("cut and clip lift"),
        }
        self.clipping.lifts += 1;
        let lift = self.clipping.lifts;
        self.clipping.then = Some(Then { lift, place });
        self.ctx.request_repaint();
        Ok(Reply::Lifting { lift, erased: cuts, render })
    }

    /// The sheet and middle (as seen) `place` names.
    fn placement(&self, place: &PlaceAt) -> std::result::Result<(usize, Option<[f32; 2]>), Error> {
        let sheet = self.content_sheet(place.page)?;
        let at = match place.at {
            Some([x, y]) if x.is_finite() && y.is_finite() => self.seen_on(sheet, (x, y)),
            Some(_) => return Err(invalid("place_at.at must be finite PDF points")),
            None => None,
        };
        Ok((sheet, at))
    }

    fn paste_at(&mut self, place_at: PlaceAt) -> std::result::Result<Reply, Error> {
        self.control_editable()?;
        let (sheet, at) = self.placement(&place_at)?;
        let copied = self.clipboard_contents().ok_or_else(|| Error::new(ErrorCode::NotFound, "Nothing to paste: cut or clip something first"))?;
        let rows = self.put_down(copied, sheet, at);
        if rows.is_empty() {
            return Err(Error::new(ErrorCode::Failed, "Nothing could be put down on that page"));
        }
        Ok(Reply::Pasted { placed: rows.into_iter().map(row_name).collect() })
    }

    fn lift_status(&mut self, lift: u64) -> std::result::Result<Reply, Error> {
        let waiting = self.clipping.then.as_ref().is_some_and(|then| then.lift == lift);
        if waiting {
            self.ctx.request_repaint();
            return Ok(Reply::Lift { lift, status: LiftStatus::Lifting, size_pt: None, placed: Vec::new(), error: None });
        }
        let outcome = self.clipping.outcome.as_ref().filter(|outcome| outcome.lift == lift);
        let outcome = outcome.ok_or_else(|| Error::new(ErrorCode::NotFound, "Unknown lift: only the latest cut or clip is kept"))?;
        Ok(match &outcome.result {
            Ok((size, rows)) => Reply::Lift { lift, status: LiftStatus::Done, size_pt: Some(*size), placed: rows.iter().copied().map(row_name).collect(), error: None },
            Err(why) => Reply::Lift { lift, status: LiftStatus::Failed, size_pt: None, placed: Vec::new(), error: Some(why.clone()) },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
    use std::sync::mpsc::Receiver;

    /// A one-page drawing on disk, where lifting reads the file when the GPU
    /// isn't reading pages: a red square and a blue bar.
    fn drawing(dir: &std::path::Path) -> std::path::PathBuf {
        let mut doc = Document::with_version("1.7");
        let content = doc.add_object(Stream::new(dictionary! {}, b"1 0 0 rg 100 100 100 100 re f 0 0 1 rg 300 500 200 20 re f".to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => content, "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()] });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1 }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let path = dir.join("drawing.pdf");
        doc.save(&path).unwrap();
        path
    }

    struct Setup {
        app: App,
        ctx: egui::Context,
        renders: Receiver<crate::protocol::Request>,
        _dir: tempfile::TempDir,
    }

    fn setup() -> Setup {
        let (mut app, ctx) = app_with_a_document();
        let dir = tempfile::tempdir().unwrap();
        let (tx, renders) = std::sync::mpsc::channel();
        app.tx = tx;
        let doc = app.doc.as_mut().unwrap();
        doc.path = drawing(dir.path());
        doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
        doc.measurements = MeasureRead::Ready;
        Setup { app, ctx, renders, _dir: dir }
    }

    fn run(app: &mut App, request: Request) -> std::result::Result<Reply, Error> {
        let target = app.control_state().document;
        let response = app.execute_control(api::Request { command: api::Command::Content { request }, target })?;
        let Some(api::Data::Content(reply)) = response.data else { panic!("no content reply") };
        Ok(reply)
    }

    fn square() -> Region {
        Region::Rect(api::PdfRect { left: 90.0, bottom: 90.0, right: 210.0, top: 210.0 })
    }

    /// Lets lift `lift` finish, as frames would, and gives what came of it.
    fn finished(s: &mut Setup, lift: u64) -> Reply {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            s.app.clip_results(&s.ctx);
            let status = run(&mut s.app, Request::Status { lift }).unwrap();
            if !matches!(status, Reply::Lift { status: LiftStatus::Lifting, .. }) {
                return status;
            }
            assert!(std::time::Instant::now() < deadline, "the lift never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn clips_on(app: &App, page: u32) -> Vec<markup_model::Markup> {
        let measures = app.doc.as_ref().unwrap().session.measures();
        measures.iter().map(|(m, _)| m.clone()).filter(|m| m.page == page && m.kind == markup_model::MarkupKind::Clip).collect()
    }

    #[test]
    fn erase_is_the_erase_tools_edit_and_undoes() {
        let mut s = setup();
        let reply = run(&mut s.app, Request::Erase { page: 1, region: square() }).unwrap();
        assert!(matches!(reply, Reply::Erased { page: 1, layer: None, .. }));
        let doc = s.app.doc.as_ref().unwrap();
        let [erasure] = doc.session.erasures() else { panic!("one erasure") };
        assert_eq!((erasure.page, erasure.layer), (0, None));
        let corners: Vec<(i32, i32)> = erasure.region.iter().map(|&[x, y]| (x.round() as i32, y.round() as i32)).collect();
        assert_eq!(corners.len(), 4);
        for corner in [(90, 90), (210, 90), (210, 210), (90, 210)] {
            assert!(corners.contains(&corner), "{corners:?}");
        }
        // What a save writes.
        assert_eq!(doc.session.changes(String::new()).erasures.len(), 1);
        assert!(s.app.control_state().dirty);
        assert!(s.app.doc.as_mut().unwrap().session.undo());
        assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());

        let outline = Region::Outline(vec![[100.0, 100.0], [200.0, 100.0], [150.0, 180.0]]);
        run(&mut s.app, Request::Erase { page: 1, region: outline }).unwrap();
        assert_eq!(s.app.doc.as_ref().unwrap().session.erasures()[0].region, vec![[100.0, 100.0], [200.0, 100.0], [150.0, 180.0]]);
    }

    #[test]
    fn an_erased_page_holds_renders_and_vector_reads_until_saved() {
        let mut s = setup();
        run(&mut s.app, Request::Erase { page: 1, region: square() }).unwrap();
        let target = s.app.control_state().document;
        let render = api::Command::RenderPage { page: 1, region: None, from_render: None, dpi: Some(72.0), include_unsaved: true };
        assert_eq!(s.app.execute_control(api::Request { command: render, target }).unwrap_err().code, ErrorCode::Unavailable);
        let list = api::vectors::Request::List { page: 1, filter: Default::default(), offset: 0, limit: None };
        let vectors = s.app.execute_control(api::Request { command: api::Command::Vectors { request: list }, target: None });
        assert_eq!(vectors.unwrap_err().code, ErrorCode::Unavailable);
        let image = Request::Clip { page: 1, region: square(), place_at: None, image: true };
        assert_eq!(run(&mut s.app, image).unwrap_err().code, ErrorCode::Unavailable, "a clip's image is a render too");
        assert!(!s.app.is_lifting(), "refused before lifting");
    }

    #[test]
    fn guards_refuse_before_anything_changes() {
        let mut s = setup();
        let no_target = s.app.execute_control(api::Request { command: api::Command::Content { request: Request::Erase { page: 1, region: square() } }, target: None });
        assert_eq!(no_target.unwrap_err().code, ErrorCode::InvalidParameters);
        let sliver = Region::Rect(api::PdfRect { left: 100.0, bottom: 100.0, right: 101.0, top: 300.0 });
        assert_eq!(run(&mut s.app, Request::Erase { page: 1, region: sliver }).unwrap_err().code, ErrorCode::InvalidParameters);
        let crossed = Region::Outline(vec![[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]]);
        assert_eq!(run(&mut s.app, Request::Erase { page: 1, region: crossed }).unwrap_err().code, ErrorCode::InvalidParameters);
        assert_eq!(run(&mut s.app, Request::Erase { page: 9, region: square() }).unwrap_err().code, ErrorCode::InvalidParameters);
        assert_eq!(run(&mut s.app, Request::Erase { page: 2, region: square() }).unwrap_err().code, ErrorCode::Busy, "no geometry yet");
        s.app.doc.as_mut().unwrap().session.block_editing(true);
        assert_eq!(run(&mut s.app, Request::Erase { page: 1, region: square() }).unwrap_err().code, ErrorCode::Busy);
        let cut = Request::Cut { page: 1, region: square(), place_at: None };
        assert_eq!(run(&mut s.app, cut).unwrap_err().code, ErrorCode::Busy);
        s.app.doc.as_mut().unwrap().session.block_editing(false);
        s.app.sheets_mut(|a| {
            a.insert_blank(3, [300.0, 400.0]);
        });
        let blank = s.app.doc.as_ref().unwrap().sheet_page(3).unwrap();
        s.app.doc.as_mut().unwrap().geometry.resize(blank + 1, None);
        s.app.doc.as_mut().unwrap().geometry[blank] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 300.0, top: 400.0 } });
        assert_eq!(run(&mut s.app, Request::Erase { page: 4, region: square() }).unwrap_err().code, ErrorCode::InvalidParameters);
        assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
        assert_eq!(run(&mut s.app, Request::Status { lift: 7 }).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn a_cut_erases_lifts_and_puts_the_piece_down_elsewhere() {
        let mut s = setup();
        let place_at = Some(PlaceAt { page: 1, at: Some([400.0, 300.0]) });
        let Reply::Lifting { lift, erased: true, render: None } = run(&mut s.app, Request::Cut { page: 1, region: square(), place_at }).unwrap() else { panic!() };
        assert_eq!(s.app.doc.as_ref().unwrap().session.erasures().len(), 1, "erased at once");
        let again = run(&mut s.app, Request::Cut { page: 1, region: square(), place_at: None });
        assert_eq!(again.unwrap_err().code, ErrorCode::Busy, "one lift at a time");
        let Reply::Lift { status: LiftStatus::Done, size_pt: Some(size), placed, .. } = finished(&mut s, lift) else { panic!("the cut finished") };
        assert_eq!(size.map(f64::round), [120.0, 120.0]);
        let [clip] = &clips_on(&s.app, 0)[..] else { panic!("one clip put down") };
        assert_eq!(placed, [clip.id.to_nm()]);
        let markup_model::Geometry::Polygon { pts, .. } = &clip.geometry else { panic!() };
        let middle = pts.iter().fold((0.0, 0.0), |(x, y), p| (x + p.x / 4.0, y + p.y / 4.0));
        assert!((middle.0 - 400.0).abs() < 0.5 && (middle.1 - 300.0).abs() < 0.5, "{middle:?}");
        let art = clip.extras.clip.as_ref().unwrap();
        assert!(art.pdf.starts_with(b"%PDF"), "the piece carries its drawing");
        // Two undo steps, as the tools give: the placing, then the erase.
        let session = &mut s.app.doc.as_mut().unwrap().session;
        assert!(session.undo());
        assert!(clips_on(&s.app, 0).is_empty());
        let session = &mut s.app.doc.as_mut().unwrap().session;
        assert!(session.undo());
        assert!(session.erasures().is_empty());
    }

    #[test]
    fn a_clip_changes_nothing_until_placed_and_can_bring_its_image() {
        let mut s = setup();
        let before = s.app.control_state().document;
        let Reply::Lifting { lift, erased: false, render: Some(operation) } = run(&mut s.app, Request::Clip { page: 1, region: square(), place_at: None, image: true }).unwrap() else { panic!() };
        let Ok(crate::protocol::Request::AssistantRender(job)) = s.renders.try_recv() else { panic!("the image is rendered by the worker") };
        assert_eq!(job.region.map(|r| r.map(f64::round)), Some([90.0, 90.0, 210.0, 210.0]));
        assert_eq!(job.id, operation.id);
        let Reply::Lift { status: LiftStatus::Done, placed, .. } = finished(&mut s, lift) else { panic!("the clip finished") };
        assert!(placed.is_empty() && clips_on(&s.app, 0).is_empty());
        assert_eq!(s.app.control_state().document, before, "nothing changed");
        assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());

        // The piece stays to paste, where it came from.
        let Reply::Pasted { placed } = run(&mut s.app, Request::Paste { place_at: PlaceAt { page: 1, at: None } }).unwrap() else { panic!() };
        assert_eq!(placed.len(), 1);
        assert!(s.app.control_state().dirty);
        assert!(s.app.doc.as_mut().unwrap().session.undo());
    }
}
