//! Measurement, polygon, curve and split-path placement and rendering, including gradient fills.
//! PATH: src/app/measure.rs
//! CONSUMED BY: the viewer, tool previews and app/control/markups.
//!
//! Clicks place anchors; Ctrl-drag bends incoming or closing edges opposite
//! the drag. This also creates curved Line, Arrow and Pen strokes. Measurements
//! show their value before the shape is finished. Split places unsnapped
//! anchors on press, then edits crossed markups together. A
//! measurement is a markup in the session like any other change: it undoes,
//! counts as unsaved work, and is written as a standard measurement
//! annotation. Crop mode claims its selection keys before measurement keys.
//! Explicit count markers paint at the stored centre through the page
//! transform; their artwork does not change the measured points.

use markup_model::markup::{FillPattern, Geometry, LabelFont, MarkupKind};
use markup_model::{quantities, Hit, MarkupId, Pt};

use super::*;
use crate::domain::MeasureMarkup;

/// Screen points from a measurement that still pick it.
pub(super) const PICK_SLACK: f32 = 4.0;

type Point = (f32, f32);

/// The draft geometry and its visible anchor dots, including a pending point.
pub(super) struct Preview {
    page: usize,
    kind: MarkupKind,
    split: bool,
    points: Vec<Point>,
    geometry: Geometry,
}

/// An eligible press defers placement until release distinguishes a straight
/// Ctrl-click from a drag. Once dragged, returning to the origin is still a drag.
struct CurvePress {
    sheet: usize,
    origin: Pos2,
    endpoint: Point,
    closing: bool,
    straight: Point,
    double: bool,
    slack: f32,
    control: Option<Point>,
}

/// Four corners in page coordinates, whichever direction the pointer moved.
pub(super) fn rectangle_points(start: (f32, f32), end: (f32, f32)) -> Option<Vec<(f32, f32)>> {
    if (start.0 - end.0).abs() <= f32::EPSILON || (start.1 - end.1).abs() <= f32::EPSILON {
        return None;
    }
    Some(vec![start, (end.0, start.1), end, (start.0, end.1)])
}

/// A measurement being placed, click by click.
pub(super) struct Placing {
    pub(super) kind: MarkupKind,
    pub(super) page: usize,
    /// The points placed so far, in PDF user space.
    pub(super) points: Vec<(f32, f32)>,
    /// One control per segment, straight segments included.
    controls: Vec<Option<Point>>,
    /// Anchors taken back with their incoming controls, newest last.
    undone: Vec<(Point, Option<Point>)>,
    press: Option<CurvePress>,
    /// Draft length before a near-repeat press, if release confirms a double click.
    split_repeat: Option<usize>,
}

impl Placing {
    fn new(kind: MarkupKind, page: usize, at: (f32, f32)) -> Placing {
        Placing { kind, page, points: vec![at], controls: Vec::new(), undone: Vec::new(), press: None, split_repeat: None }
    }

    fn append(&mut self, at: Point, control: Option<Point>) {
        if !self.points.is_empty() {
            self.controls.push(control);
        }
        self.points.push(at);
    }

    pub(super) fn place(&mut self, at: Point, control: Option<Point>) {
        self.append(at, control);
        // A new point is a new course; what was taken back can't come back.
        self.undone.clear();
    }

    /// Takes the last point back. `false` if there was none.
    fn take_back(&mut self) -> bool {
        self.split_repeat = None;
        if self.press.take().is_some() {
            return true;
        }
        match self.points.pop() {
            Some(point) => {
                self.undone.push((point, self.controls.pop().flatten()));
                true
            }
            None => false,
        }
    }

    /// Puts back the last point taken back. `false` if there was none.
    fn put_back(&mut self) -> bool {
        match self.undone.pop() {
            Some((point, control)) => {
                self.press = None;
                self.append(point, control);
                true
            }
            None => false,
        }
    }

    fn closes_at(&self, at: Point, slack: f32) -> bool {
        matches!(self.kind, MarkupKind::Area | MarkupKind::Polygon) && self.points.len() >= 2 && points_near(self.points[0], at, slack)
    }

    fn repeats_at(&self, at: Point, slack: f32) -> bool {
        self.points.last().is_some_and(|&last| points_near(last, at, slack))
    }

    fn preview(&self, next: Option<(Point, Option<Point>)>) -> Preview {
        self.preview_edges(next, None)
    }

    fn preview_edges(&self, next: Option<(Point, Option<Point>)>, closing: Option<Point>) -> Preview {
        let mut points = self.points.clone();
        let mut controls = self.controls.clone();
        if let Some((point, control)) = next {
            if !points.is_empty() {
                controls.push(control);
            }
            points.push(point);
        }
        let geometry = path_geometry(self.kind, &points, &controls, closing);
        Preview { page: self.page, kind: self.kind, split: false, points, geometry }
    }
}

impl MeasureTool {
    /// The kind of measurement a tool makes, if it makes one.
    pub(super) fn kind(self) -> Option<MarkupKind> {
        match self {
            MeasureTool::Length => Some(MarkupKind::Length),
            MeasureTool::Polylength => Some(MarkupKind::Polylength),
            MeasureTool::Area | MeasureTool::Cutout => Some(MarkupKind::Area),
            MeasureTool::Polygon => Some(MarkupKind::Polygon),
            MeasureTool::Count => Some(MarkupKind::Count),
            MeasureTool::Angle => Some(MarkupKind::Angle),
            MeasureTool::Radius => Some(MarkupKind::Radius),
            MeasureTool::Diameter => Some(MarkupKind::Diameter),
            MeasureTool::Calibrate | MeasureTool::CalibrateVertical | MeasureTool::Verify | MeasureTool::Split => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            MeasureTool::Length => "Length",
            MeasureTool::Polylength => "Polylength",
            MeasureTool::Area => "Area",
            MeasureTool::Polygon => "Polygon",
            MeasureTool::Cutout => "Cutout",
            MeasureTool::Split => "Split",
            MeasureTool::Count => "Count",
            MeasureTool::Angle => "Angle",
            MeasureTool::Radius => "Radius",
            MeasureTool::Diameter => "Diameter",
            MeasureTool::Calibrate => "Calibrate",
            MeasureTool::CalibrateVertical => "Calibrate the vertical",
            MeasureTool::Verify => "Check",
        }
    }

    /// The picture on its button.
    pub(super) fn icon(self) -> icons::Icon {
        match self {
            MeasureTool::Length => icons::Icon::Length,
            MeasureTool::Polylength => icons::Icon::Polylength,
            MeasureTool::Area => icons::Icon::Area,
            MeasureTool::Polygon => icons::Icon::Polygon,
            MeasureTool::Cutout => icons::Icon::Cutout,
            MeasureTool::Split => icons::Icon::Split,
            MeasureTool::Count => icons::Icon::Count,
            MeasureTool::Angle => icons::Icon::Angle,
            MeasureTool::Radius => icons::Icon::Radius,
            MeasureTool::Diameter => icons::Icon::Diameter,
            MeasureTool::Calibrate | MeasureTool::CalibrateVertical | MeasureTool::Verify => icons::Icon::Scale,
        }
    }

    /// What to tell the user while it's in use.
    pub(super) fn hint(self) -> &'static str {
        match self {
            MeasureTool::Length => "Click each end. Ctrl-click skips snapping; Ctrl-drag from the second end to bend the line opposite the drag.",
            MeasureTool::Polylength => "Click along the run. Ctrl-drag from a new point to bend the incoming segment opposite the drag. Double-click or press Enter to finish; Ctrl+Z or Backspace takes back a point.",
            MeasureTool::Polygon => "Click corners to draw without measuring. Ctrl-drag to bend an edge. Click the first corner, double-click or press Enter to finish.",
            MeasureTool::Area => "Drag for a rectangle or Shift-drag for a square. Click around the area; Ctrl-drag a new point (or the first point to close) to bend the edge opposite the drag. Double-click or press Enter to finish.",
            MeasureTool::Cutout => "Click around a hole in a measured area. Ctrl-drag a new point or the first point to bend the edge opposite the drag.",
            MeasureTool::Split => "Click a path across markups, without selecting them. Double-click or press Enter to split; Esc cancels, Backspace takes back a point.",
            MeasureTool::Count => "Click each thing you're counting. They go together as one count; Esc starts a new one.",
            MeasureTool::Angle => "Click along one arm, then the corner, then along the other.",
            MeasureTool::Radius => "Click the middle, then the edge.",
            MeasureTool::Diameter => "Click one side, then straight across.",
            MeasureTool::Calibrate | MeasureTool::Verify => "Click each end of a known dimension, or drag along it.",
            MeasureTool::CalibrateVertical => "Click the top and bottom of a height you know, or drag down it. Only how far it runs up the page counts.",
        }
    }

}

/// Points a measurement of this kind needs before it measures anything.
pub(super) fn least_points(kind: MarkupKind) -> usize {
    match kind {
        MarkupKind::Area | MarkupKind::Polygon | MarkupKind::Volume => 3,
        MarkupKind::Angle => 3,
        MarkupKind::Count => 1,
        _ => 2,
    }
}

/// Points that finish a measurement of this kind, if a fixed number does.
pub(super) fn finished_at(kind: MarkupKind) -> Option<usize> {
    match kind {
        MarkupKind::Length | MarkupKind::Line | MarkupKind::Arrow | MarkupKind::Pen | MarkupKind::Radius | MarkupKind::Diameter => Some(2),
        MarkupKind::Angle => Some(3),
        _ => None,
    }
}

/// The geometry a kind takes from points placed in user space.
pub(super) fn geometry_of(kind: MarkupKind, points: &[(f32, f32)]) -> Geometry {
    let pts: Vec<Pt> = points.iter().map(|&(x, y)| Pt::new(f64::from(x), f64::from(y))).collect();
    match kind {
        MarkupKind::Length | MarkupKind::Line | MarkupKind::Arrow | MarkupKind::Pen => Geometry::Line { a: pts.first().copied().unwrap_or_default(), b: pts.last().copied().unwrap_or_default() },
        MarkupKind::Area | MarkupKind::Polygon => Geometry::Polygon { pts, holes: Vec::new() },
        MarkupKind::Count => Geometry::Points { pts },
        // A radius runs from the middle out, a diameter right across; either
        // way the line drawn is the line measured, and the circle it implies
        // is drawn around it.
        MarkupKind::Radius | MarkupKind::Diameter => {
            Geometry::Line { a: pts.first().copied().unwrap_or_default(), b: pts.last().copied().unwrap_or_default() }
        }
        _ => Geometry::Polyline { pts },
    }
}

/// The circle a radius or a diameter measures, as the ring it's drawn with:
/// around the first point for a radius, around the middle of the line for a
/// diameter. Nothing for any other kind, or before there's a circle to draw.
fn implied_circle(kind: MarkupKind, geometry: &Geometry) -> Option<Vec<Pt>> {
    let Geometry::Line { a, b } = geometry else { return None };
    let (centre, r) = match kind {
        MarkupKind::Radius => (*a, a.dist(*b)),
        MarkupKind::Diameter => (a.midpoint(*b), a.dist(*b) / 2.0),
        _ => return None,
    };
    (r > 0.0).then(|| rim(centre, r, r))
}

fn path_geometry(kind: MarkupKind, points: &[Point], controls: &[Option<Point>], closing: Option<Point>) -> Geometry {
    if closing.is_none() && controls.iter().all(Option::is_none) {
        return geometry_of(kind, points);
    }
    let anchors = points.iter().copied().map(pdf_pt).collect();
    let mut controls: Vec<_> = controls.iter().map(|control| control.map(pdf_pt)).collect();
    if matches!(kind, MarkupKind::Area | MarkupKind::Polygon) {
        controls.push(closing.map(pdf_pt));
        Geometry::polygon_with_controls(anchors, controls, Vec::new(), Vec::new())
    } else {
        Geometry::CurvedPath { anchors, controls }
    }
}

/// Draw tools whose bare-page clicks can anchor a curve instead of starting
/// their usual straight or freehand drag.
pub(super) fn curved_draw_kind(tool: Option<crate::domain::MarkupKind>) -> Option<MarkupKind> {
    use crate::domain::MarkupKind as Draw;
    match tool? {
        Draw::Line => Some(MarkupKind::Line),
        Draw::Arrow => Some(MarkupKind::Arrow),
        Draw::Pen => Some(MarkupKind::Pen),
        _ => None,
    }
}

fn push_cutout(geometry: &mut Geometry, cutout: Geometry) {
    let (ring, controls) = match cutout {
        Geometry::CurvedPolygon { pts, controls, .. } => (pts, Some(controls)),
        Geometry::Polygon { pts, .. } => (pts, None),
        _ => return,
    };
    if let Geometry::Polygon { pts, holes } = geometry {
        if controls.is_none() {
            holes.push(ring);
            return;
        }
        let hole_controls = holes.iter().map(|h| vec![None; h.len()]).collect();
        *geometry = Geometry::CurvedPolygon {
            controls: vec![None; pts.len()], pts: std::mem::take(pts), holes: std::mem::take(holes), hole_controls,
        };
    }
    if let Geometry::CurvedPolygon { holes, hole_controls, .. } = geometry {
        hole_controls.push(controls.unwrap_or_else(|| vec![None; ring.len()]));
        holes.push(ring);
    }
}

fn pdf_pt((x, y): Point) -> Pt {
    Pt::new(f64::from(x), f64::from(y))
}

fn points_near(a: Point, b: Point, slack: f32) -> bool {
    pdf_pt(a).dist(pdf_pt(b)) <= f64::from(slack)
}

impl App {
    /// The measurement tools in the tool row.
    pub(super) fn measure_buttons(&mut self, ui: &mut Ui) {
        for tool in super::tools::MEASURE_TOOLS {
            self.path_tool_button(ui, tool);
        }
    }

    pub(super) fn path_tool_button(&mut self, ui: &mut Ui, tool: MeasureTool) {
        let on = self.measure_tool == Some(tool);
        let hint = format!("{} — {}", tool.label(), tool.hint());
        if tool_button(ui, tool.icon(), Tone::Secondary, on).on_hover_text(hint).clicked() {
            self.set_measure_tool(if on { None } else { Some(tool) });
        }
    }

    /// Takes up a measurement tool, or puts one down, clearing what was being
    /// placed and the drawing tools.
    pub(super) fn set_measure_tool(&mut self, tool: Option<MeasureTool>) {
        self.pins.placing = false;
        self.placing = None;
        // A calibration line half placed goes with the tool that was drawing it.
        if matches!(self.drag, Some(Drag::Calibrate { .. } | Drag::AreaRectangle { .. })) {
            self.drag = None;
        }
        self.measure_tool = tool;
        self.text_tool = None;
        self.markdown_tool = false;
        self.callout_placing = None;
        self.finish_text_edit();
        if tool == Some(MeasureTool::Split) {
            self.pick(&[]);
            self.picked = Default::default();
        }
        if tool.is_some() {
            self.tool = None;
            self.highlighter = false;
            self.put_down_clip();
            self.want_measurements();
        }
    }

    /// Holds a Ctrl press on the draft's page until the pointer makes it a
    /// straight click or supplies a control for the incoming segment.
    pub(super) fn start_curve_press(&mut self, sheet: usize) -> bool {
        let Some(placing) = &self.placing else { return false };
        let kind = placing.kind;
        let enabled = match kind {
            MarkupKind::Length | MarkupKind::Polylength | MarkupKind::Area | MarkupKind::Polygon => self.measure_tool.and_then(MeasureTool::kind) == Some(kind),
            MarkupKind::Line | MarkupKind::Arrow | MarkupKind::Pen => curved_draw_kind(self.tool) == Some(kind),
            _ => false,
        };
        let Some(from) = placing.points.last().copied() else { return false };
        if !enabled || self.doc.as_ref().and_then(|doc| doc.sheet_page(sheet)) != Some(placing.page) {
            return false;
        }
        let press = self.primary_press_event();
        let Some((origin, modifiers)) = press.filter(|(_, modifiers)| modifiers.command) else { return false };
        let Some(endpoint) = self.pdf_point(sheet, origin).filter(|&p| pdf_pt(p).is_finite()) else { return false };
        // Ctrl-click still bypasses snapping, with Shift taking precedence as
        // usual. A curve fixes the raw press, or the first anchor on a close.
        let straight = if modifiers.shift && self.measure_tool.is_some() {
            let p = markup_model::snap::straighten(pdf_pt(from), pdf_pt(endpoint));
            (p.x as f32, p.y as f32)
        } else {
            endpoint
        };
        let slack = PICK_SLACK * self.points_per_screen(sheet);
        let closing = placing.closes_at(endpoint, slack);
        let endpoint = if closing { placing.points[0] } else { endpoint };
        self.placing.as_mut().unwrap().press = Some(CurvePress { sheet, origin, endpoint, closing, straight, double: false, slack, control: None });
        self.curve_capture = true;
        true
    }

    pub(super) fn cancel_curve_press(&mut self) {
        if let Some(placing) = self.placing.as_mut() {
            placing.press = None;
        }
    }

    /// Consume motion and release even when the pointer leaves the pressed
    /// sheet. Replay events so a fast drag and its release can share a frame.
    pub(super) fn update_curve_press(&mut self, fresh: bool, double: bool, clicked: Option<(usize, Pos2)>) {
        use egui::{Event, PointerButton::Primary};
        let Some(mut press) = self.placing.as_mut().and_then(|p| p.press.take()) else { return };
        if fresh {
            press.double = double;
        }
        let click_dist = self.ctx.options(|o| o.input_options.max_click_dist);
        let (events, focused, down) = self.ctx.input(|i| {
            let start = if fresh {
                i.events.iter().rposition(|e| matches!(e, Event::PointerButton { button: Primary, pressed: true, .. })).map_or(0, |n| n + 1)
            } else {
                0
            };
            (i.events[start..].to_vec(), i.focused, i.pointer.primary_down())
        });
        if !focused {
            return;
        }
        if fresh || !events.is_empty() || !down {
            self.ctx.request_repaint();
        }
        for event in events {
            let (pos, released) = match event {
                Event::PointerMoved(pos) => (pos, false),
                Event::PointerButton { pos, button: Primary, pressed: false, .. } => (pos, true),
                Event::PointerGone | Event::PointerButton { button: Primary, pressed: true, .. } => return,
                _ => continue,
            };
            if press.control.is_some() || pos.distance(press.origin) > click_dist {
                let Some(pointer) = self.pdf_point(press.sheet, pos) else { return };
                let control = super::drag::incoming_control(press.endpoint, pointer);
                if !pdf_pt(control).is_finite() {
                    return;
                }
                press.control = Some(control);
            }
            if released {
                let placing = self.placing.as_mut().unwrap();
                if let Some(control) = press.control {
                    if press.closing {
                        self.finish_measurement_with_closing(Some(control));
                        return;
                    }
                    if matches!(placing.kind, MarkupKind::Area | MarkupKind::Polygon) && placing.repeats_at(press.endpoint, press.slack) {
                        return;
                    }
                    placing.place(press.endpoint, Some(control));
                    if finished_at(placing.kind).is_some_and(|n| placing.points.len() >= n) {
                        self.finish_measurement();
                    }
                } else if curved_draw_kind(self.tool) == Some(placing.kind) {
                    if let Some((sheet, pos)) = clicked {
                        self.click_draw_anchor(sheet, pos);
                    }
                } else {
                    let (kind, page) = (placing.kind, placing.page);
                    self.measure_click_at(kind, page, press.straight, press.double, press.slack);
                }
                return;
            }
        }
        if down {
            self.placing.as_mut().unwrap().press = Some(press);
        }
    }

    /// A bare-page click anchors a future drawn curve. Notes and popup
    /// dismissal still take priority, and leave no draft to undo.
    pub(super) fn click_draw_anchor(&mut self, sheet: usize, pos: Pos2) {
        let Some(kind) = curved_draw_kind(self.tool) else { return };
        self.placing = None;
        self.ctx.request_repaint();
        if !self.click_page(sheet, pos) {
            return;
        }
        let Some(page) = self.doc.as_ref().and_then(|doc| doc.sheet_page(sheet)) else { return };
        let Some(point) = self.pdf_point(sheet, pos) else { return };
        self.placing = Some(Placing::new(kind, page, point));
    }

    /// The latest pointer position may already have moved past the press in this frame.
    fn primary_press_event(&self) -> Option<(Pos2, egui::Modifiers)> {
        self.ctx.input(|i| i.events.iter().rev().find_map(|event| match *event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers } => Some((pos, modifiers)),
            _ => None,
        }))
    }

    pub(super) fn split_press(&mut self, sheet: usize, pos: Pos2) {
        let Some(page) = self.doc.as_ref().and_then(|doc| doc.sheet_page(sheet)) else { return };
        let origin = self.primary_press_event().map_or(pos, |(origin, _)| origin);
        let Some(at) = self.pdf_point(sheet, origin).filter(|&p| pdf_pt(p).is_finite()) else { return };
        let slack = PICK_SLACK * self.points_per_screen(sheet);
        match self.placing.as_mut() {
            Some(placing) if placing.page == page => {
                placing.split_repeat = placing.repeats_at(at, slack).then_some(placing.points.len());
                if placing.points.last() != Some(&at) { placing.place(at, None); }
            }
            _ => self.placing = Some(Placing::new(MarkupKind::Polylength, page, at)),
        }
        self.ctx.request_repaint();
    }

    pub(super) fn split_double_click(&mut self) {
        let Some(placing) = self.placing.as_mut() else { return };
        // Rapid presses at distinct anchors must not finish the draft. A slight
        // slip on the finishing press must not create a tiny final segment.
        let Some(len) = placing.split_repeat.take() else { return };
        placing.points.truncate(len);
        placing.controls.truncate(len.saturating_sub(1));
        self.finish_split();
    }

    fn finish_split(&mut self) {
        if !self.placing.as_ref().is_some_and(|p| p.points.len() >= 2) { return; }
        let Some(doc) = self.doc.as_mut() else { return };
        if !doc.session.can_edit() { return; }
        // Don't split just the newly placed markups while saved ones are
        // still being read, or if reading them failed.
        match &doc.measurements {
            MeasureRead::Ready => {}
            MeasureRead::Failed(_) => {
                self.toast("Couldn't read this document's markups; Split was not applied.".to_owned());
                return;
            }
            _ => {
                self.toast("Wait for the document's markups to load, then finish the split.".to_owned());
                return;
            }
        }
        let placing = self.placing.take().unwrap();
        let path: Vec<_> = placing.points.into_iter().map(pdf_pt).collect();
        let summary = doc.session.split_page(placing.page as u32, &path);
        let mut message = match summary.split {
            0 => "No markups split.".to_owned(),
            1 => "Split 1 markup.".to_owned(),
            n => format!("Split {n} markups."),
        };
        if !summary.unsupported.is_empty() {
            let kinds = summary.unsupported.into_iter().collect::<Vec<_>>().join(", ");
            message.push_str(&format!(" Crossed but not supported: {kinds}."));
        }
        self.toast(message);
    }

    /// A click on `page` while a measurement tool is in use.
    pub(super) fn measure_click(&mut self, sheet: usize, pos: Pos2, double: bool) {
        let Some(tool) = self.measure_tool else { return };
        let Some(kind) = tool.kind() else { return };
        // The click lands on a sheet; the measurement it makes belongs to the
        // page that sheet shows. A blank sheet has no page to measure on.
        let Some(page) = self.doc.as_ref().and_then(|doc| doc.sheet_page(sheet)) else { return };
        let Some(point) = self.pdf_point(sheet, pos) else { return };
        let from = self.placing.as_ref().and_then(|p| p.points.last().copied());
        let (_, at) = self.snapped(sheet, point, from);
        let slack = PICK_SLACK * self.points_per_screen(sheet);
        self.measure_click_at(kind, page, at, double, slack);
    }

    fn measure_click_at(&mut self, kind: MarkupKind, page: usize, at: Point, double: bool, slack: f32) {
        // A count is added to as it goes rather than placed and finished, so
        // each mark stands on its own and undoes on its own.
        if kind == MarkupKind::Count {
            self.add_count_mark(page, at);
            return;
        }

        // A click back on the first point closes an area.
        let closing = double
            || self.placing.as_ref().is_some_and(|p| p.page == page && p.closes_at(at, slack));
        // Pressing again where the last point went finishes the shape: that is
        // what a double click is, and the second press mustn't leave a point on
        // top of a point.
        let repeat = self.placing.as_ref().is_some_and(|p| {
            p.page == page && p.repeats_at(at, slack)
        });
        let closing = closing || (repeat && kind != MarkupKind::Length);
        match self.placing.as_mut() {
            Some(placing) if placing.page == page => {
                if !closing && !repeat {
                    placing.place(at, None);
                }
            }
            _ => self.placing = Some(Placing::new(kind, page, at)),
        }
        let done = match finished_at(kind) {
            // Kinds made of a fixed number of points finish on the last one.
            Some(most) => self.placing.as_ref().is_some_and(|p| p.points.len() >= most),
            None => closing,
        };
        if done {
            self.finish_measurement();
        }
    }

    /// Marks one more of whatever is being counted. The mark joins the count
    /// in hand if there is one on this page, so a count grows a mark at a
    /// time; Esc lets go of it and the next click starts a new one.
    fn add_count_mark(&mut self, page: usize, at: (f32, f32)) {
        let mark = Pt::new(f64::from(at.0), f64::from(at.1));
        let counting = self.active_measure.and_then(|id| {
            let markup = self.doc.as_ref()?.session.measures().get(id)?;
            (markup.kind == MarkupKind::Count && markup.page as usize == page).then(|| markup.clone())
        });
        match counting {
            Some(mut count) => {
                if let Geometry::Points { pts } = &mut count.geometry {
                    pts.push(mark);
                }
                let Some(doc) = self.doc.as_mut() else { return };
                doc.session.apply(crate::session::Command::ChangeMeasure(Box::new(count)));
            }
            // Nothing being counted yet: this mark starts a count.
            None => {
                self.placing = Some(Placing::new(MarkupKind::Count, page, at));
                self.finish_measurement();
            }
        }
    }

    /// Keeps what's been placed, if it's enough to measure. A cutout goes
    /// into the area it was drawn in rather than becoming one of its own.
    pub(super) fn finish_measurement(&mut self) {
        if self.measure_tool == Some(MeasureTool::Split) {
            self.finish_split();
        } else {
            self.finish_measurement_with_closing(None);
        }
    }

    fn finish_measurement_with_closing(&mut self, closing: Option<Point>) {
        let Some(mut placing) = self.placing.take() else { return };
        let len = placing.points.len();
        let area = matches!(placing.kind, MarkupKind::Area | MarkupKind::Polygon);
        if len < least_points(placing.kind) && !(area && len == 2) {
            return;
        }
        let geometry = path_geometry(placing.kind, &placing.points, &placing.controls, closing);
        if area && (len == 2 || matches!(geometry, Geometry::CurvedPolygon { .. })) {
            // The actual closed ring matters: two anchors can form a D or
            // lens, but a chord out and straight back encloses nothing.
            let valid = geometry.flattened_polygon().is_some_and(|(outer, _)| markup_model::geom::is_simple(&outer));
            if !valid {
                placing.press = None;
                self.placing = Some(placing);
                self.toast("Draw a closed outline that encloses space without crossing itself.".to_owned());
                return;
            }
        }
        if self.measure_tool == Some(MeasureTool::Cutout) {
            self.cut_out(placing.page as u32, geometry);
            return;
        }
        let author = self.author_name();
        // Everything about how it looks and what it is called comes from the
        // tool that drew it, so a tool set up once draws the same thing every
        // time. See `tools.rs`.
        let settings = self.held_tool().map(|key| self.tools.settings(key));
        let now = chrono::Utc::now().timestamp_millis();
        let Some(doc) = self.doc.as_mut() else { return };
        let mut markup = MeasureMarkup::new(placing.page as u32, placing.kind, geometry);
        let preset_layer = settings.as_ref().map(|s| s.defaults.layer.clone()).unwrap_or_default();
        let preset_colour = settings.as_ref().and_then(|s| s.defaults.layer_colour);
        if let Some(settings) = settings {
            settings.apply(&mut markup);
        }
        // A pre-existing settings file may predate the visibility guard. Check
        // before creating a layer or recording an undo step, not while painting.
        if markup.kind == MarkupKind::Count {
            let marker = markup.style.count_marker.take().unwrap_or_default();
            if let Err(error) = marker.validate_style(&markup.style) {
                self.toast(error.to_string());
                return;
            }
            markup.style.count_marker = Some(marker);
        }
        markup.layer = doc.session.layer_for_new(&preset_layer, preset_colour);
        markup.meta.author = author;
        markup.meta.created_ms = Some(now);
        markup.meta.modified_ms = Some(now);
        let id = markup.id;
        doc.session.apply(crate::session::Command::AddMeasure(Box::new(markup)));
        self.active_measure = Some(id);
    }

    /// Takes the ring just drawn out of the area it sits in. The area it
    /// belongs to is the smallest one holding its first point, so a cutout
    /// inside a cutout's area goes to the right one.
    fn cut_out(&mut self, page: u32, cutout: Geometry) {
        let Some(first) = cutout.first_point() else { return };
        let Some(doc) = self.doc.as_mut() else { return };
        let smallest = doc
            .session
            .measures()
            .iter()
            // An area given a depth is a volume, and still takes cutouts.
            .filter(|(m, _)| m.page == page && matches!(m.kind, MarkupKind::Polygon | MarkupKind::Area | MarkupKind::Volume))
            .filter(|(m, _)| doc.session.layers().is_editable(m))
            .filter(|(m, _)| m.geometry.flattened_polygon().is_some_and(|(outer, _)| markup_model::geom::point_in_ring(first, &outer)))
            .min_by(|a, b| {
                let size = |m: &MeasureMarkup| m.geometry.bounds().map_or(f64::MAX, |bounds| bounds.area());
                size(a.0).total_cmp(&size(b.0))
            })
            .map(|(m, _)| m.clone());
        let Some(mut area) = smallest else {
            self.toast("Draw the cutout inside an editable area or polygon.".to_owned());
            return;
        };
        push_cutout(&mut area.geometry, cutout);
        let valid = area.geometry.flattened_polygon().is_some_and(|(outer, holes)| markup_model::quantity::valid_rings(&outer, &holes).is_ok());
        if !valid {
            self.toast("Keep the cutout inside the outline and clear of other cutouts.".to_owned());
            return;
        }
        let id = area.id;
        doc.session.apply(crate::session::Command::ChangeMeasure(Box::new(area)));
        self.active_measure = Some(id);
    }

    /// Esc, Enter, Backspace and Delete for measurements: Esc drops what is
    /// half-drawn, then the tool, then the selection; Enter finishes a run or
    /// an area; Backspace takes back a point; Delete removes what is picked
    /// out, whichever tool is in hand.
    pub(super) fn measure_keys(&mut self, ctx: &egui::Context) {
        self.crop_keys(ctx);
        let anything = self.measure_tool.is_some() || self.placing.is_some() || self.active_measure.is_some() || self.active.is_some() || self.pins.selected.is_some() || self.pins.placing;
        // A note's popup answers Esc and Delete itself, about its own note.
        if !anything || self.doc.is_none() || self.popup.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let (escape, enter, back, delete) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape)
                    || (self.curve_capture && i.consume_key(Modifiers::COMMAND, Key::Escape)),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Backspace),
                i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if escape {
            // The first Esc drops what's half-drawn, the next puts the tool
            // down, the next lets go of what was picked out.
            let counting = self.measure_tool == Some(MeasureTool::Count) && self.active_measure.is_some();
            // A calibration line with one end down is half-drawn too.
            if matches!(self.drag, Some(Drag::Pin { .. })) {
                self.drag = None;
                if let Some(doc) = self.doc.as_mut() { doc.session.end_merge(); }
            } else if self.pins.placing {
                self.take_up_select();
            } else if matches!(self.drag, Some(Drag::Calibrate { .. })) {
                self.drag = None;
            } else if self.placing.take().is_none() {
                // A count is never "half-drawn": Esc lets go of the one being
                // added to, so the next mark starts a new one.
                if counting {
                    self.active_measure = None;
                } else if self.measure_tool.is_some() {
                    self.set_measure_tool(None);
                } else {
                    self.pick(&[]);
                }
            }
        }
        if enter {
            self.finish_measurement();
        }
        if back {
            self.take_back_point();
        }
        if delete {
            self.delete_picked();
        }
    }

    /// The measurement under a point on sheet `sheet`, and what part of it.
    /// The point is read through the sheet, the measurement looked up on the
    /// page the sheet shows.
    pub(super) fn measurement_at(&self, sheet: usize, pos: Pos2) -> Option<(MarkupId, Hit)> {
        let doc = self.doc.as_ref()?;
        let point = self.pdf_point(sheet, pos)?;
        measurement_at_in(doc, doc.sheet_page(sheet)?, point, PICK_SLACK * self.points_per_screen(sheet))
    }

    /// Takes back the last point placed, staying in the tool. Says whether
    /// there was one: Ctrl+Z takes back a point while a shape is being
    /// drawn, and only undoes the last change once it is finished.
    pub(super) fn take_back_point(&mut self) -> bool {
        self.placing.as_mut().is_some_and(Placing::take_back) || self.take_back_clip_corner()
    }

    /// Puts back the last point taken back, for Ctrl+Y while drawing.
    pub(super) fn put_back_point(&mut self) -> bool {
        self.placing.as_mut().is_some_and(Placing::put_back)
    }

    /// Undo or redo: a change to the sheet order while sheets are being
    /// sorted, else a point of the shape being drawn if there is one, else
    /// the last change to the document.
    pub(super) fn undo_step(&mut self, redo: bool) {
        self.end_crop(false);
        if self.sheet_mode() && self.undo_sheets(redo) {
            return;
        }
        let took = if redo { self.put_back_point() } else { self.take_back_point() };
        if !took {
            self.undo(redo);
        }
    }

    /// Whether there is anything to undo or redo, a half-drawn shape's points
    /// included.
    pub(super) fn can_undo(&self, redo: bool) -> bool {
        let placing = self.placing.as_ref();
        let points = placing.is_some_and(|p| if redo { !p.undone.is_empty() } else { !p.points.is_empty() });
        points || self.doc.as_ref().is_some_and(|d| if redo { d.session.can_redo() } else { d.session.can_undo() })
    }

    /// Picks out measurement `id` alone and takes hold of the part of it
    /// `hit` names: a corner to move it, the middle of an edge to add a
    /// corner there, a circle's rim to resize it. Anything else on it moves
    /// everything picked out; see `picked.rs`.
    pub(super) fn grab_measurement(&mut self, sheet: usize, pos: Pos2, id: MarkupId, hit: Hit) {
        self.pick(&[RowId::Measure(id)]);
        // A clip is a picture: its corners resize it, keeping its shape, and
        // anywhere else on it moves it. It has no points to add.
        // A text box likewise, its corners resizing it freely.
        let markup = self.doc.as_ref().and_then(|d| d.session.measures().get(id));
        let kind = markup.map(|m| m.kind);
        // A frame or an oval resizes freely. Freehand ink, unlike a curved
        // Pen stroke, doesn't expose anchor handles.
        let freehand = markup.is_some_and(|m| m.kind == MarkupKind::Pen && !matches!(m.geometry, Geometry::CurvedPath { .. }));
        if freehand || matches!(kind, Some(MarkupKind::Clip | MarkupKind::Text | MarkupKind::Box | MarkupKind::Ellipse)) {
            match hit {
                Hit::Vertex { index, .. } if matches!(kind, Some(MarkupKind::Text | MarkupKind::Box | MarkupKind::Ellipse)) => self.drag = Some(Drag::TextCorner { id, corner: index, sheet }),
                Hit::Vertex { index, .. } if kind == Some(MarkupKind::Clip) => self.drag = Some(Drag::ClipCorner { id, corner: index, sheet }),
                _ => {
                    if let Some(from) = self.pdf_point(sheet, pos) {
                        self.drag = Some(Drag::MovePicked { sheet, from, guides: None });
                    }
                }
            }
            return;
        }
        match hit {
            Hit::Vertex { ring, index } => {
                self.active_vertex = Some((ring, index));
                self.drag = Some(Drag::MeasureVertex { id, ring, index, sheet });
            }
            // Grabbing the middle of an edge puts a corner there and drags it,
            // which is how a shape gains a point.
            Hit::Midpoint { ring, index } => {
                if self.add_vertex(id, ring, index + 1, pos, sheet) {
                    self.active_vertex = Some((ring, index + 1));
                    self.drag = Some(Drag::MeasureVertex { id, ring, index: index + 1, sheet });
                }
            }
            // A circle has no corners: dragging its rim resizes it about its
            // middle, which is the only way to change what it measures.
            Hit::Edge { .. } if self.doc.as_ref().and_then(|d| d.session.measures().get(id)).is_some_and(|m| matches!(m.geometry, Geometry::Ellipse { .. })) => {
                self.drag = Some(Drag::MeasureVertex { id, ring: 0, index: 0, sheet });
            }
            Hit::Edge { .. } | Hit::Inside => {
                if let Some(from) = self.pdf_point(sheet, pos) {
                    self.drag = Some(Drag::MovePicked { sheet, from, guides: None });
                }
            }
        }
    }

    /// Puts a corner into a measurement at `index` of ring `ring`, where the
    /// pointer is. Says whether it could.
    fn add_vertex(&mut self, id: MarkupId, ring: usize, index: usize, pos: Pos2, sheet: usize) -> bool {
        let Some(point) = self.pdf_point(sheet, pos) else { return false };
        let (_, at) = self.snapped(sheet, point, None);
        let Some(doc) = self.doc.as_mut() else { return false };
        let Some(markup) = doc.session.measures().get(id) else { return false };
        let mut changed = markup.clone();
        if !changed.geometry.insert_vertex(ring, index, Pt::new(f64::from(at.0), f64::from(at.1))) {
            return false;
        }
        doc.session.apply(crate::session::Command::ChangeMeasure(Box::new(changed)));
        true
    }

    /// Moves the vertex being dragged to `pos`.
    pub(super) fn drag_measure_vertex(&mut self, sheet: usize, id: MarkupId, ring: usize, index: usize, pos: Pos2) {
        let Some(point) = self.pdf_point(sheet, pos) else { return };
        let (_, at) = self.snapped(sheet, point, None);
        let Some(doc) = self.doc.as_mut() else { return };
        let Some(markup) = doc.session.measures().get(id) else { return };
        let mut moved = markup.clone();
        // A circle keeps its middle and takes its radius from the pointer.
        if let Geometry::Ellipse { rect } = &moved.geometry {
            let centre = rect.center();
            let r = centre.dist(Pt::new(f64::from(at.0), f64::from(at.1)));
            moved.geometry =
                Geometry::Ellipse { rect: markup_model::Rect::from_corners(Pt::new(centre.x - r, centre.y - r), Pt::new(centre.x + r, centre.y + r)) };
            doc.session.apply_merged(crate::session::Command::ChangeMeasure(Box::new(moved)));
            return;
        }
        if let Some(vertex) = moved.geometry.vertex_mut(ring, index) {
            *vertex = Pt::new(f64::from(at.0), f64::from(at.1));
            // Kept as one change while the drag lasts, so undo takes the whole
            // move back rather than a frame of it.
            doc.session.apply_merged(crate::session::Command::ChangeMeasure(Box::new(moved)));
        }
    }

    /// Draft geometry, with the pointer as its next anchor or as the control
    /// of a captured curve, worked out before the pages are drawn.
    pub(super) fn placing_preview(&self) -> Option<Preview> {
        if let Some(Drag::AreaRectangle { sheet, start, end }) = self.drag {
            let page = self.doc.as_ref()?.sheet_page(sheet)?;
            let points = rectangle_points(start, end)?;
            let kind = self.placing.as_ref()?.kind;
            let geometry = geometry_of(kind, &points);
            return Some(Preview { page, kind, split: false, points, geometry });
        }
        if self.measure_tool == Some(MeasureTool::Count) && self.placing.is_none() {
            let doc = self.doc.as_ref()?;
            let (sheet, point) = self.page_rects.keys().find_map(|&sheet| self.pointer_on_page(sheet).map(|p| (sheet, p)))?;
            let page = doc.sheet_page(sheet)?;
            return Some(Placing::new(MarkupKind::Count, page, point).preview(None));
        }
        let placing = self.placing.as_ref()?;
        if self.measure_tool == Some(MeasureTool::Split) {
            let next = self.doc.as_ref().and_then(|doc| doc.first_sheet_showing(placing.page)).and_then(|sheet| {
                let pos = self.ctx.pointer_latest_pos()?;
                self.preview_contains(sheet, pos).then_some(())?;
                let point = self.pdf_point(sheet, pos)?;
                (pdf_pt(point).is_finite() && placing.points.last() != Some(&point)).then_some((point, None))
            });
            let mut preview = placing.preview(next);
            preview.split = true;
            return Some(preview);
        }
        let drawing = curved_draw_kind(self.tool) == Some(placing.kind);
        let next = if let Some(press) = &placing.press {
            match press.control {
                Some(control) if press.closing => return Some(placing.preview_edges(None, Some(control))),
                Some(_) if matches!(placing.kind, MarkupKind::Area | MarkupKind::Polygon) && placing.repeats_at(press.endpoint, press.slack) => None,
                Some(control) => Some((press.endpoint, Some(control))),
                None if drawing || placing.closes_at(press.straight, press.slack) => None,
                None => Some((press.straight, None)),
            }
        } else if drawing {
            None
        } else {
            let sheet = self.doc.as_ref().and_then(|doc| doc.first_sheet_showing(placing.page));
            sheet.and_then(|sheet| {
                let point = self.pointer_on_page(sheet)?;
                let slack = PICK_SLACK * self.points_per_screen(sheet);
                (!placing.closes_at(point, slack)).then_some((point, None))
            })
        };
        Some(placing.preview(next))
    }

    fn preview_contains(&self, sheet: usize, pos: Pos2) -> bool {
        if self.drawing_area(sheet).is_some_and(|r| r.contains(pos)) { return true; }
        !self.side_by_side && self.placing.is_some() && self.viewer_rect.contains(pos)
            && !self.page_rects.values().any(|paper| paper.contains(pos))
    }

    /// Where the pointer is on sheet `sheet`, snapped, while placing.
    fn pointer_on_page(&self, sheet: usize) -> Option<(f32, f32)> {
        let pos = self.ctx.pointer_latest_pos()?;
        if !self.preview_contains(sheet, pos) {
            return None;
        }
        let point = self.pdf_point(sheet, pos)?;
        let from = self.placing.as_ref().and_then(|p| p.points.last().copied());
        Some(self.snapped(sheet, point, from).1)
    }
}

/// How measurements are drawn: the one picked out, the one being placed, and
/// the colour and width new ones take.
pub(super) struct Painting<'a> {
    pub(super) active: Option<MarkupId>,
    /// Everything picked out: the one above, and any picked out with it in
    /// the quantities table.
    pub(super) picked: &'a [MarkupId],
    /// Whether what's being placed is a cutout, which is drawn as an outline:
    /// it takes area away rather than adding it.
    pub(super) cutting_out: bool,
    /// Which corner of it is picked out, if any.
    pub(super) active_vertex: Option<(usize, usize)>,
    pub(super) placing: Option<&'a Preview>,
    pub(super) colour: crate::domain::Rgb,
    pub(super) opacity: f32,
    pub(super) width: f32,
    pub(super) dash: &'a [f64],
    pub(super) count_marker: Option<&'a markup_model::count::CountMarker>,
    /// How the inside of what is being placed is filled, from the tool.
    pub(super) fill: Option<Fill>,
    /// How its quantity is written, from the tool.
    pub(super) label: Label,
}

/// What paints a markup: clips, text boxes and the measurements and shapes
/// each have a painter of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pass {
    Clips,
    Shapes,
    Text,
}

/// A markup on a page, with how it measured.
pub(super) type Stacked<'a> = (&'a MeasureMarkup, &'a markup_model::store::Measured);

/// Page `page`'s visible markups, back to front as its layers and their order
/// within them say, cut into runs that one painter draws: a text box in front
/// of a shape in front of a clip is three runs, so what's in front of what is
/// as the layers put it whatever kind each is.
pub(super) fn stack_runs<'a>(doc: &'a Doc, page: usize) -> Vec<(Pass, Vec<Stacked<'a>>)> {
    let mut runs: Vec<(Pass, Vec<Stacked>)> = Vec::new();
    for item in doc.session.measures().stacked_measured(page as u32, doc.session.layers()) {
        let pass = match item.0.kind {
            MarkupKind::Clip => Pass::Clips,
            MarkupKind::Text => Pass::Text,
            _ => Pass::Shapes,
        };
        match runs.last_mut() {
            Some((last, items)) if *last == pass => items.push(item),
            _ => runs.push((pass, vec![item])),
        }
    }
    runs
}

/// Draws some of page `page`'s measurements and shapes -- `items`, a run of
/// its stack -- with what they measure.
pub(super) fn paint_measurements(painter: &egui::Painter, doc: &Doc, page: usize, rect: Rect, g: &PageGeometry, how: &Painting, items: &[Stacked]) {
    let at = |p: Pt| {
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let per_point = rect.width() / doc.sizes[page].x;
    let scale = crate::app::scale::page_scale(doc, page);
    let units = scale.map_or(Default::default(), |s| s.display);
    let precision = scale.map_or(Default::default(), |s| s.precision);
    for &(markup, measured) in items {
        let marker = doc.session.measures().compiled_count_marker(markup.id);
        let colour = to_color32(markup.style.stroke).gamma_multiply(markup.style.opacity);
        let stroke = Stroke::new((markup.style.width as f32 * per_point).max(1.0), colour);
        let dash = &markup.style.dash;
        let patterned = line_style::is_dashed(dash, per_point);
        let polygon = markup.geometry.flattened_polygon();
        let points: Vec<Pos2> = if let Some((outer, _)) = &polygon {
            if markup.kind == MarkupKind::Ellipse {
                outline_for(markup).into_iter().map(at).collect()
            } else {
                outer.iter().copied().map(at).collect()
            }
        } else {
            outline_for(markup).into_iter().map(at).collect()
        };
        let holes: Vec<Vec<Pos2>> = polygon.as_ref().map_or_else(Vec::new, |(_, holes)| {
            holes.iter().map(|hole| hole.iter().copied().map(at).collect()).collect()
        });
        // An area's triangles come from the session, worked out when it last
        // changed rather than every frame.
        let triangles: Vec<[Pos2; 3]> =
            measured.triangles.iter().map(|t| [at(t[0]), at(t[1]), at(t[2])]).collect();
        let closed = polygon.is_some();
        // The inside carries its own colour and transparency, apart from the
        // line's.
        let fill = markup.style.fill.map(|rgb| Fill {
            colour: to_color32(rgb).gamma_multiply(markup.style.fill_opacity),
            pattern: markup.style.pattern,
            ruling: to_color32(markup.style.pattern_colour.unwrap_or(markup.style.stroke)).gamma_multiply(markup.style.pattern_opacity),
            cell: markup.style.pattern_size,
        });
        match &markup.geometry {
            // A count is a mark at each thing counted, not a path through them.
            Geometry::Points { pts } => {
                if !marker.is_some_and(|marker| super::count_marker::paint(painter, pts, marker, markup.style.width, colour, fill.map(|f| f.colour), &at)) {
                    paint_marks(painter, &points, stroke, dash, per_point);
                }
            }
            // A pen stroke: each of its strokes an open path of its own.
            Geometry::Ink { strokes } => {
                for one in strokes {
                    let one: Vec<Pos2> = one.iter().map(|&p| at(p)).collect();
                    paint_shape(painter, &one, &[], false, None, if patterned { Stroke::NONE } else { stroke });
                    if patterned { line_style::paint_dashed(painter, &one, false, stroke, dash, per_point); }
                }
            }
            _ => {
                let gradient = closed && fill.is_some() && paint_gradient(painter, markup, &measured.triangles, &at);
                paint_shape(painter, &points, &triangles, closed, fill.filter(|_| !gradient), if patterned { Stroke::NONE } else { stroke });
                if patterned { line_style::paint_dashed(painter, &points, closed, stroke, dash, per_point); }
            }
        }
        if markup.kind == MarkupKind::Arrow {
            paint_arrow_tip(painter, &markup.geometry, markup.style.width, stroke, &at);
        }
        // Ruled inside the outline and outside any cutout, the way the file's
        // own pattern is.
        if let (true, Some(fill)) = (closed, fill.filter(|f| f.pattern.is_ruled())) {
            let mut rings = vec![points.clone()];
            rings.extend(holes.iter().cloned());
            paint_pattern(painter, &rings, fill, per_point);
        }
        // The arc says which of the two angles at the corner is measured.
        if markup.kind == MarkupKind::Angle {
            paint_arc(painter, &points, stroke, dash, per_point);
        }
        // The circle a radius or a diameter is taken off, around the line
        // that measures it.
        if let Some(circle) = implied_circle(markup.kind, &markup.geometry) {
            let circle: Vec<_> = circle.iter().map(|&p| at(p)).collect();
            if !line_style::paint_dashed(painter, &circle, false, stroke, dash, per_point) {
                painter.add(Shape::line(circle, stroke));
            }
        }
        // Cutouts: outlined, with nothing filled inside them.
        for ring in &holes {
            if !line_style::paint_dashed(painter, ring, true, stroke, dash, per_point) {
                paint_joined(painter, ring, true, stroke);
            }
        }
        // A frame or an oval offers its four corners and nothing between them; a
        // freehand pen stroke has no handles, so it gets a selection outline.
        let drawn_box = matches!(markup.kind, MarkupKind::Box | MarkupKind::Ellipse);
        if how.active == Some(markup.id) && drawn_box {
            if let Geometry::Polygon { pts, .. } = &markup.geometry {
                for corner in pts {
                    painter.rect_filled(Rect::from_center_size(at(*corner), vec2(8.0, 8.0)), CornerRadius::same(1), ACCENT);
                }
            }
        } else if let (true, Some(marker), Geometry::Points { pts }) = (how.active == Some(markup.id), marker, &markup.geometry) {
            for (i, &centre) in pts.iter().enumerate() {
                let width = if how.active_vertex == Some((0, i)) { 2.0 } else { 1.0 };
                let bounds = super::count_marker::screen_bounds(marker, centre, markup.style.width, &at)
                    .union(Rect::from_center_size(at(centre), vec2(5.0, 5.0))).expand(2.0);
                painter.rect_stroke(bounds, CornerRadius::same(1), Stroke::new(width, ACCENT), StrokeKind::Outside);
            }
        } else if how.active == Some(markup.id) && !matches!(markup.geometry, Geometry::Ink { .. }) {
            paint_handles(painter, &markup.geometry, how.active_vertex, closed, &at);
        } else if how.active == Some(markup.id) || how.picked.contains(&markup.id) {
            // Picked out with it: outlined as a drawn markup is. Only the one
            // the page has picked out offers its corners to drag.
            let area = match (marker, &markup.geometry) {
                (Some(marker), Geometry::Points { pts }) => pts.iter().fold(Rect::NOTHING, |b, &p| {
                    b.union(super::count_marker::screen_bounds(marker, p, markup.style.width, &at))
                }),
                _ => Rect::from_points(&points),
            };
            painter.rect_stroke(area.expand(PICK_SLACK), CornerRadius::same(2), Stroke::new(1.5, ACCENT), StrokeKind::Outside);
        }
        let text = match &measured.result {
            Ok(q) => q.text(markup.kind, &units, precision),
            Err(e) => Some(e.to_string()),
        };
        if let (Some(text), Some(middle)) = (text, label_spot(&markup.geometry, &points, &triangles, &at)) {
            let label = Label {
                colour: to_color32(markup.style.label_colour.unwrap_or(markup.style.stroke)),
                font: markup.style.label_font,
                size: markup.style.label_size,
            };
            paint_label(painter, middle, &text, label, per_point);
        }
    }
}

/// Draws the measurement being placed on page `page`, over everything else
/// on it.
pub(super) fn paint_placing(painter: &egui::Painter, doc: &Doc, page: usize, rect: Rect, g: &PageGeometry, how: &Painting) {
    let at = |p: Pt| {
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let per_point = rect.width() / doc.sizes[page].x;
    let scale = crate::app::scale::page_scale(doc, page);
    let units = scale.map_or(Default::default(), |s| s.display);
    let precision = scale.map_or(Default::default(), |s| s.precision);
    let Some(Preview { kind, points, geometry, split, .. }) = how.placing.filter(|preview| preview.page == page) else { return };
    if *split {
        let screen: Vec<_> = points.iter().map(|&point| at(pdf_pt(point))).collect();
        if screen.len() >= 2 {
            painter.extend(Shape::dashed_line(&screen, Stroke::new(2.0, ACCENT), 6.0, 4.0));
        }
        for point in screen {
            painter.circle_filled(point, 3.0, ACCENT);
        }
        return;
    }
    let outline = outline_of(geometry);
    let screen: Vec<Pos2> = outline.iter().copied().map(at).collect();
    let placed: Vec<Pos2> = points.iter().map(|&point| at(pdf_pt(point))).collect();
    let colour = to_color32(how.colour).gamma_multiply(how.opacity);
    let stroke = Stroke::new((how.width * per_point).max(1.0), colour);
    if let Geometry::Points { pts } = geometry {
        let existing = how.active.and_then(|id| doc.session.measures().get(id))
            .filter(|m| m.kind == MarkupKind::Count && m.page as usize == page);
        if let Some(markup) = existing {
            let colour = to_color32(markup.style.stroke).gamma_multiply(markup.style.opacity * 0.55);
            let fill = markup.style.fill.map(|rgb| to_color32(rgb).gamma_multiply(markup.style.fill_opacity * 0.55));
            if !doc.session.measures().compiled_count_marker(markup.id).is_some_and(|marker| {
                super::count_marker::paint(painter, pts, marker, markup.style.width, colour, fill, &at)
            }) {
                paint_marks(painter, &placed, Stroke::new((markup.style.width as f32 * per_point).max(1.0), colour), &markup.style.dash, per_point);
            }
        } else {
            let colour = colour.gamma_multiply(0.55);
            let fill = how.fill.map(|f| f.colour.gamma_multiply(0.55));
            if !how.count_marker.and_then(super::count_marker::tool_paths).is_some_and(|marker| {
                super::count_marker::paint(painter, pts, &marker, f64::from(how.width), colour, fill, &at)
            }) {
                paint_marks(painter, &placed, Stroke::new(stroke.width, colour), how.dash, per_point);
            }
        }
        return;
    }
    // The one being placed changes every frame anyway, so its triangles are
    // worked out here.
    let closed = matches!(kind, MarkupKind::Area | MarkupKind::Polygon);
    let placing_triangles: Vec<[Pos2; 3]> = if closed {
        markup_model::geom::triangulate(&outline).into_iter().map(|t| t.map(at)).collect()
    } else {
        Vec::new()
    };
    let patterned = line_style::is_dashed(how.dash, per_point);
    let fill = how.fill.filter(|_| !how.cutting_out);
    paint_shape(painter, &screen, &placing_triangles, closed, fill, if patterned { Stroke::NONE } else { stroke });
    if patterned { line_style::paint_dashed(painter, &screen, closed, stroke, how.dash, per_point); }
    // Ruled while it is being placed as well as once it is down.
    if let Some(fill) = fill.filter(|f| closed && f.pattern.is_ruled()) {
        if !placing_triangles.is_empty() {
            paint_pattern(painter, std::slice::from_ref(&screen), fill, per_point);
        }
    }
    if *kind == MarkupKind::Angle {
        paint_arc(painter, &placed, stroke, how.dash, per_point);
    }
    if *kind == MarkupKind::Arrow {
        paint_arrow_tip(painter, geometry, f64::from(how.width), stroke, &at);
    }
    // The circle grows with the line as it is drawn, so its size is there
    // before the second click.
    if let Some(circle) = implied_circle(*kind, geometry) {
        let circle: Vec<_> = circle.iter().map(|&p| at(p)).collect();
        if !line_style::paint_dashed(painter, &circle, false, stroke, how.dash, per_point) {
            painter.add(Shape::line(circle, stroke));
        }
    }
    for point in &placed {
        painter.circle_filled(*point, 3.0, colour);
    }
    if points.len() >= least_points(*kind) || (*kind == MarkupKind::Area && !placing_triangles.is_empty()) {
        let markup = MeasureMarkup::new(page as u32, *kind, geometry.clone());
        if let Ok(q) = quantities(&markup, scale) {
            if let (Some(text), Some(middle)) = (q.text(*kind, &units, precision), label_spot(geometry, &screen, &placing_triangles, &at)) {
                paint_label(painter, middle, &text, how.label, per_point);
            }
        }
    }
}


/// Where a measurement's number is written: in the middle of what a count or
/// a circle covers, and otherwise along or inside the shape itself.
fn label_spot(geometry: &Geometry, points: &[Pos2], triangles: &[[Pos2; 3]], at: &impl Fn(Pt) -> Pos2) -> Option<Pos2> {
    match geometry {
        Geometry::Points { .. } | Geometry::Ellipse { .. } => geometry.bounds().map(|b| at(b.center())),
        Geometry::Polygon { .. } | Geometry::CurvedPolygon { .. } => {
            let area = |t: &[Pos2; 3]| {
                let (ab, ac) = (t[1] - t[0], t[2] - t[0]);
                (ab.x * ac.y - ab.y * ac.x).abs()
            };
            triangles.iter().max_by(|a, b| area(a).total_cmp(&area(b)))
                .map(|t| t[0] + ((t[1] - t[0]) + (t[2] - t[0])) / 3.0)
                .or_else(|| points.first().copied())
        }
        _ => geometry.path_label_anchor().map(at),
    }
}

/// A solid head aligned with the final edge, even when the shaft is dashed.
fn paint_arrow_tip(painter: &egui::Painter, geometry: &Geometry, width: f64, stroke: Stroke, at: &impl Fn(Pt) -> Pos2) {
    if let Some((from, to)) = arrow_tip(geometry) {
        let [left, right] = markup_model::geom::arrow_head(from, to, width);
        painter.add(Shape::line(vec![at(left), at(to), at(right)], stroke));
    }
}

fn arrow_tip(geometry: &Geometry) -> Option<(Pt, Pt)> {
    let (anchors, controls): (&[Pt], &[Option<Pt>]) = match geometry {
        Geometry::Line { a, b } => return Some((*a, *b)),
        Geometry::Polyline { pts } => (pts, &[]),
        Geometry::CurvedPath { anchors, controls } => (anchors, controls),
        _ => return None,
    };
    anchors.windows(2).enumerate().rev().find_map(|(i, pair)| {
        let (a, tip) = (pair[0], pair[1]);
        let from = controls.get(i).copied().flatten().filter(|&c| c != tip).unwrap_or(a);
        (from != tip).then_some((from, tip))
    })
}

/// A cross at each place counted, so a mark shows where it was put without
/// covering what it marks.
pub(super) fn paint_marks(painter: &egui::Painter, points: &[Pos2], stroke: Stroke, dash: &[f64], scale: f32) {
    let reach = (stroke.width * 2.5).max(5.0);
    for p in points {
        let across = [pos2(p.x - reach, p.y), pos2(p.x + reach, p.y)];
        let down = [pos2(p.x, p.y - reach), pos2(p.x, p.y + reach)];
        if !line_style::paint_dashed(painter, &across, false, stroke, dash, scale) { painter.line_segment(across, stroke); }
        if !line_style::paint_dashed(painter, &down, false, stroke, dash, scale) { painter.line_segment(down, stroke); }
    }
}

/// The arc across the corner of an angle, between its arms and the shorter
/// way round, which is the angle measured.
fn paint_arc(painter: &egui::Painter, points: &[Pos2], stroke: Stroke, dash: &[f64], scale: f32) {
    let [a, corner, b] = points[..] else { return };
    let (first, second) = (a - corner, b - corner);
    if first.length() < 1.0 || second.length() < 1.0 {
        return;
    }
    let reach = (first.length().min(second.length()) * 0.3).clamp(8.0, 40.0);
    let (from, to) = (first.y.atan2(first.x), second.y.atan2(second.x));
    // The short way round: never more than half a turn.
    let mut sweep = to - from;
    while sweep > std::f32::consts::PI {
        sweep -= std::f32::consts::TAU;
    }
    while sweep < -std::f32::consts::PI {
        sweep += std::f32::consts::TAU;
    }
    let steps = 24;
    let arc: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let angle = from + sweep * i as f32 / steps as f32;
            corner + vec2(angle.cos(), angle.sin()) * reach
        })
        .collect();
    if !line_style::paint_dashed(painter, &arc, false, stroke, dash, scale) {
        painter.add(Shape::line(arc, stroke));
    }
}

/// How a quantity is written on the drawing, from the tool that measured it.
#[derive(Clone, Copy)]
pub(super) struct Label {
    pub(super) colour: Color32,
    pub(super) font: LabelFont,
    /// The size set, in points on the page.
    pub(super) size: f64,
}

/// A quantity, written straight on the drawing rather than in a card of its
/// own: it is set in the face, colour and size the tool says, so what is on
/// screen is what the file gets.
fn paint_label(painter: &egui::Painter, at: Pos2, text: &str, label: Label, per_point: f32) {
    let size = (label.size as f32 * per_point).clamp(7.0, 96.0);
    let font = match label.font {
        LabelFont::Sans => FontId::proportional(size),
        LabelFont::Mono => FontId::monospace(size),
    };
    let galley = painter.layout_no_wrap(text.to_owned(), font, label.colour);
    painter.galley(at - galley.size() / 2.0, galley, label.colour);
}

/// Draws a measurement's shape: an area filled and closed, anything else as a
/// line through its points.
///
/// An area is cut into triangles first. Filling it as one shape would only be
/// right while it stays convex: a shape with a notch in it would be filled
/// across the notch, and spikes would shoot out of it across the page.
/// How the inside of a measured area is painted: its colour with its own
/// transparency already in it, and how it is ruled.
#[derive(Clone, Copy)]
pub(super) struct Fill {
    pub(super) colour: Color32,
    pub(super) pattern: FillPattern,
    /// The ruling's own colour, with its own transparency in it.
    pub(super) ruling: Color32,
    /// How far apart the ruling is, in points on the page: the same cell the
    /// file's own pattern repeats.
    pub(super) cell: f64,
}

/// The line segments that rule `pattern` across a shape, clipped to it.
///
/// Scanline: each ruling is crossed against every edge of the outline and its
/// holes, the crossings sorted along it, and the inside drawn between
/// alternate pairs -- the even-odd rule the shape is filled by, so a hatch
/// stops at a cutout exactly as the fill does.
///
/// `spacing` is in screen points, so the hatch keeps its density at any zoom
/// and the work is bounded by what is on screen rather than by the size of the
/// shape on the page.
pub(super) fn hatch(rings: &[Vec<Pos2>], within: Rect, pattern: FillPattern, spacing: f32) -> Vec<[Pos2; 2]> {
    let mut out = Vec::new();
    if spacing <= 0.5 || !within.is_positive() {
        return out;
    }
    let dirs: &[(f32, f32)] = match pattern {
        FillPattern::Solid => return out,
        FillPattern::Diagonal => &[(0.707, 0.707)],
        FillPattern::Cross => &[(0.707, 0.707), (0.707, -0.707)],
        // Dots are ruled straight across and then stepped along, below.
        FillPattern::Horizontal | FillPattern::Dots => &[(1.0, 0.0)],
        FillPattern::Vertical => &[(0.0, 1.0)],
    };
    // Far enough either side of the middle to cross the shape whichever way
    // the rulings run.
    let middle = within.center();
    let reach = within.width().hypot(within.height()) / 2.0;
    let steps = (reach / spacing).ceil() as i32;
    for &(dx, dy) in dirs {
        let along = vec2(dx, dy);
        let across = vec2(-dy, dx);
        for step in -steps..=steps {
            let anchor = middle + across * (step as f32 * spacing);
            let (a, b) = (anchor - along * reach, anchor + along * reach);
            let mut crossings: Vec<f32> = Vec::new();
            for ring in rings {
                for edge in 0..ring.len() {
                    let (p, q) = (ring[edge], ring[(edge + 1) % ring.len()]);
                    if let Some(t) = crossing(a, b, p, q) {
                        crossings.push(t);
                    }
                }
            }
            crossings.sort_by(f32::total_cmp);
            for pair in crossings.chunks_exact(2) {
                out.push([a + (b - a) * pair[0], a + (b - a) * pair[1]]);
            }
        }
    }
    out
}

/// How far along `a`-`b` the segment `p`-`q` crosses it, if it does within
/// both.
fn crossing(a: Pos2, b: Pos2, p: Pos2, q: Pos2) -> Option<f32> {
    let (r, s) = (b - a, q - p);
    let denominator = r.x * s.y - r.y * s.x;
    if denominator.abs() < f32::EPSILON {
        return None;
    }
    let pa = p - a;
    let t = (pa.x * s.y - pa.y * s.x) / denominator;
    let u = (pa.x * r.y - pa.y * r.x) / denominator;
    ((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&t)).then_some(t)
}

/// Rules the inside of a shape, the way the pattern written into the file
/// rules it: the pattern alone, with no flat tint behind it, since an
/// uncoloured tiling pattern paints only what it draws.
pub(super) fn paint_pattern(painter: &egui::Painter, rings: &[Vec<Pos2>], fill: Fill, per_point: f32) {
    let colour = fill.ruling;
    let Some(within) = bounds_of(rings) else { return };
    let clip = painter.clip_rect().expand(2.0);
    if !within.intersects(clip) || colour == Color32::TRANSPARENT { return; }
    // The same cell the file's pattern repeats, in points on the page, so the
    // hatch here is the hatch there. Kept above a few pixels whatever the
    // zoom: below that it reads as a tint rather than a hatch, and the work
    // grows with no one able to see it.
    let spacing = (fill.cell as f32 * per_point).max(3.0);
    let stroke = Stroke::new(1.0, colour);
    if fill.pattern == FillPattern::Dots {
        // One antialiased sprite mesh instead of a separate circle shape per dot.
        // Keep the phase relative to each uncut run so panning never shifts it.
        let ctx = painter.ctx();
        let key = Id::unique("hatch-dot");
        let texture = ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(key)).unwrap_or_else(|| {
            let pixels = (0..256).map(|i| {
                let distance = vec2((i % 16) as f32 - 7.5, (i / 16) as f32 - 7.5).length() / 4.0;
                Color32::from_white_alpha(((1.6 - distance) * 255.0) as u8)
            }).collect();
            let texture = ctx.load_texture("hatch-dot", egui::ColorImage::new([16, 16], pixels), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(key, texture.clone()));
            texture
        });
        let mut mesh = egui::epaint::Mesh::with_texture(texture.id());
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        for [from, to] in hatch(rings, within, FillPattern::Dots, spacing) {
            if from.y < clip.top() || from.y > clip.bottom() { continue; }
            let first = ((clip.left() - from.x) / spacing).ceil().max(0.0) as i32;
            let last = ((to.x.min(clip.right()) - from.x) / spacing).floor() as i32;
            for step in first..=last {
                let center = from + vec2(step as f32 * spacing, 0.0);
                mesh.add_rect_with_uv(Rect::from_center_size(center, vec2(4.0, 4.0)), uv, colour);
            }
        }
        if !mesh.is_empty() { painter.add(Shape::mesh(mesh)); }
        return;
    }
    for [from, to] in hatch(rings, within, fill.pattern, spacing) {
        painter.line_segment([from, to], stroke);
    }
}

fn bounds_of(rings: &[Vec<Pos2>]) -> Option<Rect> {
    let mut points = rings.iter().flatten();
    let first = *points.next()?;
    Some(points.fold(Rect::from_min_max(first, first), |b, &p| b.union(Rect::from_min_max(p, p))))
}

/// Texture coordinates follow the PDF-space shape, not its on-screen orientation.
/// The existing triangles clip both concave outlines and holes without a CPU pixel mask.
fn paint_gradient(painter: &egui::Painter, markup: &MeasureMarkup, triangles: &[[Pt; 3]], at: &impl Fn(Pt) -> Pos2) -> bool {
    if triangles.is_empty() || markup.style.gradient.is_none() { return false; }
    let Some(b) = markup.geometry.bounds().filter(|b| b.width() > 0.0 && b.height() > 0.0) else { return false };
    paint_gradient_mesh(painter, &markup.style, triangles.iter().flatten().map(|&p| {
        let uv = pos2(((p.x - b.min.x) / b.width()) as f32, ((p.y - b.min.y) / b.height()) as f32);
        (at(p), uv)
    }))
}

/// Page shapes and tool previews supply triangles with bottom-left-origin UVs.
pub(super) fn paint_gradient_mesh(painter: &egui::Painter, style: &markup_model::markup::Style, vertices: impl Iterator<Item = (Pos2, Pos2)>) -> bool {
    use markup_model::markup::Gradient;
    let Some(g) = style.gradient.as_ref().filter(|g| style.fill.is_some() && g.valid()) else { return false };
    type Cache = Vec<(Gradient, egui::TextureHandle)>;
    let key = Id::unique("gradient-textures");
    let ctx = painter.ctx();
    let cached = ctx.data_mut(|d| d.get_temp_mut_or_default::<Cache>(key).iter().find(|(entry, _)| entry == g).map(|(_, t)| t.clone()));
    let texture = cached.unwrap_or_else(|| {
        const SIDE: usize = 128;
        let ([x, y], [ex, ey]) = g.axis();
        let (dx, dy) = (ex - x, ey - y);
        let pixels = (0..SIDE * SIDE).map(|i| {
            let u = (i % SIDE) as f32 / (SIDE - 1) as f32 - x;
            let v = (i / SIDE) as f32 / (SIDE - 1) as f32 - y;
            let t = if g.radial { u.hypot(v) / dx } else { (u * dx + v * dy) / (dx * dx + dy * dy) };
            let sample = g.sample(t);
            to_color32(sample.colour).gamma_multiply(sample.opacity)
        }).collect();
        let handle = ctx.load_texture("gradient", egui::ColorImage::new([SIDE, SIDE], pixels), egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<Cache>(key);
            if cache.len() >= 64 { drop(cache.remove(0)); }
            cache.push((g.clone(), handle.clone()));
        });
        handle
    });
    let mut mesh = egui::epaint::Mesh::with_texture(texture.id());
    let color = Color32::WHITE.gamma_multiply(style.fill_opacity);
    for (pos, uv) in vertices {
        mesh.indices.push(mesh.vertices.len() as u32);
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color });
    }
    painter.add(Shape::mesh(mesh));
    true
}

fn paint_shape(painter: &egui::Painter, points: &[Pos2], triangles: &[[Pos2; 3]], area: bool, fill: Option<Fill>, stroke: Stroke) {
    if !area {
        // An open path mitres its corners within reason; a closed one does
        // not (see the tests), so only closed shapes have their joins drawn.
        painter.add(Shape::line(points.to_vec(), stroke));
        return;
    }
    // An outline that crosses itself has no triangles: it shows as an outline
    // alone, which is the honest picture, and its quantity says what's wrong.
    //
    // Drawn as filled shapes, each triangle would be smoothed at its edges by
    // spreading its corners outwards, by one over the sine of half the angle:
    // a sliver, which is what cutting up a shape that doubles back gives, then
    // throws a long faint spike out of the shape. A mesh is drawn as it is.
    // The flat fill, with whatever is ruled over it drawn afterwards by the
    // caller -- the order the file paints them in.
    if let (false, Some(fill)) = (triangles.is_empty(), fill) {
        let mut mesh = egui::epaint::Mesh::default();
        for triangle in triangles {
            let base = mesh.vertices.len() as u32;
            for corner in triangle {
                mesh.vertices.push(egui::epaint::Vertex { pos: *corner, uv: egui::epaint::WHITE_UV, color: fill.colour });
            }
            mesh.indices.extend([base, base + 1, base + 2]);
        }
        painter.add(Shape::mesh(mesh));
    }
    paint_joined(painter, points, true, stroke);
}

/// The points a measurement is drawn through, in the order they join up. A
/// line's two ends are held as a ring each, since that is how a vertex is
/// addressed for dragging, so they are put back together here.
/// `outline_of` for a markup, which knows more than its geometry: an oval drawn
/// on the page is held as the corners of its box, and is drawn as the ring
/// round it.
pub(super) fn outline_for(markup: &MeasureMarkup) -> Vec<Pt> {
    match (markup.kind, &markup.geometry) {
        (MarkupKind::Ellipse, Geometry::Polygon { pts, .. }) if pts.len() == 4 => markup_model::geom::oval_ring(pts, 64),
        (_, geometry) => outline_of(geometry),
    }
}

pub(super) fn outline_of(geometry: &Geometry) -> Vec<Pt> {
    match geometry {
        Geometry::Line { .. } | Geometry::Polyline { .. } | Geometry::CurvedPath { .. } => geometry.flattened_path(),
        Geometry::Points { pts } | Geometry::Polygon { pts, .. } => pts.clone(),
        Geometry::CurvedPolygon { .. } => geometry.flattened_polygon().map_or_else(Vec::new, |(outer, _)| outer),
        // Drawn as a ring of points around the rim, closing on itself.
        Geometry::Ellipse { rect } => rim(rect.center(), rect.width() / 2.0, rect.height() / 2.0),
        Geometry::Ink { strokes } => strokes.first().cloned().unwrap_or_default(),
    }
}

/// A ring of points around the rim of an ellipse, closing on itself, which is
/// how a circle is drawn: as a many-sided shape whose corners are too shallow
/// to show.
fn rim(centre: Pt, rx: f64, ry: f64) -> Vec<Pt> {
    const STEPS: usize = 64;
    let mut ring: Vec<Pt> = (0..STEPS)
        .map(|i| {
            let angle = i as f64 / STEPS as f64 * std::f64::consts::TAU;
            Pt::new(centre.x + rx * angle.cos(), centre.y + ry * angle.sin())
        })
        .collect();
    // Closed on the point it started from rather than on a point a whole turn
    // round, which lands a hair off it and leaves a nick in the line.
    ring.push(ring[0]);
    ring
}

/// Draws a line through `points`, each piece on its own with a round patch at
/// the joints.
///
/// Drawn as one closed path, a corner that doubles back on itself grows a
/// spike: the join reaches out by one over the cosine of half the angle, and
/// a closed path has no limit on it -- an outline 200 points across reached
/// 800. Estimators trace back along a line all the time, around a kerb or
/// back down a return, so the joins are drawn rather than mitred.
pub(super) fn paint_joined(painter: &egui::Painter, points: &[Pos2], closed: bool, stroke: Stroke) {
    if points.len() < 2 {
        // A single point still shows, as a dot the width of the line.
        if let [one] = points {
            painter.circle_filled(*one, stroke.width.max(1.0) / 2.0, stroke.color);
        }
        return;
    }
    let ends = points.len() - usize::from(!closed);
    for i in 0..ends {
        let (from, to) = (points[i], points[(i + 1) % points.len()]);
        painter.line_segment([from, to], stroke);
    }
    // The joints, and the ends of a closed shape, filled round.
    let joints = if closed { 0..points.len() } else { 1..points.len() - 1 };
    for i in joints {
        painter.circle_filled(points[i], stroke.width / 2.0, stroke.color);
    }
}

/// The measurement at a point in user space, and what part of it, from a
/// document being drawn.
pub(super) fn measurement_at_in(doc: &Doc, page: usize, (x, y): (f32, f32), slack: f32) -> Option<(MarkupId, Hit)> {
    doc.session.measures().pick_in(page as u32, Pt::new(f64::from(x), f64::from(y)), f64::from(slack), doc.session.layers())
}


/// The handles of the measurement picked out: a filled square at each corner,
/// the one picked out larger, and a hollow one in the middle of each edge,
/// which is where a corner is added.
fn paint_handles(painter: &egui::Painter, geometry: &Geometry, active: Option<(usize, usize)>, closed: bool, at: &impl Fn(Pt) -> Pos2) {
    // A circle is held by its rim, at the four points of the compass, and
    // shows its middle.
    if let Geometry::Ellipse { rect } = geometry {
        let (c, rx, ry) = (rect.center(), rect.width() / 2.0, rect.height() / 2.0);
        painter.circle_filled(at(c), 3.0, ACCENT);
        for (dx, dy) in [(rx, 0.0), (0.0, ry), (-rx, 0.0), (0.0, -ry)] {
            painter.rect_filled(Rect::from_center_size(at(Pt::new(c.x + dx, c.y + dy)), vec2(8.0, 8.0)), CornerRadius::same(1), ACCENT);
        }
        return;
    }
    let rings: Vec<Vec<Pt>> = match geometry {
        // A line's two ends are a ring each; its handles are one ring.
        Geometry::Line { a, b } => vec![vec![*a, *b]],
        _ => geometry.rings().iter().map(|ring| ring.to_vec()).collect(),
    };
    // A count's marks aren't joined up, so there are no edges to add one in.
    let joined = !matches!(geometry, Geometry::Points { .. });
    for (r, ring) in rings.iter().enumerate() {
        let closes = closed && (ring.len() > 2 || (ring.len() == 2 && matches!(geometry, Geometry::CurvedPolygon { .. })));
        let edges = match (joined, closes) {
            (false, _) => 0,
            (true, true) => ring.len(),
            (true, false) => ring.len().saturating_sub(1),
        };
        for i in 0..edges {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            let controls = match geometry {
                Geometry::CurvedPath { controls, .. } => Some(controls),
                Geometry::CurvedPolygon { controls, .. } if r == 0 => Some(controls),
                Geometry::CurvedPolygon { hole_controls, .. } => hole_controls.get(r - 1),
                _ => None,
            };
            let middle = controls.and_then(|c| c.get(i)).copied().flatten().map_or_else(
                || at(a).lerp(at(b), 0.5), |c| at(markup_model::geom::quadratic_point(a, c, b, 0.5)),
            );
            let box_ = Rect::from_center_size(middle, vec2(6.0, 6.0));
            painter.rect_filled(box_, CornerRadius::same(1), SURFACE);
            painter.rect_stroke(box_, CornerRadius::same(1), Stroke::new(1.0, ACCENT), StrokeKind::Middle);
        }
        for (i, point) in ring.iter().enumerate() {
            let size = if active == Some((r, i)) { 11.0 } else { 8.0 };
            painter.rect_filled(Rect::from_center_size(at(*point), vec2(size, size)), CornerRadius::same(1), ACCENT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::HeadlessOutput;
    use markup_model::markup::Geometry;

    #[test]
    fn an_oval_is_drawn_round_its_box_not_along_it() {
        let corners = vec![Pt::new(0.0, 0.0), Pt::new(200.0, 0.0), Pt::new(200.0, 100.0), Pt::new(0.0, 100.0)];
        let oval = MeasureMarkup::new(0, MarkupKind::Ellipse, Geometry::Polygon { pts: corners.clone(), holes: Vec::new() });
        let ring = outline_for(&oval);
        assert!(ring.len() > 16, "a ring of points, not the box's four corners");
        assert!(ring.iter().all(|p| (((p.x - 100.0) / 100.0).powi(2) + ((p.y - 50.0) / 50.0).powi(2) - 1.0).abs() < 1e-9), "each on the ellipse");
        let frame = MeasureMarkup::new(0, MarkupKind::Box, Geometry::Polygon { pts: corners, holes: Vec::new() });
        assert_eq!(outline_for(&frame).len(), 4, "a frame is its corners");
    }

    #[test]
    fn rectangle_drag_works_in_both_directions() {
        let forward = rectangle_points((10.0, 20.0), (40.0, 60.0)).unwrap();
        let reverse = rectangle_points((40.0, 60.0), (10.0, 20.0)).unwrap();
        for points in [&forward, &reverse] {
            let Geometry::Polygon { pts, .. } = geometry_of(MarkupKind::Area, points) else { panic!("expected area polygon") };
            assert_eq!(pts.len(), 4);
            assert_eq!(markup_model::geom::signed_area(&pts).abs(), 1200.0);
        }
        assert!(rectangle_points((10.0, 20.0), (40.0, 20.0)).is_none());
    }

    /// The bounds of the triangles a shape really comes to. A shape's own
    /// bounding box is worked out from its points, so it would hide the very
    /// spike these tests are about.
    fn tessellated_bounds(shapes: Vec<Shape>) -> Rect {
        use eframe::egui::epaint::{tessellator::Tessellator, Mesh, TessellationOptions};
        let mut mesh = Mesh::default();
        let mut tessellator = Tessellator::new(1.0, TessellationOptions::default(), [16, 16], vec![]);
        for shape in shapes {
            tessellator.tessellate_shape(shape, &mut mesh);
        }
        mesh.vertices.iter().fold(Rect::NOTHING, |bounds, v| bounds.union(Rect::from_min_max(v.pos, v.pos)))
    }

    /// The bounds of what `paint_joined` draws for these points.
    fn drawn_bounds(points: &[Pos2], closed: bool) -> Rect {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ctx| {
            paint_joined(&ctx.debug_painter(), points, closed, Stroke::new(3.0, Color32::RED));
        });
        // The fonts it prepared aren't wanted here, only the shapes.
        output.textures_delta.clear();
        tessellated_bounds(output.shapes.into_iter().map(|clipped| clipped.shape).collect())
    }

    #[test]
    fn a_line_doubling_back_on_itself_grows_no_spike() {
        // Out and almost straight back on itself: the sharpest corner there
        // is, and the one that used to shoot a spike off the page.
        let points = [pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(101.0, 102.0)];
        let drawn = drawn_bounds(&points, false);
        let want = Rect::from_points(&points).expand(4.0);
        assert!(want.contains_rect(drawn), "drawn {drawn:?} reaches outside the line {want:?}");

        // The same corner in a closed shape.
        let ring = [pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(101.0, 102.0), pos2(100.0, 300.0)];
        let drawn = drawn_bounds(&ring, true);
        let want = Rect::from_points(&ring).expand(4.0);
        assert!(want.contains_rect(drawn), "drawn {drawn:?} reaches outside the shape {want:?}");
    }

    #[test]
    fn drawn_as_one_closed_path_that_corner_spikes() {
        // Why a closed shape's joins are drawn: a closed path mitres its
        // corners without limit, so an outline 200 points across reaches 800.
        // If this ever stops being true, `paint_joined` can go.
        let points = vec![pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(101.0, 102.0)];
        let drawn = tessellated_bounds(vec![Shape::closed_line(points.clone(), Stroke::new(3.0, Color32::RED))]);
        assert!(!Rect::from_points(&points).expand(4.0).contains_rect(drawn), "the mitre reaches out to {drawn:?}");
        // An open path keeps to itself, so those are drawn as one path.
        let open = tessellated_bounds(vec![Shape::line(points.clone(), Stroke::new(3.0, Color32::RED))]);
        assert!(Rect::from_points(&points).expand(4.0).contains_rect(open), "an open path reaches out to {open:?}");
    }

    #[test]
    fn an_area_draws_nothing_outside_itself() {
        // Fill and outline together, for a triangle and for a shape with a
        // notch: nothing drawn may reach past the corners, however thin a
        // piece of it is.
        for ring in [
            vec![pos2(100.0, 100.0), pos2(300.0, 120.0), pos2(280.0, 400.0)],
            vec![pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(300.0, 300.0), pos2(200.0, 150.0), pos2(100.0, 300.0)],
            // A near-straight corner, where a sliver triangle comes out.
            vec![pos2(100.0, 100.0), pos2(200.0, 100.5), pos2(300.0, 100.0), pos2(300.0, 200.0)],
            // Doubling back on itself, which cuts into slivers: filled as
            // shapes, one of these threw a spike hundreds of points long.
            vec![pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(299.0, 100.6), pos2(299.0, 300.0), pos2(100.0, 300.0)],
        ] {
            let points: Vec<Pt> = ring.iter().map(|p| Pt::new(f64::from(p.x), f64::from(p.y))).collect();
            let triangles: Vec<[Pos2; 3]> = markup_model::geom::triangulate(&points)
                .into_iter()
                .map(|t| [pos2(t[0].x as f32, t[0].y as f32), pos2(t[1].x as f32, t[1].y as f32), pos2(t[2].x as f32, t[2].y as f32)])
                .collect();
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(Default::default(), |ctx| {
                paint_shape(&ctx.debug_painter(), &ring, &triangles, true, Some(Fill { colour: Color32::RED, pattern: FillPattern::Solid, ruling: Color32::RED, cell: 6.0 }), Stroke::new(3.0, Color32::RED));
            });
            output.textures_delta.clear();
            let drawn = tessellated_bounds(output.shapes.into_iter().map(|clipped| clipped.shape).collect());
            let want = Rect::from_points(&ring).expand(4.0);
            assert!(want.contains_rect(drawn), "{:?} drawn to {drawn:?}, outside {want:?}", ring.len());
        }
    }

    #[test]
    fn filled_as_a_shape_a_sliver_spikes() {
        // Why an area is filled as a mesh: a filled shape is smoothed by
        // spreading its corners outwards, without limit, so a sliver 200
        // points across reaches 660. Cutting up a shape that doubles back
        // gives slivers, which is where the faint spikes came from.
        let sliver = vec![pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(299.0, 100.6)];
        let filled = tessellated_bounds(vec![Shape::convex_polygon(sliver.clone(), Color32::RED, Stroke::NONE)]);
        assert!(!Rect::from_points(&sliver).expand(2.0).contains_rect(filled), "the smoothing reaches out to {filled:?}");
    }

    #[test]
    fn points_are_taken_back_and_put_down_again_while_drawing() {
        let mut placing = Placing::new(MarkupKind::Area, 0, (10.0, 10.0));
        placing.place((20.0, 10.0), None);
        placing.place((20.0, 20.0), None);
        assert!(placing.take_back() && placing.take_back());
        assert_eq!(placing.points, [(10.0, 10.0)]);
        assert!(placing.put_back());
        assert_eq!(placing.points, [(10.0, 10.0), (20.0, 10.0)]);
        // Placing another point is a new course: what was taken back is gone.
        placing.place((30.0, 30.0), None);
        assert!(!placing.put_back());
        // Taking back every point leaves the tool in hand, with nothing drawn.
        assert!(placing.take_back() && placing.take_back() && placing.take_back());
        assert!(placing.points.is_empty() && !placing.take_back());
    }

    struct Gesture {
        app: App,
        ctx: egui::Context,
        frame: eframe::Frame,
    }

    impl Gesture {
        fn new(tool: Option<MeasureTool>) -> Self {
            let (mut app, ctx) = super::super::tests::app_with_a_document();
            let page = PageGeometry { rotation: 0, bounds: PdfBox { left: 17.0, bottom: 23.0, right: 617.0, top: 823.0 } };
            app.doc.as_mut().unwrap().geometry = vec![Some(page); 3];
            if let Some(tool) = tool {
                app.set_measure_tool(Some(tool));
            } else {
                app.take_up_drawing(crate::domain::MarkupKind::Line);
            }
            let mut gesture = Self { app, ctx, frame: eframe::Frame::_new_kittest() };
            for _ in 0..2 {
                gesture.run(Modifiers::NONE, vec![]);
            }
            gesture
        }

        fn run(&mut self, modifiers: Modifiers, mut events: Vec<egui::Event>) {
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 900.0))), events, ..Default::default() };
            let mut output = HeadlessOutput(self.ctx.run_ui(raw, |ui| eframe::App::ui(&mut self.app, ui, &mut self.frame)));
            output.textures_delta.clear();
        }

        fn at(&self, x: f32, y: f32) -> Pos2 {
            let rect = self.app.page_rects[&0];
            rect.min + vec2(x * rect.width(), y * rect.height())
        }

        fn pdf(&self, pos: Pos2) -> Pt {
            pdf_pt(self.app.pdf_point(0, pos).unwrap())
        }

        fn control(&self, pivot: Pos2, pointer: Pos2) -> Pt {
            let point = |pos| self.app.pdf_point(0, pos).unwrap();
            pdf_pt(super::super::drag::incoming_control(point(pivot), point(pointer)))
        }

        fn button(&mut self, pos: Pos2, pressed: bool, modifiers: Modifiers) {
            self.run(modifiers, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, pressed, modifiers, button: egui::PointerButton::Primary,
            }]);
        }

        fn click(&mut self, pos: Pos2, modifiers: Modifiers) {
            self.button(pos, true, modifiers);
            self.button(pos, false, modifiers);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.run(modifiers, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        }

        fn saved(&self) -> Vec<(MarkupKind, Geometry)> {
            self.app.doc.as_ref().unwrap().session.measures().iter().map(|(m, _)| (m.kind, m.geometry.clone())).collect()
        }
    }

    mod split_gesture;

    #[test]
    fn scratchpad_draws_on_both_sides_and_above_first_sheet_even_at_overview_zoom() {
        for zoom in [0.4, 0.2] {
            let mut ui = Gesture::new(None);
            ui.app.zoom_mode = ZoomMode::Custom;
            ui.app.zoom = zoom;
            ui.app.rest_view = true;
            ui.app.take_up_drawing(crate::domain::MarkupKind::Rectangle);
            ui.run(Modifiers::NONE, vec![]);
            ui.app.scroll_y = Some(ui.app.scroll_offset.y - 100.);
            for _ in 0..4 { ui.run(Modifiers::NONE, vec![]); }
            let page = ui.app.page_rects[&0];
            for (i, (x,y)) in [(-0.22,0.45), (1.1,0.45), (0.45,-0.16)].into_iter().enumerate() {
                let a = ui.at(x, y);
                let b = ui.at(x+0.12, y+0.08);
                for p in [a,b] {
                    assert!(!page.contains(p) && ui.app.viewer_rect.contains(p), "{p:?} {page:?} {:?}", ui.app.viewer_rect);
                }
                ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(a)]);
                ui.button(a, true, Modifiers::NONE);
                ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(b)]);
                ui.button(b, false, Modifiers::NONE);
                assert_eq!(ui.saved().len(), i+1, "zoom {zoom} start {a:?} end {b:?}");
            }
        }
    }

    #[test]
    fn scratchpad_pans_past_scroll_limits_and_hides_off_sheet_work_in_paired_view() {
        let mut ui = Gesture::new(None);
        ui.app.zoom_mode = ZoomMode::Custom;
        ui.app.zoom = 0.5;
        ui.app.rest_view = true;
        for _ in 0..3 { ui.run(Modifiers::NONE, vec![]); }
        let initial = ui.app.page_rects[&0];
        for _ in 0..10 {
            ui.app.scroll_x = Some(ui.app.scroll_offset.x - 460.);
            ui.run(Modifiers::NONE, vec![]);
        }
        let page = ui.app.page_rects[&0];
        assert!((page.left() - initial.left() - 4600.).abs() < 1., "{page:?} {initial:?}");
        ui.app.take_up_drawing(crate::domain::MarkupKind::Rectangle);
        let a = pos2(ui.app.viewer_rect.center().x, page.top() + 90.);
        let b = a + vec2(50., 45.);
        ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(a)]);
        ui.button(a, true, Modifiers::NONE);
        ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(b)]);
        ui.button(b, false, Modifiers::NONE);
        assert_eq!(ui.saved().len(), 1);
        let original = ui.saved();
        ui.app.set_side_by_side(true);
        for _ in 0..3 { ui.run(Modifiers::NONE, vec![]); }
        assert_eq!(ui.app.drawing_area(0), Some(ui.app.page_rects[&0]));
        assert_eq!(ui.saved(), original);
        ui.app.set_side_by_side(false);
        for _ in 0..3 { ui.run(Modifiers::NONE, vec![]); }
        assert_eq!(ui.saved(), original);
    }

    #[test]
    fn scratchpad_preview_follows_pointer_off_paper() {
        let mut ui = Gesture::new(Some(MeasureTool::Count));
        ui.app.zoom_mode = ZoomMode::Custom;
        ui.app.zoom = 0.4;
        for _ in 0..3 { ui.run(Modifiers::NONE, vec![]); }
        let pos = ui.at(-0.05, 0.4);
        ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(pos)]);
        assert!(ui.app.viewer_rect.contains(pos));
        assert!(ui.app.placing_preview().is_some());
    }

    #[test]
    fn ctrl_drag_length_down_and_right_bends_up_and_left_from_the_fixed_endpoint() {
        let mut ui = Gesture::new(Some(MeasureTool::Length));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b) = (ui.at(0.2, 0.15), ui.at(0.7, 0.15));
        let drag = b + vec2(12.0, 18.0);
        ui.click(a, ctrl); // No incoming segment yet.
        ui.button(b, true, ctrl);
        assert!(ui.saved().is_empty());
        ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(drag)]); // Releasing Ctrl doesn't change the gesture.
        let preview = ui.app.placing_preview().unwrap().geometry;
        let Geometry::CurvedPath { anchors, controls } = &preview else { panic!("expected a curved path") };
        let (start, end, pointer) = (ui.pdf(a), ui.pdf(b), ui.pdf(drag));
        assert_eq!(*anchors, vec![start, end]);
        let control = controls[0].unwrap();
        // PDF user space is y-up, unlike the pointer's screen coordinates.
        assert!(pointer.x > end.x && pointer.y < end.y);
        assert!(control.x < end.x && control.y > end.y);
        assert!(control.midpoint(pointer).dist(end) < 0.001);
        let halfway = markup_model::geom::quadratic_point(start, control, end, 0.5);
        let on_chord = markup_model::geom::quadratic_point(start, end, end, 0.5);
        assert!(halfway.x < on_chord.x && halfway.y > on_chord.y);
        assert_eq!(outline_of(&preview), preview.flattened_path());
        assert!(outline_of(&preview).len() > 2 && ui.saved().is_empty());
        ui.button(drag, false, Modifiers::NONE);
        assert_eq!(ui.saved(), vec![(MarkupKind::Length, preview)]);
        assert!(ui.app.placing.is_none());
        ui.app.undo_step(false);
        assert!(ui.saved().is_empty());
    }

    #[test]
    fn ctrl_click_length_with_small_slip_keeps_legacy_line_and_press_position() {
        let mut ui = Gesture::new(Some(MeasureTool::Length));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b) = (ui.at(0.2, 0.15), ui.at(0.7, 0.15));
        ui.click(a, ctrl);
        ui.button(b, true, ctrl);
        ui.button(b + vec2(1.0, 1.0), false, ctrl);
        assert_eq!(ui.saved(), vec![(MarkupKind::Length, Geometry::Line { a: ui.pdf(a), b: ui.pdf(b) })]);
    }

    #[test]
    fn polyline_draft_undo_redo_cancel_and_finish_keep_controls_with_their_segments() {
        let mut ui = Gesture::new(Some(MeasureTool::Polylength));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b, c, d, e) = (ui.at(0.2, 0.15), ui.at(0.45, 0.15), ui.at(0.7, 0.15), ui.at(0.5, 0.29), ui.at(0.75, 0.34));
        ui.click(a, ctrl);
        ui.click(b, ctrl);
        ui.button(c, true, ctrl);
        ui.button(d, false, ctrl);
        let expected = Geometry::CurvedPath { anchors: vec![ui.pdf(a), ui.pdf(b), ui.pdf(c)], controls: vec![None, Some(ui.control(c, d))] };
        assert_eq!(ui.app.placing.as_ref().unwrap().preview(None).geometry, expected);
        ui.app.undo_step(false);
        assert!(matches!(ui.app.placing.as_ref().unwrap().preview(None).geometry, Geometry::Polyline { .. }));
        ui.app.undo_step(true);
        assert_eq!(ui.app.placing.as_ref().unwrap().preview(None).geometry, expected);
        ui.button(e, true, ctrl);
        ui.run(ctrl, vec![egui::Event::PointerMoved(d)]);
        ui.app.undo_step(false); // Cancels the uncommitted drag, not the previous segment.
        ui.button(d, false, ctrl);
        assert_eq!(ui.app.placing.as_ref().unwrap().preview(None).geometry, expected);
        ui.key(Key::Enter, Modifiers::NONE);
        assert_eq!(ui.saved(), vec![(MarkupKind::Polylength, expected)]);
        ui.click(a, ctrl);
        ui.button(b, true, ctrl);
        ui.run(ctrl, vec![egui::Event::PointerMoved(d)]);
        ui.key(Key::Escape, ctrl);
        ui.button(d, false, Modifiers::NONE);
        assert!(ui.app.placing.is_none() && ui.saved().len() == 1);

        ui.click(a, ctrl);
        ui.button(c, true, ctrl);
        ui.button(d, false, ctrl);
        ui.click(c, ctrl); // A repeat on the last anchor finishes without adding one.
        assert!(ui.app.placing.is_none());
        assert!(ui.saved().contains(&(MarkupKind::Polylength, Geometry::CurvedPath {
            anchors: vec![ui.pdf(a), ui.pdf(c)], controls: vec![Some(ui.control(c, d))],
        })));
    }

    #[test]
    fn draw_line_click_then_ctrl_drag_curves_but_ordinary_drag_stays_straight() {
        let mut ui = Gesture::new(None);
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b, c) = (ui.at(0.2, 0.15), ui.at(0.7, 0.15), ui.at(0.5, 0.3));
        ui.click(a, Modifiers::NONE);
        assert!(ui.saved().is_empty());
        ui.button(b, true, ctrl);
        ui.button(c, false, ctrl);
        let curve = (MarkupKind::Line, Geometry::CurvedPath { anchors: vec![ui.pdf(a), ui.pdf(b)], controls: vec![Some(ui.control(b, c))] });
        assert_eq!(ui.saved(), vec![curve.clone()]);
        ui.click(b, Modifiers::NONE); // A prior anchor must not affect an ordinary drag.
        ui.button(a, true, Modifiers::NONE);
        ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(c)]);
        ui.button(c, false, Modifiers::NONE);
        let straight = (MarkupKind::Line, Geometry::Line { a: ui.pdf(a), b: ui.pdf(c) });
        let saved = ui.saved();
        assert!(saved.len() == 2 && saved.contains(&curve) && saved.contains(&straight), "{saved:?}");
        assert!(ui.app.placing.is_none());
    }

    #[test]
    fn draw_line_clicks_open_notes_and_dismiss_popups_without_leaving_a_draft() {
        let mut ui = Gesture::new(None);
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (bare, note, legacy) = (ui.at(0.5, 0.1), ui.at(0.22, 0.15), ui.at(0.75, 0.15));
        let bounds = |at: Pos2| {
            let p = ui.pdf(at);
            PdfBox::spanning([p.x as f32 - 10.0, p.y as f32 - 5.0], [p.x as f32 + 10.0, p.y as f32 + 5.0])
        };
        let (note_bounds, legacy_bounds) = (bounds(note), bounds(legacy));
        let doc = ui.app.doc.as_mut().unwrap();
        doc.session.apply(Command::AddHighlights(vec![Highlight {
            key: None, page: 0, quads: vec![note_bounds], color: [1.0, 1.0, 0.0],
            comment: "Highlight note".into(), author: String::new(), snippet: String::new(),
        }]));
        doc.session.apply(Command::AddMarkup(Markup {
            key: None, page: 0, kind: crate::domain::MarkupKind::Rectangle, points: vec![], bounds: legacy_bounds,
            color: [1.0, 0.0, 0.0], width: 1.0, style: Default::default(), name: String::new(),
            comment: "Markup note".into(), author: String::new(),
        }));

        ui.click(bare, Modifiers::NONE);
        assert!(ui.app.placing.is_some(), "the bare page can anchor a curve");
        ui.click(note, Modifiers::NONE);
        assert!(matches!(ui.app.popup.as_ref().map(|p| &p.mode), Some(PopupMode::Edit(_))));
        assert!(ui.app.placing.is_none(), "opening a note drops the previous anchor");
        ui.click(bare, Modifiers::NONE);
        assert!(ui.app.popup.is_none() && ui.app.placing.is_none(), "dismissal is not an anchor click");

        ui.click(bare, Modifiers::NONE);
        assert!(ui.app.placing.is_some());
        ui.click(legacy, ctrl); // A captured Ctrl press that doesn't become a drag still opens the note.
        assert!(matches!(ui.app.popup.as_ref().map(|p| &p.mode), Some(PopupMode::Markup(_))));
        assert!(ui.app.placing.is_none());
        ui.click(bare, Modifiers::NONE);
        assert!(ui.app.popup.is_none() && ui.app.placing.is_none());
        ui.key(Key::Z, ctrl);
        assert!(ui.app.doc.as_ref().unwrap().session.markups().is_empty(), "Ctrl+Z undoes the document edit");
    }

    #[test]
    fn polygon_closes_curved_edges_without_measuring() {
        let mut ui = Gesture::new(Some(MeasureTool::Polygon));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b, c) = (ui.at(0.25, 0.18), ui.at(0.7, 0.18), ui.at(0.7, 0.45));
        ui.click(a, Modifiers::NONE);
        ui.button(b, true, ctrl);
        ui.button(ui.at(0.92, 0.24), false, ctrl);
        ui.click(c, Modifiers::NONE);
        ui.click(a, Modifiers::NONE);
        assert!(matches!(ui.saved().as_slice(), [(MarkupKind::Polygon, Geometry::CurvedPolygon { .. })]));
        let key = ui.app.held_tool().unwrap();
        assert_eq!(key.stored(), "draw.polygon");
        assert!(key.fills() && !key.measures() && !key.takes_depth());
        ui.app.undo_step(false);
        assert!(ui.saved().is_empty());
    }

    #[test]
    fn shift_constrains_rectangle_and_ellipse_live_and_on_release() {
        use crate::domain::MarkupKind as Draw;
        for (tool, kind, direction) in [(Draw::Rectangle, MarkupKind::Box, vec2(90., 35.)), (Draw::Ellipse, MarkupKind::Ellipse, vec2(-35., -90.))] {
            let mut ui = Gesture::new(None);
            ui.app.take_up_drawing(tool);
            let start = ui.at(0.45, 0.32);
            let end = start + direction;
            ui.button(start, true, Modifiers::NONE);
            ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(end)]);
            let preview = |ui: &Gesture| {
                let Some(Drag::Markup { markup, .. }) = &ui.app.drag else { panic!("expected a drawing") };
                let [a, b] = markup.points[..] else { panic!("expected two corners") };
                vec2(b[0] - a[0], b[1] - a[1])
            };
            let free = preview(&ui);
            assert!((free.x.abs() - free.y.abs()).abs() > 1.0);
            ui.run(Modifiers::SHIFT, vec![]);
            let locked = preview(&ui);
            assert!((locked.x.abs() - locked.y.abs()).abs() < 0.001);
            assert!(locked.x * free.x > 0.0 && locked.y * free.y > 0.0);
            ui.run(Modifiers::NONE, vec![]);
            assert_eq!(preview(&ui), free);
            ui.button(end, false, Modifiers::SHIFT);
            let saved = ui.saved();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].0, kind);
            let bounds = saved[0].1.bounds().unwrap();
            assert!((bounds.width() - bounds.height()).abs() < 0.001);
            assert!((bounds.width() - f64::from(locked.x.abs())).abs() < 0.001);
        }
    }

    #[test]
    fn area_shift_drag_constrains_the_preview_and_saved_area_without_moving_the_anchor() {
        let mut ui = Gesture::new(Some(MeasureTool::Area));
        let start = ui.at(0.55, 0.35);
        let end = start + vec2(-35., 90.);
        let anchor = ui.pdf(start);
        ui.button(start, true, Modifiers::SHIFT);
        ui.run(Modifiers::SHIFT, vec![egui::Event::PointerMoved(end)]);
        let square = ui.app.placing_preview().unwrap().geometry;
        let bounds = square.bounds().unwrap();
        assert!((bounds.width() - bounds.height()).abs() < 0.001);
        assert!((bounds.height() - (anchor.y - ui.pdf(end).y)).abs() < 0.001);
        assert!(bounds.max.dist(anchor) < 0.001);
        ui.run(Modifiers::NONE, vec![]);
        let free = ui.app.placing_preview().unwrap().geometry.bounds().unwrap();
        assert!(free.min.dist(ui.pdf(end)) < 0.001);
        ui.button(end, false, Modifiers::SHIFT);
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, square)]);
        ui.app.undo_step(false);
        assert!(ui.saved().is_empty());
    }

    #[test]
    fn ordinary_area_drag_still_places_a_straight_rectangle() {
        let mut ui = Gesture::new(Some(MeasureTool::Area));
        let none = Modifiers::NONE;
        let (a, b) = (ui.at(0.25, 0.18), ui.at(0.7, 0.45));
        ui.button(a, true, none);
        ui.run(none, vec![egui::Event::PointerMoved(b)]);
        ui.button(b, false, none);
        let (a, b) = (ui.pdf(a), ui.pdf(b));
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, Geometry::Polygon {
            pts: vec![a, Pt::new(b.x, a.y), b, Pt::new(a.x, b.y)], holes: vec![],
        })]);
    }

    #[test]
    fn area_curves_incoming_and_closing_edges_and_cutout_controls_survive_undo() {
        let mut ui = Gesture::new(Some(MeasureTool::Area));
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let none = Modifiers::NONE;
        let (a, b, c, d) = (ui.at(0.25, 0.18), ui.at(0.7, 0.18), ui.at(0.7, 0.45), ui.at(0.25, 0.45));
        let (outgoing_drag, closing_drag) = (ui.at(0.92, 0.24), ui.at(0.32, 0.05));
        ui.click(a, none);
        ui.button(b, true, ctrl);
        ui.button(outgoing_drag, false, ctrl);
        ui.app.undo_step(false);
        assert!(ui.app.placing.as_ref().unwrap().controls.is_empty());
        ui.app.undo_step(true);
        ui.click(c, none);
        ui.click(d, none);
        // Closing locks onto the first anchor even if the press is a little off.
        ui.button(a + vec2(1.0, 0.0), true, ctrl);
        ui.run(ctrl, vec![egui::Event::PointerMoved(closing_drag)]);
        let outer = vec![ui.pdf(a), ui.pdf(b), ui.pdf(c), ui.pdf(d)];
        let controls = vec![Some(ui.control(b, outgoing_drag)), None, None, Some(ui.control(a, closing_drag))];
        let before = Geometry::CurvedPolygon { pts: outer.clone(), controls: controls.clone(), holes: vec![], hole_controls: vec![] };
        assert_eq!(ui.app.placing_preview().unwrap().geometry, before);
        assert!(ui.saved().is_empty());
        ui.button(closing_drag, false, ctrl);
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, before.clone())]);

        let mut styled = MeasureMarkup::new(0, MarkupKind::Area, before.clone());
        super::super::tools::ToolSettings::new(super::super::tools::ToolKey::Measure(MeasureTool::Area)).apply(&mut styled);
        assert!(styled.style.fill.is_some());

        ui.app.set_measure_tool(Some(MeasureTool::Cutout));
        let (e, f, g, drag) = (ui.at(0.34, 0.25), ui.at(0.54, 0.25), ui.at(0.44, 0.36), ui.at(0.34, 0.17));
        ui.click(e, none);
        ui.click(f, none);
        ui.click(g, none);
        ui.button(e, true, ctrl);
        ui.button(drag, false, ctrl);
        let after = Geometry::CurvedPolygon {
            pts: outer, controls,
            holes: vec![vec![ui.pdf(e), ui.pdf(f), ui.pdf(g)]],
            hole_controls: vec![vec![None, None, Some(ui.control(e, drag))]],
        };
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, after.clone())]);
        let (flat_outer, flat_holes) = after.flattened_polygon().unwrap();
        assert!(flat_outer.len() > 4 && flat_holes[0].len() > 3);
        assert_ne!(flat_outer.first(), flat_outer.last());
        assert_ne!(flat_holes[0].first(), flat_holes[0].last());
        ui.app.undo_step(false);
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, before)]);
        ui.app.undo_step(true);
        assert_eq!(ui.saved(), vec![(MarkupKind::Area, after)]);
    }

    #[test]
    fn two_anchor_area_accepts_a_d_or_lens_but_not_a_straight_foldback() {
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let none = Modifiers::NONE;
        for (outgoing, closing) in [(false, true), (true, false), (true, true)] {
            let mut ui = Gesture::new(Some(MeasureTool::Area));
            let (a, b, outgoing_drag, closing_drag) = (ui.at(0.25, 0.24), ui.at(0.7, 0.24), ui.at(0.92, 0.36), ui.at(0.02, 0.08));
            ui.click(a, none);
            if outgoing {
                ui.button(b, true, ctrl);
                ui.button(outgoing_drag, false, ctrl);
            } else {
                ui.click(b, none);
                ui.key(Key::Enter, none);
                assert!(ui.saved().is_empty());
                ui.click(a, none);
                assert!(ui.saved().is_empty());
                assert_eq!(ui.app.placing.as_ref().unwrap().points.len(), 2, "no duplicate anchor on a rejected close");
            }
            if closing {
                ui.button(a, true, ctrl);
                ui.button(closing_drag, false, ctrl);
            } else {
                ui.key(Key::Enter, none);
            }
            let expected = Geometry::CurvedPolygon {
                pts: vec![ui.pdf(a), ui.pdf(b)],
                controls: vec![outgoing.then(|| ui.control(b, outgoing_drag)), closing.then(|| ui.control(a, closing_drag))],
                holes: vec![], hole_controls: vec![],
            };
            assert_eq!(ui.saved(), vec![(MarkupKind::Area, expected.clone())]);
            assert!(quantities(&MeasureMarkup::new(0, MarkupKind::Area, expected), None).is_ok());
        }
    }

    #[test]
    fn cutout_promotes_an_existing_polygon_only_when_a_hole_is_curved() {
        let ring = |n| vec![Pt::new(n, n), Pt::new(n + 1.0, n), Pt::new(n, n + 1.0)];
        let mut polygon = Geometry::Polygon { pts: ring(0.0), holes: vec![] };
        push_cutout(&mut polygon, Geometry::Polygon { pts: ring(1.0), holes: vec![] });
        assert!(matches!(polygon, Geometry::Polygon { .. }));
        let control = Some(Pt::new(2.4, 2.3));
        push_cutout(&mut polygon, Geometry::polygon_with_controls(ring(2.0), vec![control], vec![], vec![]));
        push_cutout(&mut polygon, Geometry::Polygon { pts: ring(3.0), holes: vec![] });
        assert_eq!(polygon, Geometry::CurvedPolygon {
            pts: ring(0.0), controls: vec![None; 3], holes: vec![ring(1.0), ring(2.0), ring(3.0)],
            hole_controls: vec![vec![None; 3], vec![control, None, None], vec![None; 3]],
        });
    }

    #[test]
    fn draw_arrow_and_pen_can_curve_without_changing_ordinary_drags() {
        use crate::domain::MarkupKind as Draw;
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        for (tool, kind) in [(Draw::Arrow, MarkupKind::Arrow), (Draw::Pen, MarkupKind::Pen)] {
            let mut ui = Gesture::new(None);
            ui.app.take_up_drawing(tool);
            let (a, b, c, d) = (ui.at(0.2, 0.15), ui.at(0.7, 0.15), ui.at(0.5, 0.3), ui.at(0.65, 0.4));
            ui.click(a, Modifiers::NONE);
            ui.button(b, true, ctrl);
            ui.run(ctrl, vec![egui::Event::PointerMoved(c)]);
            let control = ui.control(b, c);
            let expected = Geometry::CurvedPath { anchors: vec![ui.pdf(a), ui.pdf(b)], controls: vec![Some(control)] };
            assert_eq!(ui.app.placing_preview().unwrap().geometry, expected);
            if kind == MarkupKind::Arrow {
                assert_eq!(arrow_tip(&expected), Some((control, ui.pdf(b))));
            }
            let at = |p: Pt| pos2(2.0 * p.x as f32, p.y as f32);
            assert_eq!(label_spot(&expected, &[], &[], &at), expected.path_label_anchor().map(at));
            ui.button(c, false, ctrl);
            assert_eq!(ui.saved(), vec![(kind, expected)]);
            ui.button(a, true, Modifiers::NONE);
            ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(c)]);
            ui.button(d, false, Modifiers::NONE);
            let saved = ui.saved();
            assert_eq!(saved.len(), 2);
            assert!(saved.iter().any(|(k, g)| *k == kind && match (kind, g) {
                (MarkupKind::Arrow, Geometry::Line { a: start, b: end }) => *start == ui.pdf(a) && *end == ui.pdf(d),
                (MarkupKind::Pen, Geometry::Ink { strokes }) => strokes[0].len() >= 3,
                _ => false,
            }), "{saved:?}");
        }
    }

    #[test]
    fn ctrl_drag_without_a_draw_anchor_leaves_arrow_and_radius_straight() {
        let mut ui = Gesture::new(None);
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let (a, b, c) = (ui.at(0.2, 0.15), ui.at(0.7, 0.15), ui.at(0.5, 0.3));
        ui.app.take_up_drawing(crate::domain::MarkupKind::Arrow);
        ui.button(a, true, ctrl);
        ui.run(ctrl, vec![egui::Event::PointerMoved(c)]);
        ui.button(c, false, ctrl);
        let arrow = (MarkupKind::Arrow, Geometry::Line { a: ui.pdf(a), b: ui.pdf(c) });
        assert_eq!(ui.saved(), vec![arrow.clone()]);
        ui.app.set_measure_tool(Some(MeasureTool::Radius));
        ui.click(a, ctrl);
        ui.button(b, true, ctrl);
        ui.button(c, false, ctrl);
        let radius = (MarkupKind::Radius, Geometry::Line { a: ui.pdf(a), b: ui.pdf(b) });
        let saved = ui.saved();
        assert!(saved.len() == 2 && saved.contains(&arrow) && saved.contains(&radius), "{saved:?}");
    }

    #[test]
    fn a_length_is_drawn_through_both_its_ends() {
        let line = Geometry::Line { a: Pt::new(10.0, 20.0), b: Pt::new(30.0, 40.0) };
        assert_eq!(outline_of(&line), vec![Pt::new(10.0, 20.0), Pt::new(30.0, 40.0)]);
        let drawn = drawn_bounds(&[pos2(10.0, 20.0), pos2(30.0, 40.0)], false);
        assert!(drawn.is_positive() && drawn.width() >= 20.0, "a length shows as a line: {drawn:?}");
    }

    #[test]
    fn a_radius_and_a_diameter_show_the_circle_they_measure() {
        let on_rim = |ring: &[Pt], centre: Pt, r: f64| {
            ring.len() > 16 && ring.first() == ring.last() && ring.iter().all(|p| (p.dist(centre) - r).abs() < 1e-6)
        };
        // A radius is drawn from the middle out, so its circle is around the
        // first point and passes through the second.
        let radius = geometry_of(MarkupKind::Radius, &[(100.0, 100.0), (100.0, 180.0)]);
        assert_eq!(radius, Geometry::Line { a: Pt::new(100.0, 100.0), b: Pt::new(100.0, 180.0) });
        let ring = implied_circle(MarkupKind::Radius, &radius).expect("a radius has a circle");
        assert!(on_rim(&ring, Pt::new(100.0, 100.0), 80.0), "around the middle clicked first");
        // A diameter is drawn right across, so its circle is around the middle
        // of the line and half as wide.
        let across = geometry_of(MarkupKind::Diameter, &[(100.0, 100.0), (100.0, 180.0)]);
        let ring = implied_circle(MarkupKind::Diameter, &across).expect("a diameter has a circle");
        assert!(on_rim(&ring, Pt::new(100.0, 140.0), 40.0), "around the middle of the line across");
        // Nothing to draw before the circle has any size, or for other kinds.
        assert_eq!(implied_circle(MarkupKind::Radius, &geometry_of(MarkupKind::Radius, &[(5.0, 5.0)])), None);
        assert_eq!(implied_circle(MarkupKind::Length, &across), None);
    }

    #[test]
    fn each_kind_knows_what_it_is_made_of() {
        // A count starts measuring at its first mark; an angle needs all
        // three points before there is an angle to show.
        assert_eq!((least_points(MarkupKind::Count), finished_at(MarkupKind::Count)), (1, None));
        assert_eq!((least_points(MarkupKind::Angle), finished_at(MarkupKind::Angle)), (3, Some(3)));
        assert_eq!(finished_at(MarkupKind::Radius), Some(2));
        // A run and an area are finished by hand, however many points they have.
        assert_eq!(finished_at(MarkupKind::Polylength), None);
        assert_eq!(finished_at(MarkupKind::Area), None);
        // A count is a mark at each place, not a path through them.
        let marks = geometry_of(MarkupKind::Count, &[(1.0, 2.0), (3.0, 4.0)]);
        assert!(matches!(&marks, Geometry::Points { pts } if pts.len() == 2), "{marks:?}");
        // A radius runs from the middle out.
        assert_eq!(geometry_of(MarkupKind::Radius, &[(0.0, 0.0), (3.0, 4.0)]), Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(3.0, 4.0) });
    }
}

#[cfg(test)]
mod hatch_tests {
    use super::*;

    fn square(min: f32, max: f32) -> Vec<Pos2> {
        vec![pos2(min, min), pos2(max, min), pos2(max, max), pos2(min, max)]
    }

    fn within(rings: &[Vec<Pos2>]) -> Rect {
        bounds_of(rings).unwrap()
    }

    /// Every ruling stays inside the shape.
    #[test]
    fn a_hatch_is_clipped_to_the_shape() {
        let rings = vec![square(0.0, 100.0)];
        let lines = hatch(&rings, within(&rings), FillPattern::Horizontal, 10.0);
        assert!(!lines.is_empty());
        for [a, b] in lines {
            for p in [a, b] {
                assert!(p.x >= -0.5 && p.x <= 100.5 && p.y >= -0.5 && p.y <= 100.5, "{p:?} is outside the shape");
            }
        }
    }

    /// A cutout is a hole in the hatch as it is a hole in the fill: a ruling
    /// across the middle is broken into the two pieces either side of it.
    #[test]
    fn a_hatch_stops_at_a_cutout() {
        let rings = vec![square(0.0, 100.0), square(40.0, 60.0)];
        let lines = hatch(&rings, within(&rings), FillPattern::Horizontal, 10.0);
        // The ruling through the hole's height is in two pieces; one clear of
        // it is in one.
        let through = lines.iter().filter(|[a, _]| (a.y - 50.0).abs() < 5.0).count();
        let clear = lines.iter().filter(|[a, _]| (a.y - 10.0).abs() < 5.0).count();
        assert_eq!(clear, 1, "a ruling clear of the hole crosses the shape once");
        assert_eq!(through, 2, "a ruling through the hole is broken either side of it");
    }

    /// Cross hatch rules both ways, so it draws about twice what one way does.
    #[test]
    fn cross_hatch_rules_both_ways() {
        let rings = vec![square(0.0, 100.0)];
        let one = hatch(&rings, within(&rings), FillPattern::Diagonal, 10.0).len();
        let both = hatch(&rings, within(&rings), FillPattern::Cross, 10.0).len();
        assert!(both >= one * 2 - 2 && both <= one * 2 + 2, "{both} against {one}");
    }

    /// The work is bounded by the spacing on screen, not by the size of the
    /// shape on the page: a shape ten times the size at ten times the zoom
    /// costs the same.
    #[test]
    fn a_hatch_costs_the_same_however_far_it_is_zoomed() {
        let small = vec![square(0.0, 100.0)];
        let large = vec![square(0.0, 1000.0)];
        let close = hatch(&small, within(&small), FillPattern::Diagonal, 10.0).len();
        let far = hatch(&large, within(&large), FillPattern::Diagonal, 100.0).len();
        assert_eq!(close, far);
    }

    /// Nothing is ruled across a solid fill.
    #[test]
    fn a_solid_fill_is_not_ruled() {
        let rings = vec![square(0.0, 100.0)];
        assert!(hatch(&rings, within(&rings), FillPattern::Solid, 10.0).is_empty());
    }
}
