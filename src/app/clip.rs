//! Clip and live-frame capture: a box over a page lifts out what is drawn there --
//! the page itself, and the markups, measurements and highlights over it,
//! all as vector drawing -- and puts it on the clipboard. Ctrl+V in any
//! Kinetic PDF window puts it down again as a markup of its own, which moves,
//! resizes, undoes and saves like any other.
//!
//! What's lifted is the shapes the GPU draws the page with (`gpu-lines`),
//! written back out as a small PDF of their own (`gpu_lines::clip_document`):
//! fonts, patterns and the file they came from are left behind, so a clip is
//! the same wherever it goes. Markups over the page are drawn from their
//! appearance streams into the same shapes, so a clip shows them without
//! carrying them: what it holds is a picture of them, not the markups.
//!
//! The work is done off the UI thread -- lifting on the thread that already
//! has the file parsed for the pages, reading a placed clip back on one of
//! its own -- and a clip on screen is drawn from shapes sent up once, so
//! moving, resizing and previewing a crop reuse the same uploaded drawing.
//! The crop editor holds a transient draft alongside the other clip state.
//!
//! The Cut and Erase tools share the same path (`lift_as`), which automation
//! calls with the tool it wants; a lift automation waits for can put its piece
//! down only if its original document target and grant still admit it. A manual
//! lift only publishes to the clipboard; Ctrl+V remains a separate gesture.
//!
//! Free outlines share a sampled polygon between the preview and region
//! operations. Click to place anchors; Ctrl-drag from an endpoint (including
//! the first anchor to close) to bend its incoming edge away from the
//! pointer. Two anchors suffice when the sampled loop encloses an area.
//!
//! PATH: src/app/clip.rs
//! CONSUMED BY: the page view's area tools (src/app/pages.rs), page content
//! control (src/app/control/content.rs)

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;

use gpu_lines::lopdf::{self, dictionary};
use gpu_lines::{ClipOptions, ClipOverlay, Matrix};
use markup_model::markup::{ClipArt, Geometry, MarkupKind as MeasureKind};
use markup_model::Pt;

use super::copying::Copied;
use super::gpu::{ClipDrawings, ClipShown, Gpu};
use super::*;

/// The shortest side a clip can have, in points: a drag shorter than this
/// was a click.
pub(super) const LEAST_SIDE: f32 = 2.0;

type ClipPoint = (f32, f32);

fn clip_pt((x, y): ClipPoint) -> Pt {
    Pt::new(f64::from(x), f64::from(y))
}

/// Samples the open draft plus a prospective edge. The polygon consumer
/// closes the ring implicitly, so even a curved close returns no duplicate
/// first point. With no controls, the original clicked vertices are exact.
fn clip_samples(points: &[ClipPoint], controls: &[Option<ClipPoint>], next: Option<(ClipPoint, Option<ClipPoint>)>, closing: bool) -> Vec<ClipPoint> {
    debug_assert_eq!(controls.len(), points.len().saturating_sub(1));
    let mut anchors = points.to_vec();
    let mut controls = controls.to_vec();
    if let Some((point, control)) = next {
        anchors.push(point);
        controls.push(control);
    }
    if controls.iter().any(Option::is_some) {
        anchors = Geometry::CurvedPath {
            anchors: anchors.into_iter().map(clip_pt).collect(),
            controls: controls.into_iter().map(|control| control.map(clip_pt)).collect(),
        }.flattened_path().into_iter().map(|point| (point.x as f32, point.y as f32)).collect();
    }
    if closing {
        debug_assert_eq!(anchors.first(), anchors.last());
        anchors.pop();
    }
    anchors
}

fn finite_clip_point(&(x, y): &ClipPoint) -> bool {
    x.is_finite() && y.is_finite()
}

fn near_clip_point(a: ClipPoint, b: ClipPoint, slack: f32) -> bool {
    (a.0 - b.0).hypot(a.1 - b.1) <= slack
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CurveEnd {
    Next(ClipPoint),
    Close(ClipPoint),
    Ignore,
}

fn curve_end(points: &[ClipPoint], endpoint: ClipPoint, slack: f32) -> CurveEnd {
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else { return CurveEnd::Ignore };
    if near_clip_point(first, endpoint, slack) {
        if points.len() >= 2 { CurveEnd::Close(first) } else { CurveEnd::Ignore }
    } else if near_clip_point(last, endpoint, slack) {
        CurveEnd::Ignore
    } else {
        CurveEnd::Next(endpoint)
    }
}

#[derive(Clone, Copy)]
struct ClipCurvePress {
    sheet: usize,
    origin: Pos2,
    end: CurveEnd,
    control: Option<ClipPoint>,
}

impl ClipCurvePress {
    // Crossing the drag threshold is sticky, even after returning to the
    // press position. Both input and paint track control motion this way.
    fn follow(&mut self, app: &App, pos: Pos2, click_dist: f32) -> bool {
        if self.control.is_some() || pos.distance(self.origin) > click_dist {
            let Some(pointer) = app.pdf_point(self.sheet, pos).filter(finite_clip_point) else { return false };
            let control = match self.end {
                CurveEnd::Next(endpoint) | CurveEnd::Close(endpoint) => super::drag::incoming_control(endpoint, pointer),
                CurveEnd::Ignore => pointer, // Keep the drag sticky, but never place this edge.
            };
            if !finite_clip_point(&control) {
                return false;
            }
            self.control = Some(control);
        }
        true
    }
}

/// The tools that take an area of a page, dragged out as a box or clicked
/// round as a straight or curved polygon: what they do with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AreaTool {
    /// Copies it -- the page, and everything drawn over it -- to paste as a
    /// markup.
    Clip,
    /// Copies the page's own drawing there, then erases it: moving a piece of
    /// the drawing. Markups over it stay where they are.
    Cut,
    /// Erases the page's own drawing there. Markups over it stay.
    Erase,
}

impl AreaTool {
    pub(super) const ALL: [AreaTool; 3] = [AreaTool::Clip, AreaTool::Cut, AreaTool::Erase];

    pub(super) fn label(self) -> &'static str {
        match self {
            AreaTool::Clip => "Clip",
            AreaTool::Cut => "Cut",
            AreaTool::Erase => "Erase",
        }
    }

    pub(super) fn key(self) -> Key {
        match self {
            AreaTool::Clip => Key::C,
            AreaTool::Cut => Key::X,
            AreaTool::Erase => Key::D,
        }
    }

    pub(super) fn icon(self) -> Icon {
        match self {
            AreaTool::Clip => Icon::Clip,
            AreaTool::Cut => Icon::Cut,
            AreaTool::Erase => Icon::Erase,
        }
    }

    /// What its button says it does.
    pub(super) fn hint(self) -> &'static str {
        macro_rules! hint {
            ($effect:literal) => { concat!($effect, ". For outlines, Ctrl-drag from the next point to bend the incoming edge away from the pointer, or from the first point to bend and close. Ctrl+Z or Backspace takes back a point.") };
        }
        match self {
            AreaTool::Clip => hint!("copy that part of the page, markups and all; Ctrl+V pastes it here or in another window"),
            AreaTool::Cut => hint!("take that part of the page's drawing out and copy it, to paste somewhere else with Ctrl+V; markups stay"),
            AreaTool::Erase => hint!("take that part of the page's drawing out; markups and measurements stay"),
        }
    }
}

/// A piece of a page to lift out, and where to send it once it is.
pub(super) struct Capture {
    /// The page of the file.
    page: usize,
    /// From the page's user space to the clip's: points, the origin at its
    /// bottom left as it was seen on screen, y up.
    to_clip: [f32; 6],
    size: [f32; 2],
    /// The polygon to cut to, in the clip's space, if it isn't the box.
    outline: Option<Vec<[f32; 2]>>,
    /// Whether the annotations on the page come too: not for a cut, which
    /// leaves them where they are.
    annotations: bool,
    /// Parts of the page erased since the last save, in its user space.
    erased: Vec<Vec<[f32; 2]>>,
    /// And those erased from one of an overlay's layers alone, by the layer.
    layer_erased: Vec<((u32, u16), Vec<[f32; 2]>)>,
    /// The one layer of an overlay to lift, if not all.
    only_layer: Option<(u32, u16)>,
    /// What the app draws over the page, lifted with it in this order.
    overlays: Vec<ClipOverlay>,
    frame_text: Option<(Vec<crate::domain::MeasureMarkup>, markup_model::Rect, usize)>,
    reply: Sender<Result<Lifted, String>>,
}

/// Where a clip was lifted from: the sheet's size, points across and down,
/// and the clip's corners on it, the drawing's bottom left first.
type Placed = ([f32; 2], [[f32; 2]; 4]);

/// A clip lifted: its drawing, and how many painting operators of the page
/// it kept and left out.
pub(super) struct Lifted {
    pub(super) art: ClipArt,
    kept: usize,
    dropped: usize,
}

impl Capture {
    /// Lifts the clip out of `doc`, the file as parsed, and sends it back.
    pub(super) fn run(mut self, doc: Result<&lopdf::Document, String>) {
        let started = std::time::Instant::now();
        let lifted = doc.and_then(|doc| {
            if let Some((words, bounds, pages)) = self.frame_text.take().filter(|(words, _, _)| !words.is_empty()) {
                let pdf = pdf_io::write::frame_text(&words, bounds, pages).map_err(|e| e.to_string())?;
                self.overlays.push(ClipOverlay::Pdf { pdf: Arc::new(pdf), placement: Matrix::IDENTITY, crop: None });
            }
            let options = ClipOptions { outline: self.outline.as_deref(), annotations: self.annotations, erased: &self.erased, layer_erased: &self.layer_erased, only_layer: self.only_layer, overlays: &self.overlays };
            let clipped = gpu_lines::clip_page(doc, self.page as u32 + 1, Matrix(self.to_clip), self.size, &options)?;
            Ok(Lifted { art: ClipArt::new(clipped.pdf, self.size.map(f64::from)), kept: clipped.kept, dropped: clipped.dropped })
        });
        crate::worker::trace(format_args!("clip: lifted in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0));
        let _ = self.reply.send(lifted);
    }
}

/// The affine map `f` is, found from where it takes three points: the one at
/// `(x0, y0)` and those `dx` along and `dy` up from it.
fn affine(f: impl Fn(f32, f32) -> [f32; 2], (x0, y0): (f32, f32), dx: f32, dy: f32) -> [f32; 6] {
    let [ox, oy] = f(x0, y0);
    let [px, py] = f(x0 + dx, y0);
    let [qx, qy] = f(x0, y0 + dy);
    let (a, b) = ((px - ox) / dx, (py - oy) / dx);
    let (c, d) = ((qx - ox) / dy, (qy - oy) / dy);
    [a, b, c, d, ox - a * x0 - c * y0, oy - b * x0 - d * y0]
}

/// How many points across and down a sheet with geometry `g` shows.
fn sheet_points(g: &PageGeometry) -> (f32, f32) {
    let (width, height) = (g.bounds.width(), g.bounds.height());
    if g.rotation % 2 == 1 { (height, width) } else { (width, height) }
}

/// The matrix taking a clip's drawing to screen points, placed on its page by
/// `placement` and the page drawn at `rect` with geometry `g`.
pub(super) fn drawing_to_screen(placement: [f64; 6], rect: Rect, g: &PageGeometry) -> [f64; 6] {
    let [a, b, c, d, e, f] = placement;
    let [x0, y0] = g.from_view_f64(0.0, 0.0);
    // Project onto the two orthogonal view axes. Use the geometry's inverse
    // so its quarter-turn and crop offsets apply without differencing screen positions.
    let axis = |[x, y]: [f64; 2], extent: f32| {
        let (x, y) = (x - x0, y - y0);
        let scale = f64::from(extent) / (x * x + y * y);
        move |dx, dy| (dx * x + dy * y) * scale
    };
    let across = axis(g.from_view_f64(1.0, 0.0), rect.width());
    let down = axis(g.from_view_f64(0.0, 1.0), rect.height());
    [across(a, b), down(a, b), across(c, d), down(c, d),
        f64::from(rect.min.x) + across(e - x0, f - y0), f64::from(rect.min.y) + down(e - x0, f - y0)]
}

/// The clip being lifted, and the clip on hand to paste.
#[derive(Default)]
pub(super) struct Clipping {
    /// Which of the area tools is in hand, if any.
    pub(super) tool: Option<AreaTool>,
    /// A clip being lifted: which tool is lifting it, and where it was on the
    /// sheet it comes from, for pasting it back in place.
    lifting: Option<(AreaTool, Placed, Receiver<Result<Lifted, String>>)>,
    pub(super) drawings: ClipDrawings,
    pub(super) crop: Option<super::crop::Draft>,
    pub(super) crop_capture: bool,
    /// A polygon being clicked round, on a sheet: its corners so far, in the
    /// user space of the page the sheet shows.
    pub(super) placing: Option<(usize, Vec<ClipPoint>)>,
    /// One incoming control per anchor after the first, straight edges included.
    controls: Vec<Option<ClipPoint>>,
    curve_press: Option<ClipCurvePress>,
    /// Owns the primary press through release, even after its edit is canceled.
    pub(super) curve_capture: bool,
    /// For automation: the lift being waited for, by number, and where to put
    /// its piece down once it's on the clipboard.
    pub(super) then: Option<Then>,
    /// What became of the last lift automation started.
    pub(super) outcome: Option<Outcome>,
    /// Numbers automation's lifts.
    pub(super) lifts: u64,
}

impl Clipping {
    fn drop_outline(&mut self) {
        self.placing = None;
        self.controls.clear();
        self.curve_press = None;
    }

    fn append_corner(&mut self, point: ClipPoint, control: Option<ClipPoint>) {
        if let Some((_, points)) = self.placing.as_mut() {
            self.controls.push(control);
            points.push(point);
        }
    }

    fn take_back_corner(&mut self) -> bool {
        if self.curve_press.take().is_some() {
            return true;
        }
        let Some((_, points)) = self.placing.as_mut() else { return false };
        points.pop();
        self.controls.pop();
        if points.is_empty() {
            self.drop_outline();
        }
        true
    }

    fn can_close(&self, anchors: usize, curved_close: bool) -> bool {
        anchors >= 3 || (anchors == 2 && (curved_close || self.controls.iter().any(Option::is_some)))
    }

    fn finished_outline(&self, close: Option<ClipPoint>) -> Option<(usize, Vec<ClipPoint>)> {
        let (sheet, points) = self.placing.as_ref()?;
        if !self.can_close(points.len(), close.is_some()) {
            return None;
        }
        let next = close.map(|control| (points[0], Some(control)));
        let samples = clip_samples(points, &self.controls, next, close.is_some());
        // Validate what's actually being lifted: two anchors can enclose a
        // D or a lens, but a flat or crossing sampled ring isn't a region.
        if !samples.iter().all(finite_clip_point)
            || !markup_model::geom::is_simple(&samples.iter().copied().map(clip_pt).collect::<Vec<_>>())
        {
            return None;
        }
        Some((*sheet, samples))
    }
}

/// What to do once automation's lift is done.
pub(super) struct Then {
    pub(super) lift: u64,
    /// Captured after the cut's own erasure. Arrangement revision + displayed
    /// index identifies a sheet even when several sheets show the same page.
    pub(super) target: crate::control::DocumentTarget,
    /// Capability of the request that started this lift, not the currently
    /// enabled server (which may now have a completely different grant).
    pub(super) admission: Option<crate::control::Admission>,
    /// The sheet to put it down on, and its middle there as seen (`put_down`):
    /// `None` for where it came from.
    pub(super) place: Option<(usize, Option<[f32; 2]>)>,
    pub(super) corners: Option<[markup_model::Pt; 4]>,
}

/// What came of a lift automation started: the size of the piece, in points,
/// and the rows of it put down, or why it couldn't be lifted.
pub(super) struct Outcome {
    pub(super) lift: u64,
    pub(super) result: Result<([f64; 2], Vec<RowId>), String>,
}

/// Frozen capture inputs, with no clipboard or document side effects. The receiver
/// is independent of the page-view tool so a control batch can stage art privately.
pub(super) struct PreparedLift {
    pub(super) capture: Capture,
    pub(super) result: Receiver<Result<Lifted, String>>,
    pub(super) blank: Option<PageGeometry>,
    placed: Placed,
    erase: Option<crate::domain::Erasure>,
}

/// Capture in unrotated source coordinates so reordering sheets does not change a view.
pub(super) fn frame_capture(doc: &Doc, page: usize, bounds: markup_model::Rect) -> PreparedLift {
    let size = [(bounds.max.x - bounds.min.x) as f32, (bounds.max.y - bounds.min.y) as f32];
    let to_clip = [1., 0., 0., 1., -bounds.min.x as f32, -bounds.min.y as f32];
    let (reply, result) = mpsc::channel();
    let blank = (!doc.in_file(page)).then(|| layout::flat_geometry(doc.sizes[page]));
    let erasures = || doc.session.erasures().iter().filter(|e| e.page == page);
    let capture = Capture {
        page: if blank.is_some() { 0 } else { page }, to_clip, size, outline: None, annotations: false,
        erased: erasures().filter(|e| e.layer.is_none()).map(|e| e.region.clone()).collect(),
        layer_erased: erasures().filter_map(|e| Some((e.layer?, e.region.clone()))).collect(),
        only_layer: None, overlays: overlays(doc, page, Some(bounds)), reply,
        frame_text: Some((doc.session.measures().iter().filter(|(m, _)| {
            m.page as usize == page && m.kind == MeasureKind::Text && doc.session.layers().is_visible(m.layer)
                && m.geometry.bounds().is_some_and(|b| b.intersects(&bounds))
                && !markup_model::story::words(m).is_some_and(|t| t.link.as_ref().and_then(|l| l.story.as_ref())
                    .map_or_else(|| t.text().contains("#frame="), |s| s.source.contains("#frame=")))
        }).map(|(m, _)| m.clone()).collect(), bounds, doc.arrange.sheets().len())),
    };
    PreparedLift { capture, result, blank, placed: (size, [[0.;2];4]), erase: None }
}

/// What starting a lift did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lift {
    /// Nothing: no document, no geometry for the sheet yet, or a box
    /// narrower than `LEAST_SIDE` as seen.
    Nothing,
    /// Erased, with nothing to lift.
    Erased,
    /// Lifting, on another thread; erased first for a cut.
    Started,
    /// A thread to lift it on couldn't be started.
    Failed,
}

impl App {
    /// Takes up one of the area tools, putting down any other.
    pub(super) fn take_up_area_tool(&mut self, tool: AreaTool) {
        self.set_measure_tool(None);
        self.tool = None;
        self.highlighter = false;
        self.clipping.drop_outline();
        self.clipping.tool = Some(tool);
    }

    /// Puts the area tool down, and any polygon half clicked round with it.
    pub(super) fn put_down_clip(&mut self) {
        self.clipping.tool = None;
        self.clipping.drop_outline();
    }

    /// A click with an area tool: one back on the first corner, or on the
    /// last (the second click of a double-click), closes the outline.
    pub(super) fn clip_click(&mut self, sheet: usize, pos: Pos2) {
        let Some(point) = self.pdf_point(sheet, pos).filter(finite_clip_point) else { return };
        let slack = measure::PICK_SLACK * self.points_per_screen(sheet);
        match self.clipping.placing.as_ref() {
            Some((on, points)) if *on == sheet => {
                let near_last = points.last().is_some_and(|&last| near_clip_point(last, point, slack));
                if self.clipping.can_close(points.len(), false) && (near_clip_point(points[0], point, slack) || near_last) {
                    self.finish_clip_outline();
                } else if !near_last && point != points[0] {
                    self.clipping.append_corner(point, None);
                }
            }
            _ => {
                self.clipping.drop_outline();
                self.clipping.placing = Some((sheet, vec![point]));
            }
        }
    }

    /// Defers an eligible Ctrl press until release. The press fixes the
    /// endpoint; motion sets the quadratic control in the pressed sheet.
    pub(super) fn start_clip_curve_press(&mut self, sheet: usize) -> bool {
        let Some((on, points)) = self.clipping.placing.as_ref() else { return false };
        if self.clipping.tool.is_none() || *on != sheet || points.is_empty() || self.drag.is_some() {
            return false;
        }
        let press = self.ctx.input(|i| i.events.iter().rev().find_map(|event| match *event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers } => Some((pos, modifiers)),
            _ => None,
        }));
        let Some((origin, _)) = press.filter(|(_, modifiers)| modifiers.command) else { return false };
        let Some(endpoint) = self.pdf_point(sheet, origin).filter(finite_clip_point) else { return false };
        let end = curve_end(points, endpoint, measure::PICK_SLACK * self.points_per_screen(sheet));
        self.clipping.curve_press = Some(ClipCurvePress { sheet, origin, end, control: None });
        self.clipping.curve_capture = true;
        true
    }

    /// Drops the pending segment, not the capture latch. The routing layer
    /// must still swallow this gesture through release.
    pub(super) fn cancel_clip_curve_press(&mut self) {
        self.clipping.curve_press = None;
    }

    /// Replay motion and release even if the pointer has left the sheet or
    /// if the entire gesture was delivered in one frame.
    pub(super) fn update_clip_curve_press(&mut self, fresh: bool) {
        use egui::{Event, PointerButton::Primary};
        let (focused, down) = self.ctx.input(|i| (i.focused, i.pointer.primary_down()));
        self.clipping.curve_capture &= focused && down;
        let Some(mut press) = self.clipping.curve_press.take() else { return };
        self.ctx.request_repaint();
        if !focused {
            return;
        }
        let click_dist = self.ctx.options(|o| o.input_options.max_click_dist);
        let (events, clicked) = self.ctx.input(|i| {
            let start = if fresh {
                i.events.iter().rposition(|event| matches!(event, Event::PointerButton { button: Primary, pressed: true, .. })).map_or(0, |n| n + 1)
            } else {
                0
            };
            (i.events[start..].to_vec(), i.pointer.button_clicked(Primary))
        });
        for event in events {
            let (pos, released) = match event {
                Event::PointerMoved(pos) => (pos, false),
                Event::PointerButton { pos, button: Primary, pressed: false, .. } => (pos, true),
                Event::PointerGone | Event::PointerButton { button: Primary, pressed: true, .. } => return,
                _ => continue,
            };
            if !press.follow(self, pos, click_dist) {
                return;
            }
            if released {
                if let Some(control) = press.control {
                    match press.end {
                        CurveEnd::Next(endpoint) => self.clipping.append_corner(endpoint, Some(control)),
                        CurveEnd::Close(_) => self.close_clip_outline(Some(control)),
                        CurveEnd::Ignore => {}
                    }
                } else if clicked && self.page_rects.get(&press.sheet).is_some_and(|rect| rect.contains(pos)) {
                    self.clip_click(press.sheet, pos);
                }
                return;
            }
        }
        if down {
            self.clipping.curve_press = Some(press);
        }
    }

    /// The outline in PDF user space, with its pending edge (the pointer
    /// when idle, or the captured incoming/closing curve during a drag).
    /// The painter closes the polygon implicitly, just like the region ops.
    pub(super) fn clip_preview(&self, sheet: usize) -> Option<Vec<(f32, f32)>> {
        let (on, points) = self.clipping.placing.as_ref()?;
        if *on != sheet {
            return None;
        }
        let (next, closing) = if let Some(mut press) = self.clipping.curve_press {
            use egui::{Event, PointerButton::Primary};
            // The viewer paints before dispatching input. Read current motion
            // up through release (not pointer movement after release).
            let click_dist = self.ctx.options(|o| o.input_options.max_click_dist);
            self.ctx.input(|i| {
                for event in &i.events {
                    match *event {
                        Event::PointerMoved(pos) => { if !press.follow(self, pos, click_dist) { break; } }
                        Event::PointerButton { pos, button: Primary, pressed: false, .. } => {
                            press.follow(self, pos, click_dist);
                            break;
                        }
                        Event::PointerGone | Event::PointerButton { button: Primary, pressed: true, .. } => break,
                        _ => {}
                    }
                }
            });
            match press.end {
                CurveEnd::Next(point) => (Some((point, press.control)), false),
                CurveEnd::Close(point) => (Some((point, press.control)), true),
                CurveEnd::Ignore => (None, false),
            }
        } else {
            let slack = measure::PICK_SLACK * self.points_per_screen(sheet);
            let next = self.ctx.pointer_latest_pos()
                .filter(|pos| self.page_rects.get(&sheet).is_some_and(|rect| rect.contains(*pos)))
                .and_then(|pos| self.pdf_point(sheet, pos))
                .filter(finite_clip_point)
                .filter(|&point| !points.last().is_some_and(|&last| near_clip_point(last, point, slack))
                    && point != points[0]
                    && !(self.clipping.can_close(points.len(), false) && near_clip_point(points[0], point, slack)));
            (next.map(|point| (point, None)), false)
        };
        Some(clip_samples(points, &self.clipping.controls, next, closing))
    }

    /// Click, Enter, and a dragged closing edge all use the same outline
    /// validation and lift path (including the minimum size in `lift_as`).
    pub(super) fn finish_clip_outline(&mut self) {
        self.close_clip_outline(None);
    }

    fn close_clip_outline(&mut self, control: Option<ClipPoint>) {
        let outline = self.clipping.finished_outline(control);
        self.clipping.drop_outline();
        if let Some((sheet, points)) = outline {
            self.lift(sheet, &points, true);
        }
    }

    /// Takes back a whole logical segment, not a sampled edge.
    pub(super) fn take_back_clip_corner(&mut self) -> bool {
        self.clipping.take_back_corner()
    }

    /// Esc, Enter and Backspace while a polygon is being clicked round: Esc
    /// drops it, Enter closes it, Backspace takes back a corner. Taken
    /// before the tools' own keys, so Esc drops the polygon before the tool.
    pub(super) fn clip_outline_keys(&mut self, ctx: &egui::Context) {
        if self.clipping.placing.is_none() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let (escape, enter, back) = ctx.input_mut(|i| {
            (i.consume_key(Modifiers::NONE, Key::Escape)
                || (self.clipping.curve_capture && i.consume_key(Modifiers::COMMAND, Key::Escape)),
                i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Backspace))
        });
        if escape {
            self.clipping.drop_outline();
        } else if enter {
            self.finish_clip_outline();
        } else if back {
            self.take_back_clip_corner();
        }
    }

    /// Starts the Clip tool's box, unless a polygon is being clicked round.
    pub(super) fn start_clip(&mut self, sheet: usize, pos: Pos2) {
        if self.clipping.placing.is_some() {
            return;
        }
        if let Some(point) = self.pdf_point(sheet, pos) {
            self.drag = Some(Drag::Clip { sheet, start: point, end: point });
            self.popup = None;
        }
    }

    /// Letting go of the Clip tool's box: what it covers is lifted out, on
    /// the thread reading the pages, and put on the clipboard when it's done.
    pub(super) fn finish_clip(&mut self, sheet: usize, start: (f32, f32), end: (f32, f32)) {
        self.lift(sheet, &[start, end], false);
    }

    /// Lifts out what's within `points` -- in the user space of the page
    /// sheet `sheet` shows -- on the thread reading the pages, and puts it on
    /// the clipboard when it's done: the box round them, or with `outline`
    /// only what's inside the polygon they make, the rest of the box clear.
    fn lift(&mut self, sheet: usize, points: &[(f32, f32)], outline: bool) {
        let tool = self.clipping.tool.unwrap_or(AreaTool::Clip);
        self.lift_as(tool, sheet, points, outline);
    }

    /// What `lift` does, with `tool` -- and what the Cut and Erase tools do
    /// for automation, which says which tool rather than holding one.
    pub(super) fn lift_as(&mut self, tool: AreaTool, sheet: usize, points: &[(f32, f32)], outline: bool) -> Lift {
        let Some(plan) = self.prepare_lift(tool, sheet, points, outline) else { return Lift::Nothing };
        let PreparedLift { capture, result: lifting, blank, placed, erase } = plan;
        if let Some(erase) = erase {
            self.doc.as_mut().unwrap().session.apply(Command::Erase(erase));
            if tool == AreaTool::Erase { return Lift::Erased; }
        }
        let doc = self.doc.as_ref().unwrap();
        let clipping = tool == AreaTool::Clip;
        // The thread reading the pages has the file parsed already; with no
        // GPU there's none, so parse the same immutable revision off thread.
        let capture = match doc.render.reader.as_ref().filter(|_| blank.is_none()) {
            Some(reader) => reader.capture(capture).err(),
            None => Some(capture),
        };
        if let Some(capture) = capture {
            let snapshot = doc.snapshot.clone();
            let ctx = self.ctx.clone();
            let run = move || {
                let parsed = match blank {
                    Some(g) => Ok(crate::annots::blank_sheet(g)),
                    None => lopdf::Document::load_mem(snapshot.bytes()).map_err(|e| e.to_string()),
                };
                capture.run(parsed.as_ref().map_err(Clone::clone));
                ctx.request_repaint();
            };
            if std::thread::Builder::new().name("clip".into()).spawn(run).is_err() {
                self.toast("Couldn't start clipping.".to_owned());
                return Lift::Failed;
            }
        }
        // A lift replaces the one before; automation waiting on that one is told.
        if let Some(then) = self.clipping.then.take() {
            self.clipping.outcome = Some(Outcome { lift: then.lift, result: Err("Another clip or cut replaced it before it finished".to_owned()) });
        }
        self.clipping.lifting = Some((tool, placed, lifting));
        self.toast(if clipping { "Clipping…" } else { "Cutting…" }.to_owned());
        Lift::Started
    }

    /// Snapshot the same capture geometry, drawing and overlays as the manual tool.
    pub(super) fn prepare_lift(&self, tool: AreaTool, sheet: usize, points: &[(f32, f32)], outline: bool) -> Option<PreparedLift> {
        let doc = self.doc.as_ref()?;
        let (page, g) = (doc.sheet_page(sheet)?, doc.sheet_geometry(sheet)?);
        // The box as it was seen: the sheet's own left, right, top and bottom,
        // however it and its page are turned.
        let (across, down) = sheet_points(&g);
        let seen: Vec<(f32, f32)> = points.iter().map(|&(x, y)| g.to_view(x, y)).collect();
        let (mut left, mut right, mut top, mut bottom) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for &(fx, fy) in &seen {
            (left, right, top, bottom) = (left.min(fx), right.max(fx), top.min(fy), bottom.max(fy));
        }
        let size = [(right - left) * across, (bottom - top) * down];
        if size[0] < LEAST_SIDE || size[1] < LEAST_SIDE {
            return None;
        }
        let to_clip = affine(
            |x, y| {
                let (fx, fy) = g.to_view(x, y);
                [(fx - left) * across, (bottom - fy) * down]
            },
            (g.bounds.left, g.bounds.bottom),
            g.bounds.width().max(1.0),
            g.bounds.height().max(1.0),
        );
        // The area on the page, in its user space: the sampled outline, or
        // the box's four corners, which a quarter-turned sheet keeps square.
        let region: Vec<[f32; 2]> = match outline {
            true => points.iter().map(|&(x, y)| [x, y]).collect(),
            false => [(left, top), (right, top), (right, bottom), (left, bottom)].iter().map(|&(fx, fy)| g.from_view(fx, fy).into()).collect(),
        };
        let here = || doc.session.erasures().iter().filter(|e| e.page == page);
        let erased: Vec<Vec<[f32; 2]>> = here().filter(|e| e.layer.is_none()).map(|e| e.region.clone()).collect();
        let layer_erased: Vec<((u32, u16), Vec<[f32; 2]>)> = here().filter_map(|e| Some((e.layer?, e.region.clone()))).collect();
        let layer = self.working_layer();
        let erase = (tool != AreaTool::Clip).then(|| crate::domain::Erasure { page, region, layer });
        let outline = outline.then(|| seen.iter().map(|&(fx, fy)| [(fx - left) * across, (bottom - fy) * down]).collect());
        let (reply, lifting) = mpsc::channel();
        // A clip is a picture of everything there; a cut is the drawing that
        // leaves the page, which markups and other programs' stamps don't.
        let clipping = tool == AreaTool::Clip;
        let overlays = if clipping { overlays(doc, page, None) } else { Vec::new() };
        let blank = (!doc.in_file(page)).then_some(g);
        let capture = Capture { page: if blank.is_some() { 0 } else { page }, to_clip, size, outline, annotations: clipping, erased, layer_erased, only_layer: layer, overlays, frame_text: None, reply };
        let placed = ([across, down], [[left * across, bottom * down], [right * across, bottom * down], [right * across, top * down], [left * across, top * down]]);
        Some(PreparedLift { capture, result: lifting, blank, placed, erase })
    }

    /// Whether a clip or cut is being lifted now.
    pub(super) fn is_lifting(&self) -> bool {
        self.clipping.lifting.is_some()
    }

    /// The UI thread starts the completion here. Do not publish even to the
    /// shared clipboard until the original assistant request is revalidated.
    fn finish_lift(&mut self, copied: Copied, size: [f64; 2], done: &str) {
        let Some(then) = self.clipping.then.take() else {
            self.hold(copied);
            self.toast(done.to_owned());
            return;
        };
        let result = self.check_lift_completion(&then).and_then(|()| {
            let rows = if let Some((sheet, at)) = then.place {
                let rows = self.put_down_with_corners(copied.clone(), sheet, at, then.corners);
                if rows.is_empty() {
                    return Err("Nothing could be placed on that sheet".to_owned());
                }
                rows
            } else {
                Vec::new()
            };
            self.hold(copied);
            Ok((size, rows))
        });
        self.toast(result.as_ref().map_or_else(|why| why.clone(), |_| done.to_owned()));
        self.clipping.outcome = Some(Outcome { lift: then.lift, result });
    }

    fn fail_lift(&mut self, error: String) {
        if let Some(then) = self.clipping.then.take() {
            self.clipping.outcome = Some(Outcome { lift: then.lift, result: Err(error) });
        }
    }

    /// Once a frame: takes a clip lifted since the last, onto the clipboard,
    /// and sends clips' drawings up to the GPU.
    pub(super) fn clip_results(&mut self, ctx: &egui::Context) {
        self.settle_crop();
        if !ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_released()) {
            self.clipping.crop_capture = false;
        }
        if let Some((tool, placed, lifting)) = &self.clipping.lifting {
            let (tool, (sheet, corners)) = (*tool, *placed);
            let done = if tool == AreaTool::Cut { "Cut" } else { "Clipped" };
            match lifting.try_recv() {
                Ok(Ok(lifted)) => {
                    self.clipping.lifting = None;
                    crate::worker::trace(format_args!("clip: kept {} of {} painted, {} bytes", lifted.kept, lifted.kept + lifted.dropped, lifted.art.pdf.len()));
                    let size = lifted.art.size;
                    let copied = Copied::clip(lifted.art, sheet, corners);
                    self.finish_lift(copied, size, done);
                }
                Ok(Err(error)) => {
                    self.clipping.lifting = None;
                    self.toast(format!("Couldn't clip that: {error}"));
                    self.fail_lift(error);
                }
                Err(TryRecvError::Disconnected) => {
                    self.clipping.lifting = None;
                    self.toast("Couldn't clip that.".to_owned());
                    self.fail_lift("The lift stopped without a result".to_owned());
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
            }
        }
        if let Some(gpu) = &self.gpu {
            gpu.advance_clips(&mut self.clipping.drawings, Self::now(ctx), ctx);
        }
    }

    /// Resizes clip `id` by its corner `corner`, to the pointer at `pos`.
    pub(super) fn drag_clip_corner(&mut self, sheet: usize, id: MarkupId, corner: usize, pos: Pos2) {
        let Some(point) = self.pdf_point(sheet, pos) else { return };
        let least = f64::from(LEAST_SIDE * 4.0 * self.points_per_screen(sheet));
        let Some(doc) = self.doc.as_mut() else { return };
        let Some(markup) = doc.session.measures().get(id) else { return };
        let Geometry::Polygon { pts, .. } = &markup.geometry else { return };
        let to = Pt::new(f64::from(point.0), f64::from(point.1));
        let Some(corners) = markup_model::clip_resized(pts, corner, to, least) else { return };
        let mut resized = markup.clone();
        resized.geometry = Geometry::Polygon { pts: corners, holes: Vec::new() };
        // One change while the drag lasts, so undo takes the whole resize back.
        doc.session.apply_merged(Command::ChangeMeasure(Box::new(resized)));
    }
}

/// What the app draws over page `page` rather than the file: its highlights,
/// the clips on it, markups not yet saved, and its measurements, in the
/// order the screen paints them. Each as a content stream in the page's user
/// space, as a file would hold it -- which is what saving would write.
fn overlays(doc: &Doc, page: usize, live: Option<markup_model::Rect>) -> Vec<ClipOverlay> {
    let mut out = Vec::new();

    // Highlights darken what's under them, as a highlighter does.
    let mut ops = String::new();
    for e in doc.session.highlights().iter().filter(|e| e.hl.page == page) {
        let [r, g, b] = e.hl.color;
        ops += &format!("{r} {g} {b} rg\n");
        for q in &e.hl.quads {
            ops += &format!("{} {} {} {} re f\n", q.left, q.bottom, q.width(), q.height());
        }
    }
    if !ops.is_empty() {
        let resources = dictionary! { "ExtGState" => dictionary! { "M" => dictionary! { "Type" => "ExtGState", "BM" => "Multiply" } } };
        out.push(ClipOverlay::Content { content: format!("/M gs\n{ops}").into_bytes(), resources, patterns: Vec::new() });
    }

    // Hidden layers are left out of what is lifted, and the rest goes down back to front.
    let mut measures: Vec<_> = doc.session.measures().stacked_measured(page as u32, doc.session.layers());
    if let Some(bounds) = live {
        // Frames and their projections never feed another projection, even on
        // the same sheet. This removes direct and transitive capture cycles.
        measures.retain(|(m, _)| markup_model::frames::source(m).is_none() && markup_model::frames::names(m).next().is_none()
            && m.geometry.bounds().is_some_and(|b| b.intersects(&bounds)));
    }
    for (m, _) in measures.iter().filter(|(m, _)| m.kind == MeasureKind::Clip) {
        let (Some(art), Geometry::Polygon { pts, .. }) = (&m.extras.clip, &m.geometry) else { continue };
        if let Some(placement) = art.placement(pts) {
            let crop = art.is_cropped().then(|| art.crop.map(|v| v as f32));
            out.push(ClipOverlay::Pdf { pdf: Arc::clone(&art.pdf), placement: Matrix(placement.map(|v| v as f32)), crop });
        }
    }

    // The file draws saved markups itself; only new ones are the app's.
    for e in doc.session.markups().iter().filter(|e| e.markup.page == page && e.markup.key.is_none()) {
        let (content, resources, tile) = crate::markup::appearance(&e.markup);
        let patterns = tile.into_iter().map(|t| (t.name, t.dict, t.content)).collect();
        out.push(ClipOverlay::Content { content, resources, patterns });
    }

    let scale = scale::page_scale(doc, page);
    let units = scale.map_or(Default::default(), |s| s.display);
    let precision = scale.map_or(Default::default(), |s| s.precision);
    for (m, measured) in measures.iter().filter(|(m, _)| !matches!(m.kind, MeasureKind::Clip | MeasureKind::Text)) {
        let label = match &measured.result {
            Ok(q) => q.text(m.kind, &units, precision),
            Err(e) => Some(e.to_string()),
        };
        let look = pdf_io::appearance::appearance(m, label.as_deref());
        let patterns = look.patterns.iter().map(|t| (t.name.clone(), t.dict.clone(), t.content.clone())).collect();
        out.push(ClipOverlay::Content { content: look.content, resources: look.resources, patterns });
    }
    out
}

/// Draw clips and current frame artwork in both page and overview mode.
/// A crop draft overrides its clip in place, optionally dimming hidden areas.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_clips(
    painter: &egui::Painter,
    gpu: Option<&Gpu>,
    drawings: &mut ClipDrawings,
    rect: Rect,
    g: &PageGeometry,
    view: Rect,
    active: Option<MarkupId>,
    picked: &[MarkupId],
    now: f64,
    clips: &[super::measure::Stacked],
    draft: Option<(MarkupId, &ClipArt, &[Pt], bool)>,
    live: Option<&markup_model::frames::Artwork>,
) {
    let ctx = painter.ctx().clone();
    let at = |p: Pt| {
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    for &(m, _) in clips {
        let Geometry::Polygon { pts, .. } = &m.geometry else { continue };
        let source = markup_model::frames::source(m);
        let latest = source.and_then(|id| live?.get(&id.to_nm()));
        let (art, pts, dim_hidden) = match draft {
            Some((id, art, pts, dim_hidden)) if id == m.id => (Some(art), pts, dim_hidden && art.is_cropped()),
            _ => (latest.or(m.extras.clip.as_ref()), pts.as_slice(), false),
        };
        let corners: Vec<Pos2> = pts.iter().map(|&p| at(p)).collect();
        let mut bounds = Rect::from_points(&corners);
        if dim_hidden {
            if let Some(whole) = art.and_then(|art| art.corners_cropped_to(pts, [0.0, 0.0, art.size[0], art.size[1]])) {
                bounds = Rect::from_points(&whole.into_iter().map(at).collect::<Vec<_>>());
            }
        }
        let shown = bounds.intersect(view).intersect(painter.clip_rect());
        if !shown.is_positive() {
            continue;
        }
        if source.is_some() && live.is_some() && latest.is_none() {
            painter.text(bounds.center(), egui::Align2::CENTER_CENTER, "Frame unavailable", egui::FontId::proportional(13.), DANGER);
            continue;
        }
        let drawn = match (gpu, art) {
            (Some(gpu), Some(art)) => match gpu.clip_drawing(drawings, art, now, &ctx) {
                ClipShown::Ready(uploaded) => match art.placement(pts) {
                    Some(placement) => {
                        let crop = art.is_cropped().then(|| art.crop.map(|v| v as f32));
                        gpu.paint_clip(painter, uploaded, drawing_to_screen(placement, rect, g), shown, crop, dim_hidden);
                        true
                    }
                    None => false,
                },
                ClipShown::Coming => false,
                ClipShown::Failed => false,
            },
            _ => false,
        };
        // Its outline while its drawing is on its way, or where there's no GPU
        // to draw it.
        if !drawn {
            let ring: Vec<Pos2> = corners.iter().copied().chain(corners.first().copied()).collect();
            painter.extend(Shape::dashed_line(&ring, Stroke::new(1.0, SUBTLE), 4.0, 3.0));
        }
        if active == Some(m.id) || picked.contains(&m.id) {
            let ring: Vec<Pos2> = corners.iter().copied().chain(corners.first().copied()).collect();
            painter.add(Shape::line(ring, Stroke::new(1.5, ACCENT)));
        }
    }
}

/// Paints what's been erased from page `page` since the last save, drawn at
/// `rect` with geometry `g`: paper, over the page's drawing and under what's
/// marked up on it, until the save writes the erasures into the page itself.
pub(super) fn paint_erasures(painter: &egui::Painter, doc: &Doc, page: usize, rect: Rect, g: &PageGeometry) {
    let at = |p: Pt| {
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    // Those just saved, too, until the page is drawn again without them.
    let written = doc.render.erasures_written.iter().filter(|_| doc.render.redraw.contains(&page));
    // One erased from an overlay's layer alone isn't paper: the renderer masks
    // that layer out there, and the other shows through (`layer_masks`).
    for erasure in doc.session.erasures().iter().chain(written).filter(|e| e.page == page && e.layer.is_none()) {
        let ring: Vec<Pt> = erasure.region.iter().map(|&[x, y]| Pt::new(f64::from(x), f64::from(y))).collect();
        // Cut into triangles: a polygon clicked round needn't be convex.
        let mut mesh = egui::Mesh::default();
        for triangle in markup_model::geom::triangulate(&ring) {
            let first = mesh.vertices.len() as u32;
            for corner in triangle {
                mesh.colored_vertex(at(corner), Color32::WHITE);
            }
            mesh.add_triangle(first, first + 1, first + 2);
        }
        painter.add(Shape::mesh(mesh));
    }
}

/// Draws the polygon being clicked round on the sheet drawn at `rect` with
/// geometry `g`: its corners, and the pointer as the next, back round to the
/// first.
pub(super) fn paint_clip_outline(painter: &egui::Painter, rect: Rect, g: &PageGeometry, points: &[(f32, f32)], pointer: Option<Pos2>) {
    let at = |(x, y): (f32, f32)| {
        let (fx, fy) = g.to_view(x, y);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let mut ring: Vec<Pos2> = points.iter().map(|&p| at(p)).collect();
    ring.extend(pointer.filter(|p| rect.contains(*p)));
    // Outlined only: a polygon clicked round needn't be convex, and egui
    // fills only those.
    let mut closed = ring.clone();
    closed.extend(ring.first().copied());
    painter.extend(Shape::dashed_line(&closed, Stroke::new(1.5, ACCENT), 6.0, 4.0));
    // The ring may have hundreds of samples, not logical corners. Mark
    // only the first anchor, which is also the curved-close target.
    if let Some(&first) = ring.first() {
        painter.circle_filled(first, 3.0, ACCENT);
    }
}

/// Draws the Clip tool's box as it's dragged out on the sheet drawn at
/// `rect` with geometry `g`.
pub(super) fn paint_clip_box(painter: &egui::Painter, rect: Rect, g: &PageGeometry, start: (f32, f32), end: (f32, f32)) {
    let at = |(x, y): (f32, f32)| {
        let (fx, fy) = g.to_view(x, y);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let area = Rect::from_two_pos(at(start), at(end));
    painter.rect_filled(area, CornerRadius::ZERO, ACCENT.gamma_multiply(0.06));
    let ring = [area.left_top(), area.right_top(), area.right_bottom(), area.left_bottom(), area.left_top()];
    painter.extend(Shape::dashed_line(&ring, Stroke::new(1.5, ACCENT), 6.0, 4.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_crop_maps_to_the_visible_frame_at_all_sheet_turns() {
        let crop = [20.0, 35.0, 100.0, 75.0];
        let art = ClipArt::new(Vec::new(), [180.0, 120.0]).with_crop(crop);
        let corners = art.corners(Pt::new(123.0, 140.0), Pt::new(0.6, 0.8), Pt::new(-0.8, 0.6), 1.25);
        let placement = art.placement(&corners).unwrap();
        for rotation in 0..4 {
            let g = PageGeometry { rotation, bounds: PdfBox { left: 17.0, bottom: 23.0, right: 617.0, top: 823.0 } };
            for zoom in [0.05, 1.0, 8.0] {
                let rect = Rect::from_min_size(pos2(-140.0, 20.0), vec2(900.0, 700.0) * zoom);
                let [a, b, c, d, e, f] = drawing_to_screen(placement, rect, &g);
                let [l, bot, r, t] = crop;
                for ([x, y], p) in [[l, bot], [r, bot], [r, t], [l, t]].into_iter().zip(&corners) {
                    let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
                    let expected = rect.min + vec2(fx * rect.width(), fy * rect.height());
                    let actual = pos2((a * x + c * y + e) as f32, (b * x + d * y + f) as f32);
                    assert!(actual.distance(expected) < 0.001, "{actual:?} != {expected:?} at turn {rotation}, zoom {zoom}");
                }
            }
        }
    }

    #[test]
    fn undo_removes_a_logical_corner_with_its_incoming_control() {
        let mut clipping = Clipping { placing: Some((2, vec![(10.0, 20.0)])), ..Default::default() };
        clipping.append_corner((300.0, 20.0), Some((100.0, -80.0)));
        clipping.append_corner((300.0, 200.0), None);
        assert!(clipping.finished_outline(None).unwrap().1.len() > 3);
        assert!(clipping.take_back_corner());
        assert_eq!(clipping.placing.as_ref().unwrap().1.len(), 2, "samples aren't logical anchors");
        assert_eq!(clipping.controls, [Some((100.0, -80.0))]);
        assert!(clipping.take_back_corner());
        assert!(clipping.controls.is_empty());
        assert_eq!(clipping.placing.as_ref().unwrap().1, [(10.0, 20.0)]);
        assert!(clipping.take_back_corner());
        assert!(!clipping.take_back_corner());
    }

    #[test]
    fn closing_checks_the_sampled_ring_and_snaps_to_the_first_anchor() {
        let mut clipping = Clipping { placing: Some((2, vec![(0.0, 0.0)])), ..Default::default() };
        clipping.append_corner((100.0, 0.0), None);
        clipping.append_corner((100.0, 100.0), None);
        let (_, points) = clipping.placing.as_ref().unwrap();
        assert_eq!(curve_end(points, (1.0, 2.0), 4.0), CurveEnd::Close(points[0]));
        assert_eq!(curve_end(points, (101.0, 100.0), 4.0), CurveEnd::Ignore);
        assert_eq!(clipping.finished_outline(None).unwrap().1, *points);
        let (sheet, ring) = clipping.finished_outline(Some((0.0, 100.0))).unwrap();
        assert_eq!(sheet, 2);
        assert_eq!(ring[..3], points[..]);
        assert!(ring.len() > 3 && ring.last() != ring.first());
        assert!(clipping.finished_outline(Some((200.0, 100.0))).is_none(), "closing edge crosses the right edge");
    }

    #[test]
    fn two_anchors_can_close_a_d_or_lens_but_not_a_flat_ring() {
        let a = (0.0, 0.0);
        let b = (100.0, 0.0);
        let mut clipping = Clipping { placing: Some((0, vec![a])), ..Default::default() };
        clipping.append_corner(b, None);
        assert_eq!(curve_end(&[a, b], a, 4.0), CurveEnd::Close(a));
        assert!(clipping.finished_outline(None).is_none());
        assert!(clipping.finished_outline(Some((50.0, 0.0))).is_none());
        let close = (50.0, -50.0);
        let (_, d) = clipping.finished_outline(Some(close)).unwrap();
        assert_eq!(d[..2], [a, b]);
        assert!(d.len() > 2 && d.iter().skip(2).all(|&(_, y)| y < 0.0));
        clipping.take_back_corner();
        clipping.append_corner(b, Some((50.0, 50.0)));
        let (_, d) = clipping.finished_outline(None).unwrap();
        assert_eq!((d.first(), d.last()), (Some(&a), Some(&b)));
        let (_, lens) = clipping.finished_outline(Some(close)).unwrap();
        assert!(lens.iter().any(|&(_, y)| y > 0.0) && lens.iter().any(|&(_, y)| y < 0.0));
        assert_eq!(lens.iter().filter(|&&point| point == a).count(), 1);
    }

    #[test]
    fn reversed_incoming_and_closing_bends_match_the_preview_on_a_rotated_sheet() {
        use egui::{Event, PointerButton::Primary};
        let (mut app, ctx) = super::super::tests::app_with_a_document();
        let geometry = PageGeometry { rotation: 1, bounds: PdfBox { left: 17.0, bottom: 23.0, right: 617.0, top: 823.0 } };
        app.doc.as_mut().unwrap().geometry = vec![Some(geometry); 3];
        app.page_rects.insert(0, Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 600.0)));
        app.take_up_area_tool(AreaTool::Erase);
        let (a, b, c) = (pos2(200.0, 160.0), pos2(550.0, 160.0), pos2(550.0, 430.0));
        let (b_drag, a_drag) = (pos2(725.0, 225.0), pos2(25.0, 70.0));
        // Explicit screen-space reflections, deliberately independent of
        // incoming_control. Closing is around a, not the off-centre press.
        let (b_control, a_control) = (pos2(375.0, 95.0), pos2(375.0, 250.0));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let button = |pos, pressed| Event::PointerButton { pos, button: Primary, pressed, modifiers: ctrl };
        let mut frame = |events, action: &mut dyn FnMut(&mut App)| {
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| action(&mut app));
            output.textures_delta.clear();
        };
        frame(vec![Event::PointerMoved(b)], &mut |app| {
            app.clip_click(0, a);
            assert_eq!(app.clip_preview(0).unwrap(), [app.pdf_point(0, a).unwrap(), app.pdf_point(0, b).unwrap()]);
            assert!(app.clip_preview(1).is_none());
        });
        frame(vec![button(b, true)], &mut |app| {
            assert!(app.start_clip_curve_press(0));
            app.update_clip_curve_press(true);
        });
        frame(vec![Event::PointerMoved(b_drag)], &mut |app| {
            let pdf = |pos| app.pdf_point(0, pos).unwrap();
            let expected = clip_samples(&[pdf(a)], &[], Some((pdf(b), Some(pdf(b_control)))), false);
            assert_eq!(app.clip_preview(0).unwrap(), expected);
            app.update_clip_curve_press(false);
        });
        frame(vec![button(b_drag, false)], &mut |app| {
            app.update_clip_curve_press(false);
            assert!(!app.clipping.curve_capture);
            assert_eq!(app.clipping.controls, [Some(app.pdf_point(0, b_control).unwrap())]);
        });
        let mut preview = Vec::new();
        frame(vec![button(a + vec2(1.0, 1.0), true), Event::PointerMoved(a_drag)], &mut |app| {
            assert!(app.start_clip_curve_press(0));
            app.update_clip_curve_press(true);
            assert!(app.clipping.curve_capture);
            let pdf = |pos| app.pdf_point(0, pos).unwrap();
            let expected = clip_samples(&[pdf(a), pdf(b)], &[Some(pdf(b_control))], Some((pdf(a), Some(pdf(a_control)))), true);
            let shown = app.clip_preview(0).unwrap();
            assert_eq!(shown, expected);
            preview = shown.into_iter().map(|(x, y)| [x, y]).collect();
            assert!(preview.len() > 3 && preview.last() != preview.first());
            assert!(app.doc.as_ref().unwrap().session.erasures().is_empty());
        });
        frame(vec![button(a_drag, false), Event::PointerMoved(c)], &mut |app| {
            let release_preview: Vec<_> = app.clip_preview(0).unwrap().into_iter().map(|(x, y)| [x, y]).collect();
            assert_eq!(release_preview, preview, "motion after release doesn't move the closing control");
            app.update_clip_curve_press(false);
            assert!(!app.clipping.curve_capture && app.clip_preview(0).is_none());
            assert_eq!(app.doc.as_ref().unwrap().session.erasures()[0].region, preview);
            app.clip_click(0, a);
        });
        frame(vec![button(b, true), button(b, false)], &mut |app| {
            assert!(app.start_clip_curve_press(0));
            app.update_clip_curve_press(true);
            assert_eq!(app.clipping.controls, [None], "a Ctrl-click still places a straight edge");
        });
        frame(vec![button(c, true), Event::PointerMoved(a_drag)], &mut |app| {
            assert!(app.start_clip_curve_press(0));
            app.update_clip_curve_press(true);
            assert!(app.take_back_clip_corner(), "undo cancels the pending edge first");
            assert!(app.clipping.curve_capture);
        });
        frame(vec![button(a_drag, false)], &mut |app| {
            app.update_clip_curve_press(false);
            assert!(!app.clipping.curve_capture);
            assert_eq!(app.clipping.placing.as_ref().unwrap().1.len(), 2);
            assert_eq!(app.doc.as_ref().unwrap().session.erasures().len(), 1);
        });
    }

    #[test]
    fn an_affine_map_is_found_from_three_points() {
        let m = Matrix([0.0, -2.0, 2.0, 0.0, 10.0, 600.0]);
        let found = affine(|x, y| m.apply([x, y]), (100.0, 50.0), 500.0, 700.0);
        for (a, b) in found.iter().zip(m.0) {
            assert!((a - b).abs() < 1e-3, "{found:?}");
        }
    }

    #[test]
    fn a_box_on_a_turned_sheet_is_lifted_the_way_it_was_seen() {
        // A portrait page shown a quarter turn clockwise: the page's left
        // edge is along the top of the screen.
        let g = PageGeometry { rotation: 1, bounds: crate::domain::PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } };
        let (across, down) = sheet_points(&g);
        assert_eq!((across, down), (800.0, 600.0));
        let to_clip = affine(
            |x, y| {
                let (fx, fy) = g.to_view(x, y);
                [fx * across, (1.0 - fy) * down]
            },
            (0.0, 0.0),
            600.0,
            800.0,
        );
        let m = Matrix(to_clip);
        // The page's bottom left is at the top left of the screen.
        let [x, y] = m.apply([0.0, 0.0]);
        assert!((x - 0.0).abs() < 1e-3 && (y - 600.0).abs() < 1e-3, "{x}, {y}");
        // Up the page is to the right on the screen.
        let [x, y] = m.apply([0.0, 100.0]);
        assert!((x - 100.0).abs() < 1e-3 && (y - 600.0).abs() < 1e-3, "{x}, {y}");
    }

}
