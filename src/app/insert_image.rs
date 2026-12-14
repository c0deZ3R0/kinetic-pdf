//! Image insertion, swapping and reversible raster edits for the viewer and control adapter.
//!
//! Picker files, clipboard pixels and pasted or dropped Explorer files are
//! imported off-thread. Each gesture commits once to its original revision.
//!
//! PATH: src/app/insert_image.rs
//! CONSUMED BY: window drop handling, app actions, toolbar, clipboard and content control

mod editor;
pub(super) use editor::Editor;
use std::io::Read;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use markup_model::{ClipArt, Geometry, MarkupKind as MeasureKind};

use crate::image_import::{self, Format, ImageSource, ImportError, MAX_ENCODED_BYTES, MAX_SVG_BYTES};
use super::copying::Copied;
use super::*;

#[derive(Clone, Copy)]
enum Destination {
    Place { sheet: usize, at: Option<[f32; 2]> },
    Replace(MarkupId),
    Adjust(MarkupId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    generation: u64,
    file: u64,
    arrangement: u64,
    edits: u64,
}

pub(super) const MAX_PASTED_FILES: usize = 8;

enum Imported {
    Single(Result<ClipArt, ImportError>),
    Edit(Result<Box<image_import::effects::Raster>, ImportError>),
    Files { results: Vec<Result<ClipArt, ImportError>>, total: usize },
}

pub(super) struct Job {
    revision: Revision,
    destination: Destination,
    result: Receiver<Imported>,
}

fn load_image(path: &std::path::Path) -> Result<ImageSource, ImportError> {
    let read_error = |error| ImportError::Invalid(format!("could not read the image file: {error}"));
    let metadata = std::fs::metadata(path).map_err(read_error)?;
    if !metadata.is_file() { return Err(ImportError::Invalid("not a regular image file".into())); }
    if metadata.len() > MAX_ENCODED_BYTES as u64 {
        return Err(ImportError::Limit("Encoded image exceeds 32 MiB"));
    }
    let mut file = std::fs::File::open(path).map_err(read_error)?;
    let mut bytes = Vec::new();
    // Match the importer's bounded SVG prolog sniff; don't read a whole
    // unrelated file, and apply the smaller SVG limit once identified.
    (&mut file).take(16_384).read_to_end(&mut bytes).map_err(read_error)?;
    let format = image_import::sniff(&bytes).ok_or_else(|| ImportError::Invalid("expected a PNG, JPEG or SVG file".into()))?;
    let (limit, reason) = match format {
        Format::Svg => (MAX_SVG_BYTES, "SVG exceeds 2 MiB"),
        _ => (MAX_ENCODED_BYTES, "Encoded image exceeds 32 MiB"),
    };
    if metadata.len() > limit as u64 { return Err(ImportError::Limit(reason)); }
    // Still bound the read: the file may grow after the metadata check.
    file.take((limit + 1 - bytes.len()) as u64).read_to_end(&mut bytes).map_err(read_error)?;
    if bytes.len() > limit { return Err(ImportError::Limit(reason)); }
    Ok(match format {
        Format::Png => ImageSource::Png(bytes),
        Format::Jpeg => ImageSource::Jpeg(bytes),
        Format::Svg => ImageSource::Svg(bytes),
    })
}

impl App {
    fn image_revision(&self) -> Option<Revision> {
        let doc = self.doc.as_ref()?;
        Some(Revision {
            generation: doc.generation,
            file: doc.snapshot.file(),
            arrangement: doc.arrange.revision(),
            edits: doc.session.revision(),
        })
    }

    fn image_edits_allowed(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else { return false };
        !matches!(self.lifecycle, Lifecycle::Opening | Lifecycle::Refreshing { .. } | Lifecycle::Unavailable)
            && !self.lifecycle.is_structural_save() && doc.session.can_edit()
            && !self.signature_signing() && !self.signature_drawing() && self.compare.is_none()
    }

    pub(super) fn image_ui_ready(&self) -> bool {
        self.image_edits_allowed() && self.image_job.is_none() && self.image_editor.is_none() && !self.sheet_mode()
    }

    pub(super) fn can_replace_image(&self, id: MarkupId) -> bool {
        self.image_edits_allowed() && self.doc.as_ref().is_some_and(|doc| {
            doc.session.measures().get(id).is_some_and(|m| {
                m.kind == MeasureKind::Clip && doc.session.layers().is_editable(m)
                    && matches!((&m.geometry, &m.extras.clip), (Geometry::Polygon { pts, holes }, Some(art))
                        if holes.is_empty() && art.placement(pts).is_some())
            })
        })
    }

    pub(super) fn selected_image(&self) -> Option<MarkupId> {
        let rows = self.picked_rows();
        let [RowId::Measure(id)] = rows.as_slice() else { return None };
        self.can_replace_image(*id).then_some(*id)
    }

    /// Image middle in displayed points; use the visible part when on screen,
    /// or the sheet centre when it has not been laid out in the viewer.
    fn image_middle(&self, sheet: usize, size: [f64; 2]) -> [f32; 2] {
        if let Some(&rect) = self.page_rects.get(&sheet) {
            let shown = rect.intersect(self.viewer_rect);
            if shown.is_positive() {
                let offset = shown.center() - rect.min;
                return [offset.x / rect.width() * size[0] as f32, offset.y / rect.height() * size[1] as f32];
            }
        }
        size.map(|side| (side / 2.0) as f32)
    }

    /// Places an image upright as seen, in one undo step, and picks it out.
    /// `at` is its centre in displayed sheet points, or the view middle.
    pub(super) fn place_image(&mut self, art: ClipArt, sheet: usize, at: Option<[f32; 2]>, width: Option<f64>) -> Option<MarkupId> {
        let copy = self.image_frame(art, sheet, at, width, None)?;
        match self.put_down(copy, sheet, None).as_slice() {
            [RowId::Measure(id)] => Some(*id),
            _ => None,
        }
    }

    /// Prepare in displayed sheet coordinates so multiple frames can go
    /// through the ordinary paste command together. Only pasted/dropped file
    /// lists need an on-page cascade; picker and control keep their centres.
    fn image_frame(&self, art: ClipArt, sheet: usize, at: Option<[f32; 2]>, width: Option<f64>, offset: Option<f32>) -> Option<Copied> {
        if !self.image_edits_allowed() { return None; }
        let g = self.doc.as_ref()?.sheet_geometry(sheet)?;
        let (w, h) = (f64::from(g.bounds.width()), f64::from(g.bounds.height()));
        let size = if g.rotation % 2 == 1 { [h, w] } else { [w, h] };
        let [aw, ah] = art.crop_size();
        if ![w, h, aw, ah].into_iter().all(|v| v.is_finite() && v > 0.0) { return None; }
        let factor = width.map_or_else(|| 1.0_f64.min(size[0] / aw).min(size[1] / ah), |value| value / aw);
        let extent = [(aw * factor) as f32, (ah * factor) as f32];
        let at = at.unwrap_or_else(|| self.image_middle(sheet, size));
        if !extent.into_iter().all(|v| v.is_finite() && v > 0.0) || !at.into_iter().all(f32::is_finite) { return None; }
        let size = size.map(|v| v as f32);
        let span = |i: usize| {
            let start = at[i] - extent[i] * 0.5;
            let Some(offset) = offset else { return [start, at[i] + extent[i] * 0.5] };
            let room = (size[i] - extent[i]).max(0.0);
            let start = start.clamp(0.0, room);
            // Cascade towards the side with more space, even at the bottom right.
            let delta = if start > room * 0.5 { -offset } else { offset };
            let start = (start + delta).clamp(0.0, room);
            [start, (start + extent[i]).min(size[i])]
        };
        let [left, right] = span(0);
        let [top, bottom] = span(1);
        if !(left < right && top < bottom) { return None; }
        Some(Copied::clip(art, size, [[left, bottom], [right, bottom], [right, top], [left, top]]))
    }

    /// Swaps the art without moving the visible frame or changing its order.
    pub(super) fn replace_image(&mut self, id: MarkupId, art: ClipArt) -> bool {
        self.update_image(id, art, false)
    }

    pub(super) fn update_image(&mut self, id: MarkupId, art: ClipArt, keep_crop: bool) -> bool {
        if !self.can_replace_image(id) { return false; }
        let doc = self.doc.as_mut().unwrap();
        let mut changed = doc.session.measures().get(id).unwrap().clone();
        let old = changed.extras.clip.as_ref().unwrap();
        // Only swapping the source fits a new aspect ratio. Colour and mask edits
        // leave an off-centre crop in exactly the same source coordinates.
        let replacement = if keep_crop { art.with_crop(old.crop) } else { old.replaced_by(art) };
        if &replacement != old {
            changed.extras.clip = Some(replacement);
            changed.meta.modified_ms = Some(chrono::Utc::now().timestamp_millis());
            doc.session.apply(Command::ChangeMeasure(Box::new(changed)));
        }
        true
    }

    pub(super) fn pick_image_file(&mut self, replace: Option<MarkupId>) {
        if !self.image_ui_ready() || replace.is_some_and(|id| !self.can_replace_image(id)) { return; }
        let destination = replace.map_or(Destination::Place { sheet: self.current_page, at: None }, Destination::Replace);
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Images (PNG, JPEG, SVG)", &["png", "jpg", "jpeg", "svg"])
            .set_title(if replace.is_some() { "Swap image" } else { "Insert image" })
            .pick_file() else { return };
        self.start_image_import(destination, move || load_image(&path));
    }

    pub(super) fn paste_image(&mut self, source: ImageSource, sheet: usize, at: Option<[f32; 2]>) {
        self.start_image_import(Destination::Place { sheet, at }, move || Ok(source));
    }

    /// The first file decides between opening a document and inserting images.
    /// Never fall through to replacing the document when an image fails to load.
    pub(super) fn drop_files(&mut self, paths: Vec<std::path::PathBuf>, total: usize, pointer: Option<Pos2>) {
        let Some(first) = paths.first() else { return };
        let ext = first.extension().and_then(|s| s.to_str()).unwrap_or_default();
        if !["png", "jpg", "jpeg", "svg"].iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            self.unless_unsaved(Discarding::Open(first.clone()));
            return;
        }
        if !self.image_ui_ready() {
            self.toast("Open an editable PDF before dropping images".into());
            return;
        }
        let target = pointer.filter(|p| self.viewer_rect.contains(*p)).and_then(|p| {
            let (&sheet, _) = self.page_rects.iter().find(|(_, rect)| rect.contains(p))?;
            let point = self.pdf_point(sheet, p)?;
            Some((sheet, self.seen_on(sheet, point)?))
        });
        let (sheet, at) = target.map_or((self.current_page, None), |(sheet, at)| (sheet, Some(at)));
        self.paste_image_files(paths, total, sheet, at);
    }

    pub(super) fn paste_image_files(&mut self, paths: Vec<std::path::PathBuf>, total: usize, sheet: usize, at: Option<[f32; 2]>) {
        self.start_ui_image_job(Destination::Place { sheet, at }, move || {
            let results = paths.into_iter().take(MAX_PASTED_FILES)
                .map(|path| load_image(&path).and_then(image_import::import)).collect();
            Imported::Files { results, total }
        });
    }

    fn start_image_import(&mut self, destination: Destination, source: impl FnOnce() -> Result<ImageSource, ImportError> + Send + 'static) {
        self.start_ui_image_job(destination, move || Imported::Single(source().and_then(image_import::import)));
    }

    fn start_ui_image_job(&mut self, destination: Destination, import: impl FnOnce() -> Imported + Send + 'static) {
        if !self.image_ui_ready() { return; }
        let Some(revision) = self.image_revision() else { return };
        let (send, result) = mpsc::channel();
        let ctx = self.ctx.clone();
        match std::thread::Builder::new().name("image-import".into()).spawn(move || {
            let _ = send.send(import());
            ctx.request_repaint();
        }) {
            Ok(_) => self.image_job = Some(Job { revision, destination, result }),
            Err(error) => self.toast(format!("Could not start image import: {error}")),
        }
    }

    pub(super) fn poll_image_import(&mut self) {
        let Some(job) = self.image_job.as_ref() else { return };
        let result = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Imported::Single(Err(ImportError::Invalid("image import stopped without a result".into()))),
            Ok(result) => result,
        };
        let job = self.image_job.take().unwrap();
        if self.image_revision() != Some(job.revision) || !self.image_edits_allowed() || self.sheet_mode() {
            self.toast("Image not imported: the document changed".into());
            return;
        }
        let art = match result {
            Imported::Edit(result) => {
                if let Destination::Adjust(id) = job.destination {
                    match result {
                        Ok(raster) => self.image_editor = Some(Editor::new(id, job.revision, raster)),
                        Err(error) => self.toast(error.to_string()),
                    }
                }
                return;
            }
            Imported::Single(Ok(art)) => art,
            Imported::Single(Err(error)) => { self.toast(error.to_string()); return; }
            Imported::Files { results, total } => {
                if let Destination::Place { sheet, at } = job.destination {
                    self.place_imported_files(results, total, sheet, at);
                }
                return;
            }
        };
        let placed = match job.destination {
            Destination::Place { sheet, at } => self.place_image(art, sheet, at, None).is_some(),
            Destination::Replace(id) => self.replace_image(id, art),
            Destination::Adjust(id) => self.update_image(id, art, true),
        };
        if !placed { self.toast("Image not imported: the target is no longer editable".into()); }
    }

    fn place_imported_files(&mut self, results: Vec<Result<ClipArt, ImportError>>, total: usize, sheet: usize, at: Option<[f32; 2]>) {
        let mut batch: Option<Copied> = None;
        let mut reason = None;
        for result in results {
            let art = match result {
                Ok(art) => art,
                Err(error) => { reason.get_or_insert_with(|| error.to_string()); continue; }
            };
            let offset = batch.as_ref().map_or(0, |b| b.items.len()) as f32 * 12.0;
            if let Some(frame) = self.image_frame(art, sheet, at, None, Some(offset)) {
                match &mut batch {
                    Some(b) => b.items.extend(frame.items),
                    None => batch = Some(frame),
                }
            }
        }
        let placed = batch.map_or(0, |copy| self.put_down(copy, sheet, None).len());
        let attempted = total.min(MAX_PASTED_FILES);
        let mut notes = Vec::new();
        if placed < attempted {
            let reason = reason.unwrap_or_else(|| "could not place the image on this sheet".to_owned());
            notes.push(format!("Could not insert {} of {attempted} files: {reason}", attempted - placed));
        }
        if attempted < total { notes.push(format!("Only the first {attempted} of {total} files were tried")); }
        if !notes.is_empty() { self.toast(notes.join(". ")); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::Pt;

    fn turned_sheet() -> App {
        let (mut app, _) = super::super::tests::app_with_a_document();
        app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry {
            rotation: 1, bounds: PdfBox { left: 20.0, bottom: 40.0, right: 620.0, top: 840.0 },
        });
        app
    }

    #[test]
    fn insert_and_swap_are_separate_history_steps_and_keep_the_turned_frame() {
        let mut app = turned_sheet();
        let source = ClipArt::new(b"wide".to_vec(), [100.0, 50.0]);
        let id = app.place_image(source.clone(), 0, Some([200.0, 150.0]), Some(120.0)).unwrap();
        assert_eq!(app.picked_rows(), [RowId::Measure(id)]);
        let doc = app.doc.as_ref().unwrap();
        let g = doc.sheet_geometry(0).unwrap();
        let before = doc.session.measures().get(id).unwrap().clone();
        let Geometry::Polygon { pts, .. } = &before.geometry else { panic!("image frame") };
        let (u, v) = g.to_view(pts[0].x as f32, pts[0].y as f32);
        assert!((u * 800.0 - 140.0).abs() < 1e-3 && (v * 600.0 - 180.0).abs() < 1e-3);
        assert!(before.meta.created_ms.is_some());
        assert_eq!(source.placement(pts).unwrap()[0], 0.0, "the source x axis is turned in PDF space");

        let tall = ClipArt::new(b"tall".to_vec(), [80.0, 120.0]);
        assert!(app.replace_image(id, tall.clone()));
        let session = &mut app.doc.as_mut().unwrap().session;
        let swapped = session.measures().get(id).unwrap().clone();
        assert_eq!(swapped.geometry, before.geometry);
        assert_eq!((swapped.layer, swapped.extras.z), (before.layer, before.extras.z));
        assert_eq!(swapped.extras.clip, Some(tall.with_crop([0.0, 40.0, 80.0, 80.0])));
        assert!(session.undo());
        assert_eq!(*session.measures().get(id).unwrap(), before);
        assert!(session.undo());
        assert!(session.measures().get(id).is_none());
        assert!(session.redo() && session.redo());
        assert_eq!(*session.measures().get(id).unwrap(), swapped);
    }

    #[test]
    fn default_size_fits_the_displayed_sheet_and_centres_imaged_art() {
        let mut app = turned_sheet();
        app.page_rects.insert(0, Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)));
        app.viewer_rect = Rect::from_min_max(pos2(100.0, 50.0), pos2(500.0, 450.0));
        let id = app.place_image(ClipArt::new(vec![], [2000.0, 1000.0]), 0, None, None).unwrap();
        let doc = app.doc.as_ref().unwrap();
        let m = doc.session.measures().get(id).unwrap();
        let Geometry::Polygon { pts, .. } = &m.geometry else { panic!("image frame") };
        assert!(((pts[1] - pts[0]).len() - 800.0).abs() < 1e-3);
        let middle = (pts[0] + pts[2]) * 0.5;
        let (x, y) = doc.sheet_geometry(0).unwrap().to_view(middle.x as f32, middle.y as f32);
        assert!((x * 800.0 - 300.0).abs() < 1e-3 && (y * 600.0 - 250.0).abs() < 1e-3);
    }

    #[test]
    fn file_import_sniffs_contents_and_reports_an_unreadable_format() {
        use std::io::Write;
        let mut file = tempfile::Builder::new().suffix(".jpg").tempfile().unwrap();
        file.write_all(b"<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'/>").unwrap();
        assert!(matches!(load_image(file.path()), Ok(ImageSource::Svg(_))));
        file.as_file().set_len(MAX_SVG_BYTES as u64 + 1).unwrap();
        assert!(matches!(load_image(file.path()), Err(ImportError::Limit("SVG exceeds 2 MiB"))));
        let mut unknown = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        unknown.write_all(b"not an image").unwrap();
        assert!(matches!(load_image(unknown.path()), Err(ImportError::Invalid(_))));
    }

    #[test]
    fn file_paste_cascades_and_reports_skips_in_one_toast() {
        let mut app = turned_sheet();
        let art = ClipArt::new(vec![1], [100.0, 50.0]);
        app.place_imported_files(vec![Ok(art.clone()), Err(ImportError::Unsupported("SVG gradient".into())), Ok(art)], 3, 0, Some([200.0, 150.0]));
        let doc = app.doc.as_ref().unwrap();
        let g = doc.sheet_geometry(0).unwrap();
        let centre = |m: &crate::domain::MeasureMarkup| {
            let Geometry::Polygon { pts, .. } = &m.geometry else { panic!("image frame") };
            let p = (pts[0] + pts[2]) * 0.5;
            let (x, y) = g.to_view(p.x as f32, p.y as f32);
            ((x * 800.0).round() as i32, (y * 600.0).round() as i32)
        };
        let mut at: Vec<_> = doc.session.measures().iter().map(|(m, _)| centre(m)).collect();
        at.sort_unstable();
        assert_eq!(at, [(200, 150), (212, 162)]);
        let message = &app.toast.as_ref().unwrap().0;
        assert!(message.contains("1 of 3") && message.contains("SVG gradient"));
        let session = &mut app.doc.as_mut().unwrap().session;
        assert!(session.undo() && session.measures().is_empty());
        assert!(session.redo() && session.measures().iter().count() == 2);
        app.place_imported_files(vec![Err(ImportError::Invalid("expected a PNG".into()))], 1, 0, None);
        assert!(app.toast.as_ref().unwrap().0.contains("expected a PNG"));
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert!(app.doc.as_ref().unwrap().session.measures().is_empty());
    }

    #[test]
    fn dropping_a_pdf_still_checks_for_unsaved_work_before_opening() {
        let mut app = turned_sheet();
        app.place_image(ClipArt::new(vec![1], [20.0, 10.0]), 0, None, None).unwrap();
        let path = std::path::PathBuf::from("another.PDF");
        app.drop_files(vec![path.clone()], 1, None);
        assert!(matches!(&app.discarding, Some(Discarding::Open(p)) if p == &path));
        assert!(app.image_job.is_none());
    }

    #[test]
    fn explorer_drop_uses_the_pointer_and_cascades_inward_on_a_turned_page() {
        use std::io::Write;
        let mut file = tempfile::Builder::new().suffix(".SVG").tempfile().unwrap();
        file.write_all(b"<svg xmlns='http://www.w3.org/2000/svg' width='100' height='50'><rect width='100' height='50'/></svg>").unwrap();
        let mut app = turned_sheet();
        app.viewer_rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 300.0));
        app.page_rects.insert(0, app.viewer_rect);
        app.drop_files(vec![file.path().to_owned(); 2], 2, Some(pos2(409.0, 319.0)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.image_job.is_some() {
            app.poll_image_import();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let doc = app.doc.as_ref().unwrap();
        let g = doc.sheet_geometry(0).unwrap();
        let mut edges = Vec::new();
        for (m, _) in doc.session.measures().iter() {
            let Geometry::Polygon { pts, .. } = &m.geometry else { panic!("image frame") };
            for p in pts {
                let (u, v) = g.to_view(p.x as f32, p.y as f32);
                assert!((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
            }
            let (u, v) = g.to_view(pts[1].x as f32, pts[1].y as f32);
            edges.push(((u * 800.0).round() as i32, (v * 600.0).round() as i32));
        }
        edges.sort_unstable();
        assert_eq!(edges, [(788, 588), (800, 600)]);
        let session = &mut app.doc.as_mut().unwrap().session;
        assert!(session.undo() && session.measures().is_empty());
    }

    #[test]
    fn image_editor_applies_a_mask_as_one_reversible_edit() {
        use egui::{Event, Modifiers, PointerButton};
        let mut app = turned_sheet();
        let ctx = app.ctx.clone();
        let original = image_import::import(ImageSource::Rgba { width: 80, height: 40, pixels: [240, 20, 100, 255].repeat(3200) }).unwrap();
        let id = app.place_image(original, 0, None, None).unwrap();
        let mut before = app.doc.as_ref().unwrap().session.measures().get(id).unwrap().clone();
        before.extras.clip.as_mut().unwrap().crop = [3.0, 4.0, 38.0, 24.0];
        app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(before.clone())));
        let wait = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.image_job.is_some() {
                app.poll_image_import();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
        };
        app.act_on_context(context::Action::AdjustImage(id));
        wait(&mut app);
        assert!(app.image_editor.is_some());
        let mut frame = |events| {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 900.0))), events, ..Default::default() };
            super::super::tests::HeadlessOutput(ctx.run_ui(raw, |ui| app.show_image_editor(ui.ctx())))
        };
        // Let the centred modal settle as its scroll area measures the controls.
        for _ in 0..10 { frame(vec![]); }
        for label in ["Diamond", "Apply"] {
            let output = frame(vec![]);
            let pos = output.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
                _ => None,
            }).unwrap_or_else(|| panic!("missing {label}"));
            frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(vec![Event::PointerButton { pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE }]);
            }
        }
        assert!(app.image_editor.is_none(), "Apply must close the editor");
        assert!(app.image_job.is_some(), "Apply must queue the edit");
        wait(&mut app);
        let session = &mut app.doc.as_mut().unwrap().session;
        let after = session.measures().get(id).unwrap();
        assert_eq!(after.geometry, before.geometry);
        assert_eq!(after.extras.clip.as_ref().unwrap().crop, [3.0, 4.0, 38.0, 24.0]);
        let raster = image_import::effects::Raster::read(after.extras.clip.as_ref().unwrap()).unwrap();
        assert_eq!(raster.effects.mask.len(), 4);
        assert!(session.undo());
        assert_eq!(session.measures().get(id), Some(&before));
    }

    #[test]
    fn a_background_result_cannot_replace_an_edited_clip() {
        let mut app = turned_sheet();
        let id = app.place_image(ClipArt::new(vec![0], [40.0, 20.0]), 0, None, None).unwrap();
        let (send, result) = mpsc::channel();
        app.image_job = Some(Job { revision: app.image_revision().unwrap(), destination: Destination::Replace(id), result });
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut changed = session.measures().get(id).unwrap().clone();
        changed.for_each_place_mut(|p| *p = *p + Pt::new(1.0, 0.0));
        session.apply(Command::ChangeMeasure(Box::new(changed.clone())));
        send.send(Imported::Single(Ok(ClipArt::new(vec![1], [80.0, 50.0])))).ok().unwrap();
        app.poll_image_import();
        assert_eq!(*app.doc.as_ref().unwrap().session.measures().get(id).unwrap(), changed);
        assert!(app.image_job.is_none());
    }
}
