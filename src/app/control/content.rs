//! Page content control - erase, cut and clip regions of a page, and put what
//! was cut or clipped down, through the area tools' own path (`clip.rs`),
//! or place, swap, adjust and mask imported images as clips.
//!
//! Each operation does what its tool does: erase is the session's `Erase`,
//! cut erases and lifts the page's drawing to the clipboard, clip lifts the
//! region with everything over it. Lifting runs off the UI thread as it does
//! for the tools; `status` reports it, and a piece asked to be placed is put
//! down only if its original target and permission are still current. Edits
//! pass the usual guards; an erasure holds renders and vector reads until saved.
//!
//! PATH: src/app/control/content.rs
//! CONSUMED BY: src/app/control.rs dispatch
pub(super) mod rotation;
pub(super) mod image;
use super::*;
use super::markups::row_name;
use markup_model::Pt;
use crate::app::clip::{AreaTool, Lift, Then};
use api::content::{LiftStatus, PlaceAt, Region, Reply, Request, MAX_OUTLINE_POINTS};

/// A region checked, in the user space of the page: its corners, and
/// whether they're an outline rather than a box's opposite corners.
pub(super) struct Checked {
    pub(super) points: Vec<(f32, f32)>,
    pub(super) outline: bool,
    pub(super) bounds: api::PdfRect,
}

pub(super) fn checked_region(region: Region) -> std::result::Result<Checked, Error> {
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

/// Destination PDF corners in clip-art order (displayed bottom-left first).
pub(super) fn clip_corners(src: crate::domain::PageGeometry, dst: crate::domain::PageGeometry, r: api::PdfRect, p: &PlaceAt) -> std::result::Result<[markup_model::Pt; 4], Error> {
    let scale = p.scale.unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 { return Err(invalid("scale must be positive and finite")); }
    if p.source_point.is_some() && p.at.is_none() { return Err(invalid("source_point requires a destination at")); }
    let turn = rotation::Rotation::new(p.rotation_degrees.unwrap_or(0.0))?;
    if p.at.iter().chain(&p.source_point).flatten().any(|v| !v.is_finite()) {
        return Err(invalid("at and source_point must be finite PDF points"));
    }
    let (left, top, right, bottom) = src.box_to_view(&checked_rect(r)?);
    let middle = ((left + right) * 0.5, (top + bottom) * 0.5);
    let dimensions = |g: PageGeometry| match g.rotation % 2 {
        0 => (g.bounds.width(), g.bounds.height()),
        _ => (g.bounds.height(), g.bounds.width()),
    };
    let (sw, sh) = dimensions(src);
    let (dw, dh) = dimensions(dst);
    let at = p.at.map(|[x, y]| dst.to_view(x, y)).unwrap_or(middle);
    let [dx, dy] = p.at.unwrap_or_else(|| dst.from_view(at.0, at.1).into());
    let pivot = Pt::new(dx.into(), dy.into());
    let corners = [(left, bottom), (right, bottom), (right, top), (left, top)].map(|(x, y)| {
        if let Some([sx, sy]) = p.source_point {
            let (u, v) = src.from_view(x, y);
            let offset = Pt::new(f64::from(u) - f64::from(sx), f64::from(v) - f64::from(sy));
            pivot + turn.vector(offset * scale)
        } else {
            // Preserve the displayed paper offsets first, including the legacy
            // relative centre when `at` is omitted. Turn only in destination PDF space.
            let (u, v) = dst.from_view(
                at.0 + ((x - middle.0) * sw / dw) * scale as f32,
                at.1 + ((y - middle.1) * sh / dh) * scale as f32,
            );
            let unturned = Pt::new(u.into(), v.into());
            if p.rotation_degrees.is_none() { unturned } else { pivot + turn.vector(unturned - pivot) }
        }
    });
    if p.rotation_degrees.is_some() { rotation::check_corners(&corners)?; }
    if corners.iter().any(|p| !dst.bounds.contains(p.x as f32,p.y as f32)) || (corners[0]-corners[1]).len()==0.0 || (corners[0]-corners[3]).len()==0.0 {
        return Err(invalid("Scaled clip must have finite, nonzero dimensions and fit on the destination page"));
    }
    Ok(corners)
}

fn too_small() -> Error {
    invalid("The region is narrower than 2 points across or down the sheet as it's shown")
}

impl App {
    pub(super) fn control_content(&mut self, request: Request) -> std::result::Result<(Option<api::Data>, Option<api::Operation>), Error> {
        let reply = match request {
            Request::Erase { page, region } => self.erase_region(page, region)?,
            Request::Cut { page, region, place_at } => self.lift_region(AreaTool::Cut, page, region, place_at, false)?,
            Request::Clip { page, region, place_at, image } => self.lift_region(AreaTool::Clip, page, region, place_at, image)?,
            Request::Paste { place_at } => self.paste_at(place_at)?,
            #[cfg(feature = "mcp")]
            Request::UploadImage { upload_id, offset, total_bytes, bytes } => self.stage_image(upload_id, offset, total_bytes, bytes)?,
            #[cfg(feature = "mcp")]
            Request::CancelUpload { upload_id } => self.cancel_upload(&upload_id)?,
            Request::InsertImage { page, image, at, width, rotation } => return Ok((None, Some(self.start_image_insert(page, image, at, width, rotation)?))),
            Request::InspectImage { id } => return Ok((None, Some(self.start_adjustment(&id, Default::default(), true)?))),
            Request::AdjustImage { id, changes, validate_only } => return Ok((None, Some(self.start_adjustment(&id, changes, validate_only)?))),
            Request::ReplaceImage { id, image } => return Ok((None, Some(self.start_image_replace(&id, image)?))),
            Request::PlaceBatch { items } => return Ok((None, Some(self.start_clip_batch(items)?))),
            Request::CancelBatch { id } => { self.cancel_clip_batch(id)?; Reply::BatchCancelled }
            Request::Status { lift } => self.lift_status(lift)?,
        };
        Ok((Some(api::Data::Content(reply)), None))
    }

    /// Displayed page `page` (from 1) as a sheet, once its geometry is known.
    pub(super) fn content_sheet(&self, page: u32) -> std::result::Result<usize, Error> {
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
        let place = place_at.as_ref().map(|place| self.placement(place)).transpose()?;
        let mut corners = None;
        if let (Some(p), Some((destination, _))) = (&place_at, place) {
            if p.scale.is_some() || p.source_point.is_some() || p.rotation_degrees.is_some() {
                if cuts { return Err(invalid("source_point, scale and rotation_degrees require clip, not cut")); }
                let doc = self.control_document()?;
                corners = Some(clip_corners(doc.sheet_geometry(sheet).unwrap(), doc.sheet_geometry(destination).unwrap(), region.bounds, p)?);
            }
        }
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
        // A cut advanced the target by erasing; bind the continuation to the
        // resulting revision, not the pre-cut request or a future focused sheet.
        let target = self.control_state().document.expect("started a lift with an open document");
        self.clipping.then = Some(Then { lift, place, corners, target, admission: self.control.admission.clone() });
        self.ctx.request_repaint();
        Ok(Reply::Lifting { lift, erased: cuts, render })
    }

    pub(in crate::app) fn check_lift_completion(&self, then: &Then) -> std::result::Result<(), String> {
        if self.control_state().document.as_ref() != Some(&then.target) {
            return Err("The document or sheet changed before the lift finished; inspect it again".to_owned());
        }
        let ready = if then.place.is_some() { self.control_editable() } else { self.control_idle() };
        ready.map_err(|e| e.message)?;
        // Last check before starting the completion: unlike the document,
        // this grant can be retired by a thread other than the UI thread.
        if then.admission.as_ref().is_some_and(|grant| !grant.active()) {
            return Err("Assistant access changed before the lift finished; the clip was not published or placed".to_owned());
        }
        Ok(())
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
        if place_at.scale.is_some() || place_at.source_point.is_some() || place_at.rotation_degrees.is_some() { return Err(invalid("source_point, scale and rotation_degrees require clip, not paste")); }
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
    mod ui;
    mod rotation_cases;
    use super::*;
    use crate::app::tests::app_with_a_document;
    use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
    use std::sync::mpsc::Receiver;

    /// A one-page drawing for the committed revision: a red square and a blue bar.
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
        doc.snapshot = crate::document::Snapshot::new(std::fs::read(&doc.path).unwrap());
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

    #[test]
    fn two_landmarks_map_in_pdf_space_for_all_sheet_rotations() {
        use crate::domain::{PdfBox, PageGeometry};
        let r = api::PdfRect { left:100., bottom:200., right:700., top:500. };
        let p = PlaceAt { page:2, at:Some([2000.,3000.]), source_point:Some([160.,260.]), scale:Some(1./3.), ..Default::default() };
        for rotation in 0..4 {
            let src = PageGeometry { rotation, bounds:PdfBox{left:36.,bottom:30.,right:810.,top:780.} };
            for turn in 0..4 {
                let dst = PageGeometry { rotation:turn, bounds:PdfBox{left:45.,bottom:25.,right:3600.,top:4000.} };
                let c = clip_corners(src,dst,r,&p).unwrap();
                let a = src.to_view(r.left,r.bottom); let b=src.to_view(r.right,r.top);
                for (x,want) in [(160.,2000.),(460.,2100.)] {
                    let (h,v)=src.to_view(x,260.);
                    let pos=c[0]+(c[1]-c[0])*((h-a.0.min(b.0))/(a.0-b.0).abs()) as f64+(c[3]-c[0])*((a.1.max(b.1)-v)/(a.1-b.1).abs()) as f64;
                    assert!((pos.x-want).abs()<0.1 && (pos.y-3000.).abs()<0.1);
                }
            }
        }
    }

    #[test]
    fn invalid_clip_transforms_do_not_start_a_lift_or_erase() {
        let mut s=setup(); let before=s.app.control_state().document;
        for (factor, at) in [(Some(0.),Some([150.,150.])),(Some(-1.),Some([150.,150.])),(Some(f64::INFINITY),Some([150.,150.])),(None,None)] {
            let place_at=Some(PlaceAt{page:1,at,source_point:Some([100.,100.]),scale:factor,..Default::default()});
            for req in [Request::Clip{page:1,region:square(),place_at:place_at.clone(),image:true},Request::Cut{page:1,region:square(),place_at}] {
                assert!(run(&mut s.app,req).is_err()); assert!(!s.app.is_lifting()); assert_eq!(s.app.control_state().document,before);
            }
        }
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
        let list = api::vectors::Request::List { fields: None, page: 1, filter: Default::default(), offset: 0, limit: None };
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

    fn start_placing_clip(s: &mut Setup) -> u64 {
        let place_at = Some(PlaceAt { page: 1, ..Default::default() });
        let Reply::Lifting { lift, .. } = run(&mut s.app, Request::Clip { page: 1, region: square(), place_at, image: false }).unwrap() else { panic!() };
        lift
    }

    fn refused_lift(s: &mut Setup, lift: u64) {
        // The worker can already have sent its result, but only this UI thread
        // can apply it. No frame has drained it since the lift started.
        let status = finished(s, lift);
        assert!(matches!(status, Reply::Lift { status: LiftStatus::Failed, ref placed, error: Some(_), .. } if placed.is_empty()), "{status:?}");
        assert!(clips_on(&s.app, 0).is_empty());
        assert!(s.app.clipboard_contents().is_none());
    }

    #[test]
    fn deferred_clip_cannot_land_in_another_document() {
        let mut s = setup();
        let lift = start_placing_clip(&mut s);
        let mut replacement = setup();
        let mut doc = replacement.app.doc.take().unwrap();
        doc.generation = s.app.doc.as_ref().unwrap().generation + 1;
        s.app.doc = Some(doc);
        refused_lift(&mut s, lift);
    }

    #[test]
    fn deferred_clip_refuses_a_changed_sheet_even_after_arrangement_undo() {
        let mut s = setup();
        let lift = start_placing_clip(&mut s);
        let arrange = &mut s.app.doc.as_mut().unwrap().arrange;
        arrange.insert_blank(0, [300.0, 400.0]);
        assert!(arrange.undo());
        refused_lift(&mut s, lift);
    }

    #[test]
    fn undoing_a_cut_before_its_placement_does_not_leave_a_copy() {
        let mut s = setup();
        let place_at = Some(PlaceAt { page: 1, ..Default::default() });
        let Reply::Lifting { lift, .. } = run(&mut s.app, Request::Cut { page: 1, region: square(), place_at }).unwrap() else { panic!() };
        assert!(s.app.doc.as_mut().unwrap().session.undo());
        refused_lift(&mut s, lift);
        assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
    }

    #[test]
    fn deferred_clip_rechecks_the_edit_gate() {
        let mut s = setup();
        let lift = start_placing_clip(&mut s);
        s.app.doc.as_mut().unwrap().session.block_editing(true);
        refused_lift(&mut s, lift);
    }

    #[test]
    fn retiring_only_the_originating_grant_cancels_its_placement() {
        let mut s = setup();
        let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let client = s.app.control_client().scoped(active.clone());
        let place_at = Some(PlaceAt { page: 1, ..Default::default() });
        let request = Request::Clip { page: 1, region: square(), place_at, image: false };
        let command = api::Command::Content { request };
        let ticket = client.submit(api::Request { command, target: s.app.control_state().document }, Duration::from_secs(10)).unwrap();
        s.app.drain_control();
        let response = ticket.try_result().expect("dispatched").unwrap();
        let Some(api::Data::Content(Reply::Lifting { lift, .. })) = response.data else { panic!("no lift") };
        active.store(false, std::sync::atomic::Ordering::Release);
        // A new grant may be active in the same enabled window. It cannot
        // lend its authority to an earlier grant's clipboard write or edit.
        s.app.control.admission = Some(api::Admission::new(|| true));
        refused_lift(&mut s, lift);
    }

    #[cfg(all(windows, feature = "mcp"))]
    #[test]
    fn disabling_the_originating_grant_before_cut_completion_keeps_only_the_erase() {
        let mut s = setup();
        let profile = crate::mcp::TestConnection::new().unwrap();
        let state = s.app.control_state();
        let server = profile.enable(s.app.control_client(), state.instance).unwrap();
        let url = server.url().to_owned();
        s.app.control.server = Some(server);
        let secret = profile.bearer().unwrap();
        let place_at = Some(PlaceAt { page: 1, ..Default::default() });
        let request = api::Request { target: state.document, command: api::Command::Content { request: Request::Cut { page: 1, region: square(), place_at } } };
        let call = std::thread::spawn(move || {
            let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"kinetic_control","arguments":request}});
            let reply = ureq::post(&url)
                .header("Authorization", &format!("Bearer {}", secret.as_str()))
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-11-25")
                .send(body.to_string().as_str()).unwrap().body_mut().read_to_string().unwrap();
            let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
            assert!(reply["error"].is_null() && reply["result"]["isError"] != true, "{reply}");
        });
        // Dispatch the HTTP call, but deliberately hold the completion frame.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !call.is_finished() {
            assert!(std::time::Instant::now() < deadline, "the cut was never acknowledged");
            s.app.drain_control();
            std::thread::yield_now();
        }
        call.join().unwrap();
        let lift = s.app.clipping.then.as_ref().expect("the cut was started").lift;
        s.app.control.revoke(); // The Settings Disable path, synchronously invalidating the actual grant.
        refused_lift(&mut s, lift);
        assert_eq!(s.app.doc.as_ref().unwrap().session.erasures().len(), 1, "the already-applied cut still undoes normally");
        assert!(s.app.doc.as_mut().unwrap().session.undo());
        assert!(s.app.doc.as_ref().unwrap().session.erasures().is_empty());
    }

    #[test]
    fn no_reader_lifts_from_the_authorised_snapshot_not_the_mutable_path() {
        let mut s = setup();
        std::fs::remove_file(&s.app.doc.as_ref().unwrap().path).unwrap();
        let lift = start_placing_clip(&mut s);
        assert!(matches!(finished(&mut s, lift), Reply::Lift { status: LiftStatus::Done, .. }));
        assert_eq!(clips_on(&s.app, 0).len(), 1);
    }

    #[test]
    fn a_cut_erases_lifts_and_puts_the_piece_down_elsewhere() {
        let mut s = setup();
        let place_at = Some(PlaceAt { page: 1, at: Some([400.0, 300.0]), ..Default::default() });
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
        let Reply::Pasted { placed } = run(&mut s.app, Request::Paste { place_at: PlaceAt { page: 1, ..Default::default() } }).unwrap() else { panic!() };
        assert_eq!(placed.len(), 1);
        assert!(s.app.control_state().dirty);
        assert!(s.app.doc.as_mut().unwrap().session.undo());
    }
}
