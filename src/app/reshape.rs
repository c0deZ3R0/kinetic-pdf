//! Turning and stretching what's picked out, as a drawing program does: a
//! frame round it with handles to stretch it by, which a click on it again
//! swaps for handles to turn it by, and back. A single count gets the frame
//! only when all its items are explicitly selected.
//!
//! A single editable group has one frame in its saved PDF-space orientation;
//! the sheet transform puts it on screen. Mixed selections containing a
//! group can move but have no reshape handles. Gestures map the starting
//! geometry and save a group turn's shared angle in the same merged undo step.
//! An intervening document edit ends the gesture before its snapshot goes stale.
//!
//! Shift stretches about the middle; Ctrl keeps the proportions or snaps a
//! turn to 15 degrees. Highlights and legacy drawings saved into the file
//! stay as they are.
//!
//! PATH: src/app/reshape.rs
//! CONSUMED BY: Select tool hit testing, drag dispatch and overlay painting.

use std::f32::consts::FRAC_PI_2;

use markup_model::markup::{Geometry, MarkupKind as MeasureKind};
use markup_model::{box_mapped, Affine, Frame, Pt};

use super::*;
use crate::domain::MeasureMarkup;

/// How far out from the frame a handle sits, in screen points.
const OUT: f32 = 12.0;
/// How near a handle the pointer has to be to take hold of it.
const REACH: f32 = 9.0;
/// Turning with Ctrl goes in steps this big.
const TURN_STEP: f64 = std::f64::consts::PI / 12.0;

/// Which handles show, and what a click does to them.
#[derive(Default)]
pub(super) struct Reshaping {
    /// What was picked out when its handles were swapped for turning ones:
    /// picking anything else brings the stretching ones back.
    turning: Option<Vec<RowId>>,
    /// The press going on landed on something already picked out, so if it
    /// comes to a click, the click swaps the handles.
    pub(super) pressed_picked: bool,
}

/// A handle on the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handle {
    /// A corner: 0 bottom left, round anticlockwise, as a frame's corners go.
    Corner(u8),
    /// The middle of a side: 0 the bottom, round anticlockwise.
    Side(u8),
}

impl Handle {
    const ALL: [Handle; 8] = [Handle::Corner(0), Handle::Side(0), Handle::Corner(1), Handle::Side(1), Handle::Corner(2), Handle::Side(2), Handle::Corner(3), Handle::Side(3)];

    /// Where it is on the frame, 0 to 1 across and up.
    fn at(self) -> (f64, f64) {
        match self {
            Handle::Corner(0) => (0.0, 0.0),
            Handle::Corner(1) => (1.0, 0.0),
            Handle::Corner(2) => (1.0, 1.0),
            Handle::Corner(_) => (0.0, 1.0),
            Handle::Side(0) => (0.5, 0.0),
            Handle::Side(1) => (1.0, 0.5),
            Handle::Side(2) => (0.5, 1.0),
            Handle::Side(_) => (0.0, 0.5),
        }
    }
}

/// What's picked out on one page that can be turned and stretched, and the
/// frame round it, in user space.
#[derive(Clone)]
pub(super) struct Selection {
    pub(super) page: usize,
    pub(super) frame: Frame,
    rows: Vec<RowId>,
    group_angle: Option<f64>,
    pub(super) turning: bool,
}

impl Selection {
    pub(super) fn group_row(&self) -> Option<RowId> {
        self.group_angle.and(self.rows.first().copied())
    }

    /// The outer group frame is a move target, including gaps between its
    /// members. Use a little hit slack for a collapsed side (e.g. a line).
    pub(super) fn group_body_at(&self, (x, y): (f32, f32), slack: f32) -> Option<RowId> {
        let row = self.group_row()?;
        let (u, v) = self.frame.to_box(Pt::new(f64::from(x), f64::from(y)));
        let contains = |value: f64, span| {
            let margin = if span <= 0.5 { f64::from(slack) } else { 0.0 };
            (-margin..=span + margin).contains(&value)
        };
        (contains(u, self.frame.width) && contains(v, self.frame.height)).then_some(row)
    }

    /// Whether it's more than a line along one of the frame's sides: a frame
    /// with no width, or no height, has nothing to stretch that way.
    fn stretches(&self) -> (bool, bool) {
        (self.frame.width > 0.5, self.frame.height > 0.5)
    }

    fn shows(&self, handle: Handle) -> bool {
        let (across, up) = self.stretches();
        match handle {
            // Turning goes by the corners alone.
            Handle::Side(_) if self.turning => false,
            Handle::Side(0 | 2) => up,
            Handle::Side(_) => across,
            Handle::Corner(_) => across || up,
        }
    }
}

/// A handle being dragged: the frame, and everything as it was, when the
/// drag began.
pub(super) struct Reshape {
    pub(super) sheet: usize,
    handle: Handle,
    pub(super) turning: bool,
    /// The pointer while it goes on: the handle's own.
    pub(super) cursor: CursorIcon,
    start: Pt,
    frame: Frame,
    page: usize,
    revision: u64,
    group_angle: Option<f64>,
    was: Vec<Was>,
}

enum Was {
    Measure(Box<MeasureMarkup>),
    Drawing { uid: u64, kind: MarkupKind, points: Vec<[f32; 2]> },
}

impl Reshape {
    /// A layer or group change can arrive while the pointer is down. Never
    /// apply a snapshot to only the still-editable members of a group.
    fn can_continue(&self, doc: &Doc) -> bool {
        if doc.sheet_page(self.sheet) != Some(self.page) { return false; }
        let session = &doc.session;
        // Intervening commands also end Session's merge run. Cancel rather
        // than overwrite their changes or start a second reshape undo step.
        if !session.can_edit() || session.revision() != self.revision { return false; }
        if self.group_angle.is_some() {
            let Some(Was::Measure(first)) = self.was.first() else { return false };
            if session.group_members(first.id).len() != self.was.len() { return false; }
        }
        self.was.iter().all(|was| match was {
            Was::Measure(before) => session.measures().get(before.id).is_some_and(|m| {
                m.page as usize == self.page && m.group_id == before.group_id && session.layers().is_editable(m)
            }),
            Was::Drawing { uid, .. } => session.markup(*uid).is_some_and(|e| e.markup.page == self.page && e.markup.key.is_none()),
        })
    }
}

/// Keep wraparound out of the saved orientation and pointer delta.
fn wrap_angle(angle: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    (angle + PI).rem_euclid(TAU) - PI
}

/// Project the actual ellipse onto each frame axis, rather than taking the
/// two opposite corners used to store it (which can collapse on an axis).
fn group_extent(m: &MeasureMarkup, axis: Pt) -> Option<(f64, f64)> {
    let mut extent = None;
    let mut include = |p: f64| {
        extent = Some(extent.map_or((p, p), |(min, max): (f64, f64)| (min.min(p), max.max(p))));
    };
    if let Geometry::Ellipse { rect } = &m.geometry {
        let mid = rect.center().dot(axis);
        let radius = (rect.width() * axis.x / 2.0).hypot(rect.height() * axis.y / 2.0);
        include(mid - radius);
        include(mid + radius);
    } else if matches!(m.geometry, Geometry::CurvedPath { .. } | Geometry::CurvedPolygon { .. }) {
        // Anchors alone miss the bow of the curve. In frame coordinates the
        // model's exact Bézier bounds include extrema along the requested axis.
        let mut projected = m.geometry.clone();
        projected.for_each_point_mut(|p| *p = Pt::new(p.dot(axis), 0.0));
        if let Some(bounds) = projected.bounds() {
            include(bounds.min.x);
            include(bounds.max.x);
        }
    } else {
        for p in m.geometry.rings().into_iter().flatten() {
            include(p.dot(axis));
        }
    }
    if let Some(tip) = m.extras.text.as_ref().and_then(|t| t.callout) {
        include(tip.dot(axis));
    }
    extent
}

fn enclosing_frame(across: Pt, up: Pt, extent: impl Fn(Pt) -> (f64, f64)) -> Option<Frame> {
    let (x0, x1) = extent(across);
    let (y0, y1) = extent(up);
    [x0, x1, y0, y1].into_iter().all(f64::is_finite).then_some(Frame {
        origin: across * x0 + up * y0, across, up, width: x1 - x0, height: y1 - y0,
    })
}

/// Where each handle of `selection` is on the sheet drawn at `rect` with
/// geometry `g`, and which way is out from the frame there, on screen.
pub(super) fn handles(selection: &Selection, rect: Rect, g: &PageGeometry) -> Vec<(Handle, Pos2, Vec2)> {
    let f = &selection.frame;
    let screen = |p: Pt| {
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let at = |x, y| screen(f.to_user(x * f.width, y * f.height));
    // Project unit axes so even a zero-width or zero-height frame offsets
    // its handles in the correct direction on rotated sheets.
    let origin = screen(f.origin);
    let across = (screen(f.origin + f.across) - origin).normalized();
    let up = (screen(f.origin + f.up) - origin).normalized();
    Handle::ALL
        .into_iter()
        .filter(|h| selection.shows(*h))
        .map(|h| {
            let (x, y) = h.at();
            let out = (across * (x as f32 * 2.0 - 1.0) + up * (y as f32 * 2.0 - 1.0)).normalized();
            (h, at(x, y) + out * OUT, out)
        })
        .collect()
}

/// A drawn markup's points taken by `m`: a rectangle or an ellipse kept a
/// box by its four corners, as a text box is; anything else point by point.
fn drawing_reshaped(kind: MarkupKind, points: &[[f32; 2]], m: &Affine) -> Vec<[f32; 2]> {
    let pt = |[x, y]: [f32; 2]| Pt::new(f64::from(x), f64::from(y));
    let back = |p: Pt| [p.x as f32, p.y as f32];
    if let Some(corners) = crate::markup::box_corners(kind, points) {
        let corners: Vec<Pt> = corners.into_iter().map(pt).collect();
        if let Some(mapped) = box_mapped(&corners, m, false) {
            return mapped.into_iter().map(back).collect();
        }
    }
    points.iter().map(|&p| back(m.apply(pt(p)))).collect()
}

impl App {
    /// Whether the handles showing are the turning ones.
    fn is_turning(&self) -> bool {
        self.reshaping.turning.as_ref().is_some_and(|rows| *rows == self.picked_rows())
    }

    /// What's picked out that can be turned and stretched, on the page of
    /// what was picked first, and the frame round it. `None` with nothing
    /// that can, or a box being typed into.
    pub(super) fn selection(&self) -> Option<Selection> {
        if !self.selecting() || self.text_editing.is_some() {
            return None;
        }
        let doc = self.doc.as_ref()?;
        let picked = self.picked_rows();
        let page = match picked.first()? {
            RowId::Measure(id) => doc.session.measures().get(*id)?.page as usize,
            RowId::Drawing(uid) => doc.session.markup(*uid)?.markup.page,
            RowId::Note(_) => return None,
        };
        // An exact group selection gets its own frame. A mixed selection
        // containing a group still moves together, but has no resize handles.
        if let RowId::Measure(id) = picked[0] {
            let first = doc.session.measures().get(id)?;
            if picked.len() == 1 && first.kind == MeasureKind::Count && self.whole_count() != Some(id) {
                return None;
            }
            if let Some(group) = first.group_id {
                let members = doc.session.group_members(id);
                if members.len() != picked.len() || !first.group_angle.is_finite() { return None; }
                let marks = picked.iter().map(|row| match *row {
                    RowId::Measure(id) => doc.session.measures().get(id).filter(|m| m.page == first.page && m.group_id == Some(group)),
                    _ => None,
                }).collect::<Option<Vec<_>>>()?;
                let angle = first.group_angle;
                let (sin, cos) = angle.sin_cos();
                let frame = enclosing_frame(Pt::new(cos, sin), Pt::new(-sin, cos), |axis| {
                    marks.iter().filter_map(|m| group_extent(m, axis)).fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), (lo, hi)| (min.min(lo), max.max(hi)))
                })?;
                return Some(Selection { page, frame, rows: picked, group_angle: Some(angle), turning: self.is_turning() });
            }
        }
        let mut rows = Vec::new();
        let mut points: Vec<Pt> = Vec::new();
        // A lone box's own frame, turned as it is.
        let mut own: Option<Frame> = None;
        for row in picked {
            match row {
                RowId::Measure(id) => {
                    let Some(m) = doc.session.measures().get(id).filter(|m| m.page as usize == page) else { continue };
                    if m.group_id.is_some() { return None; }
                    let mut all = m.clone();
                    all.for_each_place_mut(|p| points.push(*p));
                    if let (MeasureKind::Clip | MeasureKind::Text | MeasureKind::Box | MeasureKind::Ellipse, Geometry::Polygon { pts, .. }) = (m.kind, &m.geometry) {
                        own = Frame::of(pts);
                    }
                }
                RowId::Drawing(uid) => {
                    let Some(e) = doc.session.markup(uid).filter(|e| e.markup.page == page && e.markup.key.is_none() && !e.markup.points.is_empty()) else { continue };
                    let pt = |[x, y]: [f32; 2]| Pt::new(f64::from(x), f64::from(y));
                    match crate::markup::box_corners(e.markup.kind, &e.markup.points) {
                        Some(corners) => {
                            let corners: Vec<Pt> = corners.into_iter().map(pt).collect();
                            own = Frame::of(&corners);
                            points.extend(corners);
                        }
                        None => points.extend(e.markup.points.iter().map(|&p| pt(p))),
                    }
                }
                RowId::Note(_) => continue,
            }
            rows.push(row);
        }
        let frame = match own.filter(|_| rows.len() == 1) {
            Some(frame) => frame,
            None => {
                // Square to the sheet, round everything.
                let sheet = doc.first_sheet_showing(page)?;
                let (right, up) = self.sheet_axes(sheet)?;
                enclosing_frame(right, up, |axis| {
                    points.iter().map(|p| p.dot(axis)).fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), p| (min.min(p), max.max(p)))
                })?
            }
        };
        let selection = Selection { page, frame, rows, group_angle: None, turning: self.is_turning() };
        let (across, up) = selection.stretches();
        (across || up).then_some(selection)
    }

    pub(super) fn picked_group_body_at(&self, sheet: usize, pos: Pos2) -> Option<RowId> {
        let selection = self.selection()?;
        if self.doc.as_ref()?.sheet_page(sheet)? != selection.page { return None; }
        selection.group_body_at(self.pdf_point(sheet, pos)?, measure::PICK_SLACK * self.points_per_screen(sheet))
    }

    /// The handle under `pos` on sheet `sheet`, if the frame shows there.
    pub(super) fn handle_at(&self, sheet: usize, pos: Pos2) -> Option<Handle> {
        let selection = self.selection()?;
        let doc = self.doc.as_ref()?;
        if doc.sheet_page(sheet)? != selection.page {
            return None;
        }
        let (rect, g) = (*self.page_rects.get(&sheet)?, doc.sheet_geometry(sheet)?);
        handles(&selection, rect, &g).into_iter().filter(|(_, at, _)| at.distance(pos) <= REACH).min_by(|a, b| a.1.distance(pos).total_cmp(&b.1.distance(pos))).map(|(h, _, _)| h)
    }

    /// A click on what's already picked out swaps its stretching handles for
    /// turning ones, and back.
    pub(super) fn swap_handles(&mut self) {
        if self.selection().is_none() { return; }
        self.reshaping.turning = if self.is_turning() { None } else { Some(self.picked_rows()) };
    }

    /// Takes hold of handle `handle` on sheet `sheet` at `pos`.
    pub(super) fn start_reshape(&mut self, sheet: usize, pos: Pos2, handle: Handle) {
        let Some(selection) = self.selection() else { return };
        let Some((x, y)) = self.pdf_point(sheet, pos) else { return };
        let Some(doc) = self.doc.as_ref() else { return };
        if doc.sheet_page(sheet) != Some(selection.page) || !selection.shows(handle) { return; }
        let was = selection
            .rows
            .iter()
            .filter_map(|row| match *row {
                RowId::Measure(id) => doc.session.measures().get(id).map(|m| Was::Measure(Box::new(m.clone()))),
                RowId::Drawing(uid) => doc.session.markup(uid).map(|e| Was::Drawing { uid, kind: e.markup.kind, points: e.markup.points.clone() }),
                RowId::Note(_) => None,
            })
            .collect();
        let start = Pt::new(f64::from(x), f64::from(y));
        let out = match (self.page_rects.get(&sheet), doc.sheet_geometry(sheet)) {
            (Some(&rect), Some(g)) => handles(&selection, rect, &g).into_iter().find(|(h, _, _)| *h == handle).map_or(vec2(1.0, 0.0), |(_, _, out)| out),
            _ => vec2(1.0, 0.0),
        };
        let cursor = if selection.turning { CursorIcon::Grabbing } else { stretch_cursor(out) };
        self.drag = Some(Drag::Reshape(Box::new(Reshape {
            sheet, handle, turning: selection.turning, cursor, start, frame: selection.frame,
            page: selection.page, revision: doc.session.revision(), group_angle: selection.group_angle, was,
        })));
        self.popup = None;
    }

    /// Follows the pointer at `pos` with the handle being dragged: the map
    /// from where the drag began, put on everything as it was then.
    pub(super) fn drag_reshape(&mut self, pos: Pos2, ctrl: bool, shift: bool) {
        let Some(Drag::Reshape(r)) = self.drag.as_ref() else { return };
        if !self.doc.as_ref().is_some_and(|doc| r.can_continue(doc)) {
            self.drag = None;
            if let Some(doc) = self.doc.as_mut() { doc.session.end_merge(); }
            return;
        }
        let Some((x, y)) = self.pdf_point(r.sheet, pos) else { return };
        let point = Pt::new(f64::from(x), f64::from(y));
        let f = &r.frame;
        let mut group_angle = r.group_angle;
        let map = if r.turning {
            let middle = f.to_user(f.width / 2.0, f.height / 2.0);
            let angle_of = |p: Pt| (p.y - middle.y).atan2(p.x - middle.x);
            let mut angle = wrap_angle(angle_of(point) - angle_of(r.start));
            if ctrl {
                angle = (angle / TURN_STEP).round() * TURN_STEP;
            }
            group_angle = group_angle.map(|start| wrap_angle(start + angle));
            Affine::rotate_about(middle, angle)
        } else {
            let (hx, hy) = r.handle.at();
            // The side or corner across from the handle stays put, or with
            // Shift the middle.
            let (ax, ay) = if shift { (0.5, 0.5) } else { (1.0 - hx, 1.0 - hy) };
            let ((px, py), (qx, qy)) = (f.to_box(point), f.to_box(r.start));
            // How much further from the anchor the pointer is than where it
            // took hold, so taking hold a little off the frame is no jump.
            let stretch = |handle: f64, anchor: f64, pointer: f64, held: f64, size: f64| {
                let from = held - anchor * size;
                if handle == 0.5 || size <= 0.5 || from.abs() < 1e-6 {
                    return None;
                }
                // Never through the anchor and out the other side: nothing
                // is turned inside out.
                Some(((pointer - anchor * size) / from).max(1.0 / size.max(1.0)))
            };
            let (sx, sy) = (stretch(hx, ax, px, qx, f.width), stretch(hy, ay, py, qy, f.height));
            let (sx, sy) = match (sx, sy, ctrl) {
                // Ctrl keeps the proportions: as far as the handle has gone
                // furthest, or a side's handle, both ways alike.
                (Some(sx), Some(sy), true) => (sx.max(sy), sx.max(sy)),
                (Some(s), None, true) | (None, Some(s), true) => (s, s),
                (sx, sy, _) => (sx.unwrap_or(1.0), sy.unwrap_or(1.0)),
            };
            Affine::scale_along(f, f.to_user(ax * f.width, ay * f.height), sx, sy)
        };
        let now = chrono::Utc::now().timestamp_millis();
        let commands = r
            .was
            .iter()
            .map(|was| match was {
                Was::Measure(m) => {
                    let mut changed = if r.turning && group_angle.is_some() && !matches!(m.geometry, Geometry::Ellipse { .. }) {
                        // A rigid turn needs no box reconstruction: preserve
                        // every original point, including the callout tip.
                        let mut changed = m.as_ref().clone();
                        changed.for_each_place_mut(|p| *p = map.apply(*p));
                        changed
                    } else {
                        m.transformed(&map)
                    };
                    if let Some(angle) = group_angle {
                        changed.group_angle = angle;
                    } else if let (Some(before), Some(after)) = (&m.extras.text, &mut changed.extras.text) {
                        // Ungrouped callouts keep their arrow pinned in place.
                        after.callout = before.callout;
                    }
                    changed.meta.modified_ms = Some(now);
                    Command::ChangeMeasure(Box::new(changed))
                }
                Was::Drawing { uid, kind, points } => Command::Reshape { uid: *uid, points: drawing_reshaped(*kind, points, &map) },
            })
            .collect();
        if let Some(doc) = self.doc.as_mut() {
            doc.session.apply_merged(Command::Batch(commands));
            if let Some(Drag::Reshape(r)) = self.drag.as_mut() {
                r.revision = doc.session.revision();
            }
        }
    }

    /// Sets the pointer for what's under it on the frame: arrows along which
    /// a handle stretches, a hand to turn by. `true` if it's over a handle.
    pub(super) fn handle_cursor(&self, ctx: &egui::Context, sheet: usize, pos: Pos2) -> bool {
        let Some(selection) = self.selection() else { return false };
        let Some(doc) = self.doc.as_ref() else { return false };
        if doc.sheet_page(sheet) != Some(selection.page) {
            return false;
        }
        let (Some(&rect), Some(g)) = (self.page_rects.get(&sheet), doc.sheet_geometry(sheet)) else { return false };
        let near = handles(&selection, rect, &g).into_iter().filter(|(_, at, _)| at.distance(pos) <= REACH).min_by(|a, b| a.1.distance(pos).total_cmp(&b.1.distance(pos)));
        let Some((_, _, out)) = near else { return false };
        ctx.set_cursor_icon(if selection.turning { CursorIcon::Grab } else { stretch_cursor(out) });
        true
    }
}

/// The resize pointer along `out`, a handle's way out from the frame.
fn stretch_cursor(out: Vec2) -> CursorIcon {
    // Its angle on screen, folded to a half turn: arrows point both ways.
    let angle = out.y.atan2(out.x).rem_euclid(std::f32::consts::PI);
    let eighth = std::f32::consts::FRAC_PI_8;
    if angle < eighth || angle >= 7.0 * eighth {
        CursorIcon::ResizeHorizontal
    } else if angle < 3.0 * eighth {
        CursorIcon::ResizeNwSe
    } else if angle < 5.0 * eighth {
        CursorIcon::ResizeVertical
    } else {
        CursorIcon::ResizeNeSw
    }
}

/// Draws `selection`'s frame and handles on the sheet drawn at `rect` with
/// geometry `g`: a pair of heads pointing apart to stretch by, or a curved
/// stroke round each corner and a mark at the middle to turn by -- one
/// colour, nothing round them. The one under `pointer` is drawn larger and
/// darker.
pub(super) fn paint_selection(painter: &egui::Painter, selection: &Selection, rect: Rect, g: &PageGeometry, pointer: Option<Pos2>) {
    let f = &selection.frame;
    let at = |x: f64, y: f64| {
        let p = f.to_user(x * f.width, y * f.height);
        let (fx, fy) = g.to_view(p.x as f32, p.y as f32);
        pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
    };
    let ring = vec![at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0), at(0.0, 0.0)];
    painter.extend(Shape::dashed_line(&ring, Stroke::new(1.0, ACCENT.gamma_multiply(0.7)), 4.0, 3.0));
    for (_, centre, out) in handles(selection, rect, g) {
        let hovered = pointer.is_some_and(|p| p.distance(centre) <= REACH);
        let (size, ink) = if hovered { (1.25, ACCENT_PRESSED) } else { (1.0, ACCENT) };
        if selection.turning {
            paint_turn_arrow(painter, centre, out, 6.0 * size, ink);
        } else {
            paint_stretch_arrow(painter, centre, out, 6.0 * size, ink);
        }
    }
    if selection.turning {
        // Where it turns about.
        let middle = at(0.5, 0.5);
        let stroke = Stroke::new(1.5, ACCENT);
        painter.line_segment([middle - vec2(5.0, 0.0), middle + vec2(5.0, 0.0)], stroke);
        painter.line_segment([middle - vec2(0.0, 5.0), middle + vec2(0.0, 5.0)], stroke);
    }
}

/// A filled arrowhead at `tip` pointing along `along`, `size` long.
fn head(tip: Pos2, along: Vec2, size: f32, ink: Color32) -> Shape {
    let side = vec2(-along.y, along.x) * size * 0.6;
    Shape::convex_polygon(vec![tip, tip - along * size + side, tip - along * size - side], ink, Stroke::NONE)
}

/// Two heads pointing apart along `out`, to stretch by.
fn paint_stretch_arrow(painter: &egui::Painter, centre: Pos2, out: Vec2, size: f32, ink: Color32) {
    let gap = size * 0.2;
    painter.add(head(centre + out * (size + gap), out, size * 0.8, ink));
    painter.add(head(centre - out * (size + gap), -out, size * 0.8, ink));
}

/// A curved stroke bowed out round a corner, a small head at either end, to
/// turn by.
fn paint_turn_arrow(painter: &egui::Painter, centre: Pos2, out: Vec2, size: f32, ink: Color32) {
    let base = out.y.atan2(out.x);
    let (middle, radius, half) = (centre - out * size * 0.6, size * 1.2, FRAC_PI_2 * 0.6);
    let point = |t: f32| middle + vec2((base + t).cos(), (base + t).sin()) * radius;
    let arc: Vec<Pos2> = (0..=12).map(|i| point(-half + 2.0 * half * i as f32 / 12.0)).collect();
    painter.add(Shape::line(arc, Stroke::new(1.5, ink)));
    for (t, sign) in [(half, 1.0f32), (-half, -1.0)] {
        let tangent = vec2(-(base + t).sin(), (base + t).cos()) * sign;
        painter.add(head(point(t) + tangent * size * 0.35, tangent, size * 0.6, ink));
    }
}

/// A curved arrow by the pointer while turning, since there's no pointer
/// shape for it.
pub(super) fn paint_turn_pointer(ctx: &egui::Context, pos: Pos2) {
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("turn-pointer")));
    paint_turn_arrow(&painter, pos + vec2(16.0, 16.0), vec2(0.7071, 0.7071), 5.0, ACCENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_frame_includes_curve_extrema_along_its_own_axes() {
        let axis = Pt::new(0.6, 0.8);
        let along = Pt::new(-0.8, 0.6);
        let curve = Geometry::CurvedPath { anchors: vec![along * -10.0, along * 10.0], controls: vec![Some(axis * 40.0)] };
        let m = MeasureMarkup::new(0, MeasureKind::Polylength, curve);
        let (lo, hi) = group_extent(&m, axis).unwrap();
        assert!(lo.abs() < 1e-9 && (hi - 20.0).abs() < 1e-9);
    }

    #[test]
    fn a_turned_box_stays_a_box_and_other_drawings_turn_point_by_point() {
        let quarter = Affine::rotate_about(Pt::new(0.0, 0.0), std::f64::consts::FRAC_PI_2);
        let turned = drawing_reshaped(MarkupKind::Rectangle, &[[0.0, 0.0], [20.0, 10.0]], &quarter);
        assert_eq!(turned.len(), 4, "a turned rectangle keeps its four corners");
        let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
        assert!(close(turned[0], [0.0, 0.0]) && close(turned[1], [0.0, 20.0]) && close(turned[2], [-10.0, 20.0]), "{turned:?}");
        let line = drawing_reshaped(MarkupKind::Line, &[[0.0, 0.0], [20.0, 0.0]], &quarter);
        assert!(close(line[1], [0.0, 20.0]));
        assert_eq!(stretch_cursor(vec2(1.0, 0.0)), CursorIcon::ResizeHorizontal);
        assert_eq!(stretch_cursor(vec2(0.7, 0.7)), CursorIcon::ResizeNwSe, "down and right on screen");
        assert_eq!(stretch_cursor(vec2(0.7, -0.7)), CursorIcon::ResizeNeSw);
    }
}
