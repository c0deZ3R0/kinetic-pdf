//! Measurement placement and rendering, shared with assistant markup proposals.
//! PATH: src/app/measure.rs
//! CONSUMED BY: the viewer and app/control/experiment.
//!
//! Each is placed by clicking, snapping to the drawing as it goes (see
//! `scale.rs` and the model's `snap`), and shows what it measures while it's
//! being drawn, so the number is there before the shape is finished. A
//! measurement is a markup in the session like any other change: it undoes,
//! counts as unsaved work, and is written as a standard measurement
//! annotation.

use markup_model::markup::{FillPattern, Geometry, LabelFont, MarkupKind};
use markup_model::{quantities, Hit, MarkupId, Pt, Quantities, Scale};

use super::*;
use crate::domain::MeasureMarkup;

/// Screen points from a measurement that still pick it.
pub(super) const PICK_SLACK: f32 = 4.0;

/// The page a measurement is being placed on, its kind, and the points
/// placed so far with the pointer's as the last.
pub(super) type Preview = (usize, MarkupKind, Vec<(f32, f32)>);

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
    /// Points taken back, newest last, to put down again.
    pub(super) undone: Vec<(f32, f32)>,
}

impl Placing {
    fn new(kind: MarkupKind, page: usize, at: (f32, f32)) -> Placing {
        Placing { kind, page, points: vec![at], undone: Vec::new() }
    }

    fn place(&mut self, at: (f32, f32)) {
        self.points.push(at);
        // A new point is a new course; what was taken back can't come back.
        self.undone.clear();
    }

    /// Takes the last point back. `false` if there was none.
    fn take_back(&mut self) -> bool {
        match self.points.pop() {
            Some(point) => {
                self.undone.push(point);
                true
            }
            None => false,
        }
    }

    /// Puts back the last point taken back. `false` if there was none.
    fn put_back(&mut self) -> bool {
        match self.undone.pop() {
            Some(point) => {
                self.points.push(point);
                true
            }
            None => false,
        }
    }
}

impl MeasureTool {
    /// The kind of measurement a tool makes, if it makes one.
    pub(super) fn kind(self) -> Option<MarkupKind> {
        match self {
            MeasureTool::Length => Some(MarkupKind::Length),
            MeasureTool::Polylength => Some(MarkupKind::Polylength),
            MeasureTool::Area | MeasureTool::Cutout => Some(MarkupKind::Area),
            MeasureTool::Count => Some(MarkupKind::Count),
            MeasureTool::Angle => Some(MarkupKind::Angle),
            MeasureTool::Radius => Some(MarkupKind::Radius),
            MeasureTool::Diameter => Some(MarkupKind::Diameter),
            MeasureTool::Calibrate | MeasureTool::CalibrateVertical | MeasureTool::Verify => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            MeasureTool::Length => "Length",
            MeasureTool::Polylength => "Polylength",
            MeasureTool::Area => "Area",
            MeasureTool::Cutout => "Cutout",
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
            MeasureTool::Cutout => icons::Icon::Cutout,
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
            MeasureTool::Length => "Click each end of what you're measuring. Hold Ctrl to place a point exactly where the pointer is.",
            MeasureTool::Polylength => "Click along the run. Double-click or press Enter to finish it; Ctrl+Z or Backspace takes back a point.",
            MeasureTool::Area => "Click around the area. Double-click, press Enter, or click the first point again to close it; Ctrl+Z takes back a point.",
            MeasureTool::Cutout => "Click around a hole inside an area already measured: its size comes off that area.",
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
        MarkupKind::Area | MarkupKind::Volume => 3,
        MarkupKind::Angle => 3,
        MarkupKind::Count => 1,
        _ => 2,
    }
}

/// Points that finish a measurement of this kind, if a fixed number does.
pub(super) fn finished_at(kind: MarkupKind) -> Option<usize> {
    match kind {
        MarkupKind::Length | MarkupKind::Radius | MarkupKind::Diameter => Some(2),
        MarkupKind::Angle => Some(3),
        _ => None,
    }
}

/// The geometry a kind takes from points placed in user space.
pub(super) fn geometry_of(kind: MarkupKind, points: &[(f32, f32)]) -> Geometry {
    let pts: Vec<Pt> = points.iter().map(|&(x, y)| Pt::new(f64::from(x), f64::from(y))).collect();
    match kind {
        MarkupKind::Length => Geometry::Line { a: pts.first().copied().unwrap_or_default(), b: pts.last().copied().unwrap_or_default() },
        MarkupKind::Area => Geometry::Polygon { pts, holes: Vec::new() },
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

/// What a measurement of `kind` through `points` would measure at `scale`.
fn measured(kind: MarkupKind, points: &[(f32, f32)], page: usize, scale: Option<&Scale>) -> Option<Quantities> {
    let markup = MeasureMarkup::new(page as u32, kind, geometry_of(kind, points));
    quantities(&markup, scale).ok()
}

impl App {
    /// The measurement tools in the tool row.
    pub(super) fn measure_buttons(&mut self, ui: &mut Ui) {
        let tools = [
            MeasureTool::Length,
            MeasureTool::Polylength,
            MeasureTool::Area,
            MeasureTool::Cutout,
            MeasureTool::Count,
            MeasureTool::Angle,
            MeasureTool::Radius,
            MeasureTool::Diameter,
        ];
        for tool in tools {
            let on = self.measure_tool == Some(tool);
            // The name leads the hover text: a drawn measurement is not always
            // obvious from its picture alone.
            let hint = format!("{} — {}", tool.label(), tool.hint());
            if tool_button(ui, tool.icon(), Tone::Secondary, on).on_hover_text(hint).clicked() {
                self.set_measure_tool(if on { None } else { Some(tool) });
            }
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
        self.callout_placing = None;
        self.finish_text_edit();
        if tool.is_some() {
            self.tool = None;
            self.highlighter = false;
            self.put_down_clip();
            self.want_measurements();
        }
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
        // A count is added to as it goes rather than placed and finished, so
        // each mark stands on its own and undoes on its own.
        if kind == MarkupKind::Count {
            self.add_count_mark(page, at);
            return;
        }

        // A click back on the first point closes an area.
        let closing = double
            || self.placing.as_ref().is_some_and(|p| {
                let slack = PICK_SLACK * self.points_per_screen(sheet);
                kind == MarkupKind::Area
                    && p.points.len() >= 3
                    && p.points.first().is_some_and(|&(x, y)| (x - at.0).hypot(y - at.1) <= slack)
            });
        let slack = PICK_SLACK * self.points_per_screen(sheet);
        // Pressing again where the last point went finishes the shape: that is
        // what a double click is, and the second press mustn't leave a point on
        // top of a point.
        let repeat = self.placing.as_ref().is_some_and(|p| {
            p.page == page && p.points.last().is_some_and(|&(x, y)| (x - at.0).hypot(y - at.1) <= slack)
        });
        let closing = closing || (repeat && kind != MarkupKind::Length);
        match self.placing.as_mut() {
            Some(placing) if placing.page == page => {
                if !closing && !repeat {
                    placing.place(at);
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
        let Some(placing) = self.placing.take() else { return };
        if placing.points.len() < least_points(placing.kind) {
            return;
        }
        if self.measure_tool == Some(MeasureTool::Cutout) {
            self.cut_out(&placing);
            return;
        }
        let author = self.author_name();
        // Everything about how it looks and what it is called comes from the
        // tool that drew it, so a tool set up once draws the same thing every
        // time. See `tools.rs`.
        let settings = self.held_tool().map(|key| self.tools.settings(key));
        let now = chrono::Utc::now().timestamp_millis();
        let Some(doc) = self.doc.as_mut() else { return };
        let mut markup = MeasureMarkup::new(placing.page as u32, placing.kind, geometry_of(placing.kind, &placing.points));
        let preset_layer = settings.as_ref().map(|s| s.defaults.layer.clone()).unwrap_or_default();
        let preset_colour = settings.as_ref().and_then(|s| s.defaults.layer_colour);
        if let Some(settings) = settings {
            settings.apply(&mut markup);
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
    fn cut_out(&mut self, placing: &Placing) {
        let ring: Vec<Pt> = placing.points.iter().map(|&(x, y)| Pt::new(f64::from(x), f64::from(y))).collect();
        let Some(first) = ring.first().copied() else { return };
        let page = placing.page as u32;
        let Some(doc) = self.doc.as_mut() else { return };
        let smallest = doc
            .session
            .measures()
            .iter()
            // An area given a depth is a volume, and still takes cutouts.
            .filter(|(m, _)| m.page == page && matches!(m.kind, MarkupKind::Area | MarkupKind::Volume))
            .filter(|(m, _)| matches!(&m.geometry, Geometry::Polygon { pts, .. } if markup_model::geom::point_in_ring(first, pts)))
            .min_by(|a, b| {
                let size = |m: &MeasureMarkup| m.geometry.bounds().map_or(f64::MAX, |bounds| bounds.area());
                size(a.0).total_cmp(&size(b.0))
            })
            .map(|(m, _)| m.clone());
        let Some(mut area) = smallest else {
            self.toast("A cutout goes inside an area: draw the area first.".to_owned());
            return;
        };
        if let Geometry::Polygon { holes, .. } = &mut area.geometry {
            holes.push(ring);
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
        let anything = self.measure_tool.is_some() || self.placing.is_some() || self.active_measure.is_some() || self.active.is_some() || self.pins.selected.is_some() || self.pins.placing;
        // A note's popup answers Esc and Delete itself, about its own note.
        if !anything || self.doc.is_none() || self.popup.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let (escape, enter, back, delete) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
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
        let kind = self.doc.as_ref().and_then(|d| d.session.measures().get(id)).map(|m| m.kind);
        // A frame or an oval drawn on the page is a box too, its corners resizing
        // it freely, and a pen stroke has no points to drag or add.
        if matches!(kind, Some(MarkupKind::Clip | MarkupKind::Text | MarkupKind::Box | MarkupKind::Ellipse | MarkupKind::Pen)) {
            match hit {
                Hit::Vertex { index, .. } if matches!(kind, Some(MarkupKind::Text | MarkupKind::Box | MarkupKind::Ellipse)) => self.drag = Some(Drag::TextCorner { id, corner: index, sheet }),
                Hit::Vertex { index, .. } if kind == Some(MarkupKind::Clip) => self.drag = Some(Drag::ClipCorner { id, corner: index, sheet }),
                _ => {
                    if let Some(from) = self.pdf_point(sheet, pos) {
                        self.drag = Some(Drag::MovePicked { sheet, from });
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
                    self.drag = Some(Drag::MovePicked { sheet, from });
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

    /// The measurement being placed, with the pointer as its next point: the
    /// page, its kind, and the points, worked out before the pages are drawn
    /// so the drawing itself needs nothing of the app.
    pub(super) fn placing_preview(&self) -> Option<Preview> {
        if let Some(Drag::AreaRectangle { sheet, start, end }) = self.drag {
            let page = self.doc.as_ref()?.sheet_page(sheet)?;
            let points = rectangle_points(start, end)?;
            return Some((page, MarkupKind::Area, points));
        }
        let placing = self.placing.as_ref()?;
        let mut points = placing.points.clone();
        // What is being placed belongs to a page; the pointer is over a sheet
        // showing it.
        let sheet = self.doc.as_ref().and_then(|doc| doc.first_sheet_showing(placing.page));
        if let Some(next) = sheet.and_then(|sheet| self.pointer_on_page(sheet)) {
            points.push(next);
        }
        Some((placing.page, placing.kind, points))
    }

    /// Where the pointer is on sheet `sheet`, snapped, while placing.
    fn pointer_on_page(&self, sheet: usize) -> Option<(f32, f32)> {
        let pos = self.ctx.pointer_latest_pos()?;
        let rect = self.page_rects.get(&sheet)?;
        if !rect.contains(pos) {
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
    pub(super) width: f32,
    pub(super) dash: &'a [f64],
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
        let colour = to_color32(markup.style.stroke).gamma_multiply(markup.style.opacity);
        let stroke = Stroke::new((markup.style.width as f32 * per_point).max(1.0), colour);
        let dash = &markup.style.dash;
        let patterned = line_style::is_dashed(dash, per_point);
        let points: Vec<Pos2> = outline_for(markup).iter().map(|&p| at(p)).collect();
        // An area's triangles come from the session, worked out when it last
        // changed rather than every frame.
        let triangles: Vec<[Pos2; 3]> =
            measured.triangles.iter().map(|t| [at(t[0]), at(t[1]), at(t[2])]).collect();
        let closed = matches!(markup.geometry, Geometry::Polygon { .. });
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
            Geometry::Points { .. } => paint_marks(painter, &points, stroke, dash, per_point),
            // A pen stroke: each of its strokes an open path of its own.
            Geometry::Ink { strokes } => {
                for one in strokes {
                    let one: Vec<Pos2> = one.iter().map(|&p| at(p)).collect();
                    paint_shape(painter, &one, &[], false, None, if patterned { Stroke::NONE } else { stroke });
                    if patterned { line_style::paint_dashed(painter, &one, false, stroke, dash, per_point); }
                }
            }
            _ => {
                paint_shape(painter, &points, &triangles, closed, fill, if patterned { Stroke::NONE } else { stroke });
                if patterned { line_style::paint_dashed(painter, &points, closed, stroke, dash, per_point); }
            }
        }
        // An arrow's head: two strokes back from the tip, drawn solid.
        if let (MarkupKind::Arrow, Geometry::Line { a, b }) = (markup.kind, &markup.geometry) {
            let [left, right] = markup_model::geom::arrow_head(*a, *b, markup.style.width);
            painter.add(Shape::line(vec![at(left), at(*b), at(right)], stroke));
        }
        // Ruled inside the outline and outside any cutout, the way the file's
        // own pattern is.
        if let (true, Some(fill)) = (closed, fill.filter(|f| f.pattern.is_ruled())) {
            let mut rings = vec![points.clone()];
            if let Geometry::Polygon { holes, .. } = &markup.geometry {
                rings.extend(holes.iter().map(|hole| hole.iter().map(|&p| at(p)).collect()));
            }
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
        if let Geometry::Polygon { holes, .. } = &markup.geometry {
            for hole in holes {
                let ring: Vec<Pos2> = hole.iter().map(|&p| at(p)).collect();
                if !line_style::paint_dashed(painter, &ring, true, stroke, dash, per_point) {
                    paint_joined(painter, &ring, true, stroke);
                }
            }
        }
        // A frame or an oval offers its four corners and nothing between them; a
        // pen stroke has no points to offer, so is outlined like what is picked
        // out along with it.
        let drawn_box = matches!(markup.kind, MarkupKind::Box | MarkupKind::Ellipse);
        if how.active == Some(markup.id) && drawn_box {
            if let Geometry::Polygon { pts, .. } = &markup.geometry {
                for corner in pts {
                    painter.rect_filled(Rect::from_center_size(at(*corner), vec2(8.0, 8.0)), CornerRadius::same(1), ACCENT);
                }
            }
        } else if how.active == Some(markup.id) && markup.kind != MarkupKind::Pen {
            paint_handles(painter, &markup.geometry, how.active_vertex, matches!(markup.geometry, Geometry::Polygon { .. }), &at);
        } else if how.active == Some(markup.id) || how.picked.contains(&markup.id) {
            // Picked out with it: outlined as a drawn markup is. Only the one
            // the page has picked out offers its corners to drag.
            let area = Rect::from_points(&points).expand(PICK_SLACK);
            painter.rect_stroke(area, CornerRadius::same(2), Stroke::new(1.5, ACCENT), StrokeKind::Outside);
        }
        let text = match &measured.result {
            Ok(q) => q.text(markup.kind, &units, precision),
            Err(e) => Some(e.to_string()),
        };
        if let (Some(text), Some(middle)) = (text, label_spot(&markup.geometry, &points, &at)) {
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
    let Some((on, kind, points)) = how.placing.filter(|(on, ..)| *on == page) else { return };
    // Drawn from the shape the points would make, so a circle shows as a
    // circle while it is being placed rather than as the line across it.
    let geometry = geometry_of(*kind, points);
    let screen: Vec<Pos2> = outline_of(&geometry).iter().map(|&p| at(p)).collect();
    let placed: Vec<Pos2> = points.iter().map(|&(x, y)| at(Pt::new(f64::from(x), f64::from(y)))).collect();
    let colour = to_color32(how.colour);
    let stroke = Stroke::new((how.width * per_point).max(1.0), colour);
    // The one being placed changes every frame anyway, so its triangles are
    // worked out here.
    let placing_triangles: Vec<[Pos2; 3]> = if *kind == MarkupKind::Area && !how.cutting_out {
        let ring: Vec<Pt> = screen.iter().map(|p| Pt::new(f64::from(p.x), f64::from(p.y))).collect();
        markup_model::geom::triangulate(&ring).into_iter().map(|t| [pos2(t[0].x as f32, t[0].y as f32), pos2(t[1].x as f32, t[1].y as f32), pos2(t[2].x as f32, t[2].y as f32)]).collect()
    } else {
        Vec::new()
    };
    match *kind {
        MarkupKind::Count => paint_marks(painter, &placed, stroke, how.dash, per_point),
        _ => {
            let closed = *kind == MarkupKind::Area;
            let patterned = line_style::is_dashed(how.dash, per_point);
            paint_shape(painter, &screen, &placing_triangles, closed, how.fill, if patterned { Stroke::NONE } else { stroke });
            if patterned { line_style::paint_dashed(painter, &screen, closed, stroke, how.dash, per_point); }
            // Ruled while it is being placed as well as once it is down: an
            // area drawn with a hatch should look hatched as it is drawn.
            if let (MarkupKind::Area, Some(fill)) = (*kind, how.fill.filter(|f| f.pattern.is_ruled())) {
                if !placing_triangles.is_empty() {
                    paint_pattern(painter, std::slice::from_ref(&screen), fill, per_point);
                }
            }
        }
    }
    if *kind == MarkupKind::Angle {
        paint_arc(painter, &placed, stroke, how.dash, per_point);
    }
    // The circle grows with the line as it is drawn, so its size is there
    // before the second click.
    if let Some(circle) = implied_circle(*kind, &geometry) {
        let circle: Vec<_> = circle.iter().map(|&p| at(p)).collect();
        if !line_style::paint_dashed(painter, &circle, false, stroke, how.dash, per_point) {
            painter.add(Shape::line(circle, stroke));
        }
    }
    for point in &placed {
        painter.circle_filled(*point, 3.0, colour);
    }
    if points.len() >= least_points(*kind) {
        if let Some(q) = measured(*kind, points, *on, scale) {
            if let (Some(text), Some(middle)) = (q.text(*kind, &units, precision), label_spot(&geometry, &screen, &at)) {
                paint_label(painter, middle, &text, how.label, per_point);
            }
        }
    }
}


/// Where a measurement's number is written: in the middle of what a count or
/// a circle covers, and otherwise along or inside the shape itself.
fn label_spot(geometry: &Geometry, points: &[Pos2], at: &impl Fn(Pt) -> Pos2) -> Option<Pos2> {
    match geometry {
        Geometry::Points { .. } | Geometry::Ellipse { .. } => geometry.bounds().map(|b| at(b.center())),
        Geometry::Polygon { .. } => label_at(points, true),
        _ => label_at(points, false),
    }
}

/// A cross at each place counted, so a mark shows where it was put without
/// covering what it marks.
fn paint_marks(painter: &egui::Painter, points: &[Pos2], stroke: Stroke, dash: &[f64], scale: f32) {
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

/// Where a shape's label goes: half way along a line, and inside an area
/// rather than at the average of its corners, which for a shape with a notch
/// in it can fall outside the shape altogether.
fn label_at(points: &[Pos2], area: bool) -> Option<Pos2> {
    match points {
        [] => None,
        [one] => Some(*one),
        many if area => {
            // The middle of its largest triangle is always within it.
            let ring: Vec<Pt> = many.iter().map(|p| Pt::new(f64::from(p.x), f64::from(p.y))).collect();
            let biggest = markup_model::geom::triangulate(&ring).into_iter().max_by(|a, b| {
                markup_model::geom::signed_area(a).abs().total_cmp(&markup_model::geom::signed_area(b).abs())
            });
            match biggest {
                Some(t) => Some(pos2(
                    ((t[0].x + t[1].x + t[2].x) / 3.0) as f32,
                    ((t[0].y + t[1].y + t[2].y) / 3.0) as f32,
                )),
                None => Some(many[0]),
            }
        }
        many => {
            // Half way along, by length, so a long run labels where the eye
            // follows it rather than where its corners happen to average.
            let total: f32 = many.windows(2).map(|w| w[0].distance(w[1])).sum();
            let mut left = total / 2.0;
            for w in many.windows(2) {
                let step = w[0].distance(w[1]);
                if left <= step || step == 0.0 {
                    return Some(w[0] + (w[1] - w[0]) * if step > 0.0 { left / step } else { 0.0 });
                }
                left -= step;
            }
            many.last().copied()
        }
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
    // The same cell the file's pattern repeats, in points on the page, so the
    // hatch here is the hatch there. Kept above a few pixels whatever the
    // zoom: below that it reads as a tint rather than a hatch, and the work
    // grows with no one able to see it.
    let spacing = (fill.cell as f32 * per_point).max(3.0);
    let stroke = Stroke::new(1.0, colour);
    if fill.pattern == FillPattern::Dots {
        for [from, to] in hatch(rings, within, FillPattern::Dots, spacing) {
            let run = (to - from).length();
            let steps = (run / spacing).floor() as i32;
            for step in 0..=steps {
                painter.circle_filled(from + (to - from).normalized() * (step as f32 * spacing), 1.1, colour);
            }
        }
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
        Geometry::Line { a, b } => vec![*a, *b],
        Geometry::Polyline { pts } | Geometry::Points { pts } | Geometry::Polygon { pts, .. } => pts.clone(),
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
        let edges = match (joined, closed && ring.len() > 2) {
            (false, _) => 0,
            (true, true) => ring.len(),
            (true, false) => ring.len().saturating_sub(1),
        };
        for i in 0..edges {
            let middle = at(ring[i]).lerp(at(ring[(i + 1) % ring.len()]), 0.5);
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
        placing.place((20.0, 10.0));
        placing.place((20.0, 20.0));
        assert!(placing.take_back() && placing.take_back());
        assert_eq!(placing.points, [(10.0, 10.0)]);
        assert!(placing.put_back());
        assert_eq!(placing.points, [(10.0, 10.0), (20.0, 10.0)]);
        // Placing another point is a new course: what was taken back is gone.
        placing.place((30.0, 30.0));
        assert!(!placing.put_back());
        // Taking back every point leaves the tool in hand, with nothing drawn.
        assert!(placing.take_back() && placing.take_back() && placing.take_back());
        assert!(placing.points.is_empty() && !placing.take_back());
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
