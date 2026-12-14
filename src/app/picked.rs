//! Picked - Selection and Select-tool gestures.
//!
//! Expands modern markup groups at selection boundaries and rejects protected
//! groups as a unit. The shared Select hit test gives real markups priority
//! over the outer frame's empty interior. Whole-count selection changes the
//! drag target, never the document's group membership.
//!
//! PATH: src/app/picked.rs
//! CONSUMED BY: Page viewer, quantities table, selection commands.

use std::collections::HashSet;

use markup_model::markup::Geometry;
use markup_model::Hit;

use super::quantities::RowId;
use super::*;

#[derive(Default)]
pub(super) struct Picked {
    /// The one on the page the rest were picked out with.
    with: Option<RowId>,
    rest: Vec<RowId>,
    /// Explicitly move all centres of this count instead of one vertex.
    whole_count: Option<MarkupId>,
    /// Where a Shift-click in the table picks out from: the row last clicked
    /// without Shift.
    anchor: Option<RowId>,
}

/// Only standalone editable counts can be resumed or selected independently.
pub(super) fn editable_count_len(session: &Session, id: MarkupId) -> usize {
    let Some(m) = session.measures().get(id) else { return 0 };
    match &m.geometry {
        Geometry::Points { pts } if m.kind == markup_model::MarkupKind::Count && m.group_id.is_none() && session.layers().is_editable(m) => pts.len(),
        _ => 0,
    }
}

pub(super) fn can_select_count(session: &Session, id: MarkupId) -> bool {
    editable_count_len(session, id) > 1
}

/// `None` means the row or any member is unavailable; an empty list means
/// the row is editable and ungrouped.
pub(super) fn editable_group(session: &Session, id: MarkupId) -> Option<Vec<MarkupId>> {
    let editable = |id| session.measures().get(id).is_some_and(|m| session.layers().is_editable(m));
    if !editable(id) { return None; }
    let members = session.group_members(id);
    members.iter().copied().all(editable).then_some(members)
}

/// Drags and alignment share the same translation. Only grouped callouts move the tip too.
pub(super) fn translate(markup: &crate::domain::MeasureMarkup, delta: markup_model::Pt) -> Command {
    let mut moved = markup.clone();
    if markup.group_id.is_none() {
        moved.geometry = moved.geometry.moved_by(delta);
    } else {
        moved.for_each_place_mut(|p| *p = *p + delta);
    }
    Command::ChangeMeasure(Box::new(moved))
}

impl App {
    pub(super) fn whole_count(&self) -> Option<MarkupId> {
        self.picked.whole_count.filter(|id| self.selecting() && self.active_measure == Some(*id))
    }

    pub(super) fn select_all_count_items(&mut self, id: MarkupId) {
        if !self.doc.as_ref().is_some_and(|doc| can_select_count(&doc.session, id)) { return; }
        self.take_up_select();
        self.pick(&[RowId::Measure(id)]);
        self.picked.whole_count = Some(id);
        self.popup = None;
        self.toast("Drag any mark to move the whole count. Click a mark to move it individually.".into());
    }

    /// Normalizes both explicit picks and legacy callers that set the primary
    /// row directly. The requested member comes first, followed by its peers.
    fn expand_picked(&self, ids: impl IntoIterator<Item = RowId>) -> Vec<RowId> {
        let Some(doc) = self.doc.as_ref() else { return Vec::new() };
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for row in ids {
            match row {
                RowId::Measure(id) => {
                    if !seen.insert(id) { continue; }
                    let Some(members) = editable_group(&doc.session, id) else { continue };
                    rows.push(row);
                    rows.extend(members.into_iter().filter(|id| seen.insert(*id)).map(RowId::Measure));
                }
                _ if !rows.contains(&row) && self.row_exists(row) => rows.push(row),
                _ => {}
            }
        }
        rows
    }

    pub(super) fn is_grouped_markup(&self, id: MarkupId) -> bool {
        self.doc.as_ref().and_then(|doc| doc.session.measures().get(id)).is_some_and(|m| m.group_id.is_some())
    }

    /// What the page has picked out, as rows of the table: a measurement, or
    /// a note or a drawing, or once in a while one of each.
    fn page_picked(&self) -> Vec<RowId> {
        // One field holds whichever of a note or a drawing is picked out, so
        // which row it is depends on which the uid belongs to.
        let written = self.active.and_then(|uid| {
            let session = &self.doc.as_ref()?.session;
            session.highlight(uid).map(|_| RowId::Note(uid)).or_else(|| session.markup(uid).map(|_| RowId::Drawing(uid)))
        });
        self.active_measure.map(RowId::Measure).into_iter().chain(written).collect()
    }

    /// Everything picked out, the one the page has first.
    pub(super) fn picked_rows(&self) -> Vec<RowId> {
        let rows = self.page_picked();
        let rest = if rows.first().is_some() && rows.first() == self.picked.with.as_ref() { &self.picked.rest[..] } else { &[] };
        self.expand_picked(rows.into_iter().chain(rest.iter().copied()))
    }

    /// Lets the rest go once the page has picked out something else. Once a
    /// frame, before anything reads what is picked out, so the rest never
    /// come back with the one they were picked with after it was let go.
    pub(super) fn settle_picked(&mut self) {
        self.picked.whole_count = self.whole_count().filter(|&id| self.doc.as_ref().is_some_and(|doc| can_select_count(&doc.session, id)));
        let pin_is_editable = self.doc.as_ref().is_some_and(|doc| doc.session.pins().iter().any(|pin| {
            Some(pin.id.as_str()) == self.pins.selected.as_deref() && doc.session.layers().is_visible(pin.layer) && !doc.session.layers().is_locked(pin.layer)
        }));
        if !pin_is_editable { self.pins.selected = None; }
        let first = self.page_picked().first().copied();
        if first.is_some() { self.pins.selected = None; }
        if first != self.picked.with {
            self.picked.with = None;
            self.picked.rest.clear();
        }
        if let Some(id) = self.active_measure {
            match self.doc.as_ref().and_then(|doc| editable_group(&doc.session, id)) {
                None => {
                    let rows = self.picked_rows();
                    self.pick(&rows);
                }
                Some(members) if !members.is_empty() => self.active_vertex = None,
                _ => {}
            }
        }
        if !self.picked.rest.is_empty() {
            let primary = self.page_picked();
            self.picked.rest = self.picked_rows().into_iter().filter(|row| !primary.contains(row)).collect();
        }
    }

    fn row_exists(&self, id: RowId) -> bool {
        let Some(doc) = self.doc.as_ref() else { return false };
        match id {
            RowId::Measure(id) => doc.session.measures().get(id).is_some(),
            RowId::Note(uid) => doc.session.highlight(uid).is_some(),
            RowId::Drawing(uid) => doc.session.markup(uid).is_some(),
        }
    }

    /// Picks these rows and their editable groups, without scrolling to them.
    pub(super) fn pick(&mut self, ids: &[RowId]) {
        self.picked.whole_count = None;
        self.pins.selected = None;
        let ids = self.expand_picked(ids.iter().copied());
        self.active = None;
        self.active_measure = None;
        self.active_vertex = None;
        match ids.first() {
            Some(RowId::Measure(id)) => self.active_measure = Some(*id),
            Some(RowId::Note(uid) | RowId::Drawing(uid)) => self.active = Some(*uid),
            None => {}
        }
        self.picked.with = ids.first().copied();
        self.picked.rest = ids.iter().skip(1).copied().collect();
    }

    /// A plain table click drops the old extras and sets the range anchor.
    /// The reveal caller sets the new primary row.
    pub(super) fn pick_only(&mut self, id: RowId) {
        self.picked.with = None;
        self.picked.rest.clear();
        self.picked.anchor = Some(id);
    }

    /// Ctrl-click on a row: in with the rest if it wasn't, out if it was.
    pub(super) fn pick_toggle(&mut self, id: RowId) {
        let mut ids = self.picked_rows();
        if ids.contains(&id) {
            let unit = self.expand_picked([id]);
            ids.retain(|row| !unit.contains(row));
        } else if self.expand_picked([id]).is_empty() {
            return;
        } else {
            ids.push(id);
        }
        self.pick(&ids);
        self.picked.anchor = Some(id);
    }

    /// Shift-click on a row: every row from the last one clicked to this one,
    /// in the order `rows` has them. With Ctrl as well, added to what is
    /// picked out already rather than in place of it.
    pub(super) fn pick_range(&mut self, rows: &[RowId], id: RowId, adding: bool) {
        let Some(to) = rows.iter().position(|&row| row == id) else { return };
        let from = self.picked.anchor.and_then(|anchor| rows.iter().position(|&row| row == anchor)).unwrap_or(to);
        let range = &rows[from.min(to)..=from.max(to)];
        // The row it runs from goes first, so the page keeps the one it had.
        let mut ids: Vec<RowId> = if adding { self.picked_rows() } else { Vec::new() };
        for &row in std::iter::once(&rows[from]).chain(range) {
            if !ids.contains(&row) {
                ids.push(row);
            }
        }
        let anchor = self.picked.anchor;
        self.pick(&ids);
        self.picked.anchor = anchor.or(Some(id));
    }
}

/* ------------------------------------------------------------------ *
 * Boxes
 * ------------------------------------------------------------------ */

/// What a box picks out, which is set by the way it was dragged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BoxRule {
    /// Dragged rightwards: only what lies wholly inside the box.
    Inside,
    /// Dragged leftwards: everything the box touches.
    Touching,
}

impl BoxRule {
    /// The rule for a box dragged from `from` to `to` across the screen.
    pub fn of_drag(from: Pos2, to: Pos2) -> BoxRule {
        if to.x >= from.x {
            BoxRule::Inside
        } else {
            BoxRule::Touching
        }
    }
}

/// A piece of what is drawn, in PDF user space: a run of points, joined up
/// and closed round if `closed`. A single point is a mark on its own.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Outline {
    pub points: Vec<[f32; 2]>,
    pub closed: bool,
}

impl Outline {
    fn open(points: Vec<[f32; 2]>) -> Outline {
        Outline { points, closed: false }
    }

    fn closed(points: Vec<[f32; 2]>) -> Outline {
        Outline { points, closed: true }
    }

    fn rectangle(b: &PdfBox) -> Outline {
        Outline::closed(vec![[b.left, b.bottom], [b.right, b.bottom], [b.right, b.top], [b.left, b.top]])
    }

    fn edges(&self) -> impl Iterator<Item = ([f32; 2], [f32; 2])> + '_ {
        let n = self.points.len();
        let count = match n {
            0 | 1 => 0,
            _ if self.closed => n,
            _ => n - 1,
        };
        (0..count).map(move |i| (self.points[i], self.points[(i + 1) % n]))
    }

    fn inside(&self, b: &PdfBox) -> bool {
        self.points.iter().all(|p| b.contains(p[0], p[1]))
    }

    fn touches(&self, b: &PdfBox) -> bool {
        if self.points.iter().any(|p| b.contains(p[0], p[1])) {
            return true;
        }
        let corners = [[b.left, b.bottom], [b.right, b.bottom], [b.right, b.top], [b.left, b.top]];
        let sides = [(corners[0], corners[1]), (corners[1], corners[2]), (corners[2], corners[3]), (corners[3], corners[0])];
        if self.edges().any(|(p, q)| sides.iter().any(|&(a, c)| segments_cross(p, q, a, c))) {
            return true;
        }
        // A box drawn wholly inside a closed shape touches it too: it is on
        // the shape, however far from the outline.
        self.closed && self.points.len() > 2 && ring_holds(&self.points, corners[0])
    }
}

/// Whether what is drawn as `outlines` is caught by `b` under `rule`. Nothing
/// drawn at all is never caught.
pub(super) fn caught(outlines: &[Outline], b: &PdfBox, rule: BoxRule) -> bool {
    if outlines.iter().all(|o| o.points.is_empty()) {
        return false;
    }
    match rule {
        BoxRule::Inside => outlines.iter().all(|o| o.inside(b)),
        BoxRule::Touching => outlines.iter().any(|o| o.touches(b)),
    }
}

/// Whether segments `p`-`q` and `a`-`b` meet, ends included.
fn segments_cross(p: [f32; 2], q: [f32; 2], a: [f32; 2], b: [f32; 2]) -> bool {
    let side = |o: [f32; 2], s: [f32; 2], t: [f32; 2]| (s[0] - o[0]) * (t[1] - o[1]) - (s[1] - o[1]) * (t[0] - o[0]);
    let within = |o: [f32; 2], s: [f32; 2], t: [f32; 2]| {
        t[0] >= o[0].min(s[0]) && t[0] <= o[0].max(s[0]) && t[1] >= o[1].min(s[1]) && t[1] <= o[1].max(s[1])
    };
    let (d1, d2, d3, d4) = (side(a, b, p), side(a, b, q), side(p, q, a), side(p, q, b));
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0)) && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0)) {
        return true;
    }
    (d1 == 0.0 && within(a, b, p)) || (d2 == 0.0 && within(a, b, q)) || (d3 == 0.0 && within(p, q, a)) || (d4 == 0.0 && within(p, q, b))
}

/// Whether `point` lies inside the ring, by the even-odd rule the fill uses.
fn ring_holds(ring: &[[f32; 2]], point: [f32; 2]) -> bool {
    let mut inside = false;
    let mut j = ring.len() - 1;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > point[1]) != (b[1] > point[1]) && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn pt(p: markup_model::Pt) -> [f32; 2] {
    [p.x as f32, p.y as f32]
}

/// What a measurement draws, for a box to catch: its outline, or each of a
/// count's marks on its own, since a count is not a path through them.
pub(super) fn measurement_outlines(geometry: &Geometry) -> Vec<Outline> {
    match geometry {
        Geometry::Points { pts } => pts.iter().map(|&p| Outline::open(vec![pt(p)])).collect(),
        Geometry::Polygon { .. } | Geometry::CurvedPolygon { .. } => vec![Outline::closed(measure::outline_of(geometry).into_iter().map(pt).collect())],
        Geometry::Ellipse { .. } => vec![Outline::closed(measure::outline_of(geometry).into_iter().map(pt).collect())],
        Geometry::Ink { strokes } => strokes.iter().map(|s| Outline::open(s.iter().map(|&p| pt(p)).collect())).collect(),
        Geometry::Line { .. } | Geometry::Polyline { .. } | Geometry::CurvedPath { .. } => vec![Outline::open(measure::outline_of(geometry).into_iter().map(pt).collect())],
    }
}

/// What a drawn markup draws. One read from the file has no points of its
/// own -- the page's drawing shows it -- so its box stands in for it.
pub(super) fn drawing_outlines(m: &Markup) -> Vec<Outline> {
    match (m.kind, &m.points[..]) {
        (_, []) => vec![Outline::rectangle(&m.bounds)],
        (_, points) => match crate::markup::box_corners(m.kind, points) {
            // A rectangle or an ellipse, turned or not, by its box.
            Some(corners) if m.kind == MarkupKind::Ellipse => vec![Outline::closed(crate::markup::oval_points(corners, 32))],
            Some(corners) => vec![Outline::closed(corners.to_vec())],
            None => vec![Outline::open(points.to_vec())],
        },
    }
}

/// What a highlight covers: the band on each line.
pub(super) fn highlight_outlines(h: &Highlight) -> Vec<Outline> {
    h.quads.iter().map(Outline::rectangle).collect()
}

/// Everything on `page` that `b` catches under `rule`: measurements first,
/// then what is drawn, then highlights, each in the order the page holds
/// them.
pub(super) fn picks_in_box(doc: &Doc, page: usize, b: &PdfBox, rule: BoxRule) -> Vec<RowId> {
    let session = &doc.session;
    let mut measured = Vec::new();
    let mut seen = HashSet::new();
    let hits = |m: &markup_model::Markup| {
        if let (Geometry::Points { pts }, Some(marker)) = (&m.geometry, session.measures().compiled_count_marker(m.id)) {
            // A count doesn't fill the space between its marks. Select each
            // mark by its painted extent, rather than by the count's union.
            let touches = |&p: &markup_model::Pt| {
                let r = marker.bounds_at(p, m.style.width);
                match rule {
                    BoxRule::Inside => b.contains(r.min.x as f32, r.min.y as f32) && b.contains(r.max.x as f32, r.max.y as f32),
                    BoxRule::Touching => r.min.x <= f64::from(b.right) && r.max.x >= f64::from(b.left)
                        && r.min.y <= f64::from(b.top) && r.max.y >= f64::from(b.bottom),
                }
            };
            return !pts.is_empty() && match rule { BoxRule::Inside => pts.iter().all(touches), BoxRule::Touching => pts.iter().any(touches) };
        }
        caught(&measurement_outlines(&m.geometry), b, rule)
    };
    for (m, _) in session.measures().iter() {
        if m.page as usize != page || seen.contains(&m.id) || !session.layers().is_editable(m) || !hits(m) {
            continue;
        }
        let Some(members) = editable_group(session, m.id) else { continue };
        seen.insert(m.id);
        seen.extend(members.iter().copied());
        // A crossing box can catch any part of the group; a window must
        // contain every member.
        if rule == BoxRule::Inside && !members.iter().all(|&id| session.measures().get(id).is_some_and(hits)) {
            continue;
        }
        measured.push(RowId::Measure(m.id));
        measured.extend(members.into_iter().filter(|&id| id != m.id).map(RowId::Measure));
    }
    let drawn = session
        .markups()
        .iter()
        .filter(|e| e.markup.page == page && caught(&drawing_outlines(&e.markup), b, rule))
        .map(|e| RowId::Drawing(e.uid));
    let highlighted = session
        .highlights()
        .iter()
        .filter(|e| e.hl.page == page && caught(&highlight_outlines(&e.hl), b, rule))
        .map(|e| RowId::Note(e.uid));
    measured.into_iter().chain(drawn).chain(highlighted).collect()
}

/* ------------------------------------------------------------------ *
 * The Select tool
 * ------------------------------------------------------------------ */

#[derive(Clone, Copy)]
pub(super) enum SelectHit {
    Tip(MarkupId),
    Measure(MarkupId, Hit),
    Drawing(u64),
    Note(u64),
    GroupBody(RowId),
}

impl SelectHit {
    pub(super) fn row(self) -> RowId {
        match self {
            Self::Tip(id) | Self::Measure(id, _) => RowId::Measure(id),
            Self::Drawing(uid) => RowId::Drawing(uid),
            Self::Note(uid) => RowId::Note(uid),
            Self::GroupBody(row) => row,
        }
    }
}

/// Real markup hits beat empty space inside the selected group frame.
pub(super) fn select_hit(doc: &Doc, page: usize, rect: Rect, point: (f32, f32), per_screen: f32, group: Option<&reshape::Selection>) -> Option<SelectHit> {
    let slack = measure::PICK_SLACK * per_screen;
    text::tip_at(doc, page, point, (measure::PICK_SLACK + 3.0) * per_screen).map(SelectHit::Tip)
        .or_else(|| select_markup_hit(doc, page, rect, point, slack))
        .or_else(|| group.filter(|s| s.page == page)?.group_body_at(point, slack).map(SelectHit::GroupBody))
}

fn select_markup_hit(doc: &Doc, page: usize, rect: Rect, point: (f32, f32), slack: f32) -> Option<SelectHit> {
    if let Some((id, hit)) = measure::measurement_at_in(doc, page, point, slack) { return Some(SelectHit::Measure(id, hit)); }
    if let Some(uid) = markup_at(doc, page, rect, point) { return Some(SelectHit::Drawing(uid)); }
    let (x, y) = point;
    doc.session.highlights().iter().rev().find(|e| e.hl.page == page && e.hl.quads.iter().any(|q| q.contains(x, y)))
        .map(|note| SelectHit::Note(note.uid))
}

impl App {
    pub(super) fn select_at(&self, sheet: usize, pos: Pos2) -> Option<SelectHit> {
        let doc = self.doc.as_ref()?;
        let page = doc.sheet_page(sheet)?;
        let rect = *self.page_rects.get(&sheet)?;
        let point = self.pdf_point(sheet, pos)?;
        self.callout_tip_at(sheet, pos).map(SelectHit::Tip)
            .or_else(|| select_markup_hit(doc, page, rect, point, measure::PICK_SLACK * self.points_per_screen(sheet)))
            .or_else(|| self.picked_group_body_at(sheet, pos).map(SelectHit::GroupBody))
    }

    /// Where a point in the user space of the page sheet `sheet` shows is on
    /// screen, as the sheet is drawn now.
    pub(super) fn screen_point(&self, sheet: usize, (x, y): (f32, f32)) -> Option<Pos2> {
        let doc = self.doc.as_ref()?;
        let rect = self.page_rects.get(&sheet)?;
        let (fx, fy) = doc.sheet_geometry(sheet)?.to_view(x, y);
        Some(pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height()))
    }

    /// The Select tool's answer to the button going down. Without Ctrl it
    /// picks out what is under the press -- unless that is picked out
    /// already, in which case everything picked out stays so that a drag
    /// moves it all -- and a press on bare page lets go of everything. With
    /// Ctrl nothing changes yet: a click toggles, a drag moves an existing
    /// selection with guides or adds a box elsewhere.
    pub(super) fn press_to_pick(&mut self, sheet: usize, pos: Pos2, ctrl: bool) {
        self.reshaping.pressed_picked = false;
        // A handle of the frame round what's picked out keeps it all picked.
        if self.handle_at(sheet, pos).is_some() {
            return;
        }
        self.active_vertex = None;
        if ctrl {
            return;
        }
        let hit = self.select_at(sheet, pos);
        if let Some(SelectHit::Tip(id)) = hit {
            if !self.is_grouped_markup(id) { return self.pick(&[RowId::Measure(id)]); }
        }
        let hit = hit.map(SelectHit::row);
        self.reshaping.pressed_picked = hit.is_some_and(|id| self.picked_rows().contains(&id));
        match hit {
            Some(_) if self.reshaping.pressed_picked => {}
            Some(id) => self.pick(&[id]),
            None => self.pick(&[]),
        }
    }

    /// The Select tool's answer to a click. A plain click leaves just what
    /// is under it picked out, and opens the note of a highlight or of
    /// something drawn; Ctrl-click adds it or takes it back out.
    pub(super) fn click_to_pick(&mut self, sheet: usize, pos: Pos2, ctrl: bool) {
        // A click on a handle, as on what's picked out, swaps the handles.
        if self.handle_at(sheet, pos).is_some() {
            return self.swap_handles();
        }
        let hit = self.select_at(sheet, pos).map(SelectHit::row);
        // A click on what was picked out already swaps the frame's handles.
        // In a mixed pick, clicking a group first gives it its own frame.
        if !ctrl && hit.is_some() && std::mem::take(&mut self.reshaping.pressed_picked) {
            if let Some(row @ RowId::Measure(id)) = hit {
                if self.whole_count() == Some(id) { return self.pick(&[row]); }
                if self.is_grouped_markup(id) && self.selection().and_then(|s| s.group_row()).is_none() {
                    return self.pick(&[row]);
                }
            }
            self.swap_handles();
            return;
        }
        if ctrl {
            if let Some(id) = hit {
                self.pick_toggle(id);
            }
            self.popup = None;
            return;
        }
        match hit {
            // Its note opens pinned under the line clicked, which the page
            // click works out.
            Some(id @ RowId::Note(_)) => {
                self.pick(&[id]);
                self.click_page(sheet, pos);
            }
            Some(id @ RowId::Drawing(uid)) => {
                self.pick(&[id]);
                self.open_markup_popup(uid);
            }
            Some(id) => {
                self.pick(&[id]);
                self.popup = None;
            }
            None => {
                self.pick(&[]);
                self.popup = None;
            }
        }
    }

    /// The Select tool's answer to a drag starting at `pos`. Without Ctrl, a
    /// drag from a measurement's corner moves the corner, from the middle of
    /// an edge adds one, and from anywhere else on a measurement or on
    /// something drawn moves everything picked out. Anywhere else -- bare
    /// page, a highlight, or anything at all with Ctrl held -- draws a box.
    pub(super) fn start_select_drag(&mut self, sheet: usize, pos: Pos2, ctrl: bool) {
        // A handle of the frame round what's picked out stretches or turns
        // it; see `reshape.rs`.
        if let Some(handle) = self.handle_at(sheet, pos) {
            return self.start_reshape(sheet, pos, handle);
        }
        let hit = self.select_at(sheet, pos);
        if ctrl {
            // Ctrl may already be held at drag start. Keep additive marquee
            // selection everywhere except on an already picked movable body.
            if let Some(hit @ (SelectHit::Measure(..) | SelectHit::Drawing(_) | SelectHit::GroupBody(_))) = hit {
                if self.picked_rows().contains(&hit.row()) {
                    self.popup = None;
                    return self.start_moving(sheet, pos);
                }
            }
        } else {
            // A text box's arrow is pointed by its tip, which is off the box.
            if let Some(SelectHit::Tip(id)) = hit {
                if self.is_grouped_markup(id) {
                    self.drag_picked_row(sheet, pos, RowId::Measure(id));
                } else {
                    self.pick(&[RowId::Measure(id)]);
                    self.drag = Some(Drag::CalloutTip { id, sheet });
                }
                self.popup = None;
                return;
            }
            if let Some(SelectHit::Measure(id, hit)) = hit {
                if self.whole_count() == Some(id) || self.is_grouped_markup(id) {
                    // A grouped vertex, midpoint or rim is a grab point for
                    // the whole group, never an individual edit handle.
                    self.drag_picked_row(sheet, pos, RowId::Measure(id));
                } else {
                    let circle = self.doc.as_ref().and_then(|d| d.session.measures().get(id)).is_some_and(|m| matches!(m.geometry, Geometry::Ellipse { .. }));
                    match hit {
                        Hit::Edge { .. } | Hit::Inside if !circle || matches!(hit, Hit::Inside) => self.drag_picked_row(sheet, pos, RowId::Measure(id)),
                        _ => self.grab_measurement(sheet, pos, id, hit),
                    }
                }
                self.popup = None;
                return;
            }
            if let Some(hit @ (SelectHit::Drawing(_) | SelectHit::GroupBody(_))) = hit {
                self.drag_picked_row(sheet, pos, hit.row());
                self.popup = None;
                return;
            }
        }
        if let Some(point) = self.pdf_point(sheet, pos) {
            self.drag = Some(Drag::Pick { sheet, start: point, end: point, adding: ctrl });
            self.popup = None;
        }
    }

    fn drag_picked_row(&mut self, sheet: usize, pos: Pos2, row: RowId) {
        if !self.picked_rows().contains(&row) {
            self.pick(&[row]);
            if self.picked.with != Some(row) { return; }
        }
        self.start_moving(sheet, pos);
    }

    /// Starts moving everything picked out, from where the pointer is.
    fn start_moving(&mut self, sheet: usize, pos: Pos2) {
        let Some(from) = self.pdf_point(sheet, pos) else { return };
        let session = self.doc.as_ref().map(|d| &d.session);
        let movable = self.picked_rows().into_iter().any(|id| match id {
            RowId::Measure(_) => true,
            RowId::Drawing(uid) => session.and_then(|s| s.markup(uid)).is_some_and(|e| e.markup.key.is_none()),
            RowId::Note(_) => false,
        });
        if !movable {
            self.toast("Already saved into the file, so it stays where it is.".to_owned());
            return;
        }
        self.drag = Some(Drag::MovePicked { sheet, from, guides: None });
    }

    /// Moves everything picked out on the page sheet `sheet` shows as the
    /// pointer moves, from where it was last. What is on another page stays
    /// where it is: a distance on one sheet means nothing on the next. So do
    /// highlights, which belong to the text under them, and anything drawn
    /// that the file already holds.
    pub(super) fn move_picked(&mut self, sheet: usize, from: (f32, f32), pos: Pos2) {
        let Some(point) = self.pdf_point(sheet, pos) else { return };
        let by = [point.0 - from.0, point.1 - from.1];
        if by == [0.0, 0.0] {
            return;
        }
        if let Some(Drag::MovePicked { from, .. }) = self.drag.as_mut() {
            *from = point;
        }
        let picked = self.picked_rows();
        let Some(doc) = self.doc.as_mut() else { return };
        let Some(page) = doc.sheet_page(sheet) else { return };
        let delta = markup_model::Pt::new(f64::from(by[0]), f64::from(by[1]));
        let mut commands = Vec::new();
        for id in picked {
            match id {
                RowId::Measure(id) => {
                    if let Some(markup) = doc.session.measures().get(id).filter(|m| m.page as usize == page) {
                        commands.push(translate(markup, delta));
                    }
                }
                RowId::Drawing(uid) => {
                    if doc.session.markup(uid).is_some_and(|e| e.markup.page == page) {
                        commands.push(Command::MoveMarkup { uid, by });
                    }
                }
                RowId::Note(_) => {}
            }
        }
        // Kept as one change while the drag lasts, so undo takes the whole
        // move back rather than a frame of it.
        if !commands.is_empty() {
            doc.session.apply_merged(Command::Batch(commands));
        }
    }

    /// Letting go of a box: what it caught is picked out, in place of what
    /// was, or as well with Ctrl.
    pub(super) fn finish_box(&mut self, sheet: usize, start: (f32, f32), end: (f32, f32), adding: bool) {
        let (Some(from), Some(to)) = (self.screen_point(sheet, start), self.screen_point(sheet, end)) else { return };
        let Some(doc) = self.doc.as_ref() else { return };
        let Some(page) = doc.sheet_page(sheet) else { return };
        let caught = picks_in_box(doc, page, &box_between(start, end), BoxRule::of_drag(from, to));
        let mut ids = if adding { self.picked_rows() } else { Vec::new() };
        ids.extend(caught.into_iter().filter(|id| !ids.contains(id)).collect::<Vec<_>>());
        self.pick(&ids);
    }

    /// Picks out everything on the page in view: Ctrl+A, and the palette.
    pub(super) fn pick_everything_on_page(&mut self) {
        let Some(doc) = self.doc.as_ref() else { return };
        let Some(page) = doc.sheet_page(self.current_page) else { return };
        // Far past any page's edge, so even something drawn hanging off the
        // sheet is caught.
        let everything = PdfBox { left: -1e7, bottom: -1e7, right: 1e7, top: 1e7 };
        let caught = picks_in_box(doc, page, &everything, BoxRule::Touching);
        self.pick(&caught);
    }

    /// Delete: the corner picked out, if one is and its shape can spare it,
    /// otherwise everything picked out, as one step to undo.
    pub(super) fn delete_picked(&mut self) {
        if self.delete_selected_pin() { return; }
        let picked = self.picked_rows();
        let vertex = self.active_vertex.filter(|_| matches!(&picked[..], [RowId::Measure(id)] if !self.is_grouped_markup(*id)));
        if let ([RowId::Measure(id)], Some((ring, index))) = (&picked[..], vertex) {
            let Some(doc) = self.doc.as_mut() else { return };
            if let Some(mut changed) = doc.session.measures().get(*id).cloned() {
                if changed.geometry.remove_vertex(ring, index) {
                    doc.session.apply(Command::ChangeMeasure(Box::new(changed)));
                    self.active_vertex = None;
                    return;
                }
            }
        }
        let commands: Vec<Command> = picked
            .iter()
            .map(|&id| match id {
                RowId::Measure(id) => Command::RemoveMeasure(id),
                RowId::Drawing(uid) | RowId::Note(uid) => Command::Remove(uid),
            })
            .collect();
        if commands.is_empty() {
            return;
        }
        if let Some(doc) = self.doc.as_mut() {
            doc.session.apply(Command::Batch(commands));
        }
        self.pick(&[]);
        self.popup = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(left: f32, bottom: f32, side: f32) -> PdfBox {
        PdfBox { left, bottom, right: left + side, top: bottom + side }
    }

    #[test]
    fn a_box_dragged_right_takes_what_is_inside_and_left_what_it_touches() {
        assert_eq!(BoxRule::of_drag(pos2(10.0, 50.0), pos2(90.0, 5.0)), BoxRule::Inside);
        assert_eq!(BoxRule::of_drag(pos2(90.0, 5.0), pos2(10.0, 50.0)), BoxRule::Touching);
    }

    #[test]
    fn a_line_is_inside_only_with_both_ends_in_and_touched_by_any_part() {
        let line = [Outline::open(vec![[0.0, 0.0], [100.0, 0.0]])];
        assert!(caught(&line, &square(-10.0, -10.0, 120.0), BoxRule::Inside));
        assert!(!caught(&line, &square(-10.0, -10.0, 50.0), BoxRule::Inside), "one end sticks out");
        assert!(caught(&line, &square(-10.0, -10.0, 50.0), BoxRule::Touching));
        // Across the middle, with neither end in the box.
        assert!(caught(&line, &square(40.0, -5.0, 10.0), BoxRule::Touching), "crossed between its ends");
        assert!(!caught(&line, &square(40.0, 5.0, 10.0), BoxRule::Touching), "near it isn't touching it");
    }

    /// A long diagonal's own box is huge, but a box beside the line that
    /// doesn't reach it doesn't catch it.
    #[test]
    fn touching_goes_by_the_line_not_by_its_box() {
        let diagonal = [Outline::open(vec![[0.0, 0.0], [100.0, 100.0]])];
        assert!(!caught(&diagonal, &square(70.0, 10.0, 10.0), BoxRule::Touching));
        assert!(caught(&diagonal, &square(45.0, 45.0, 10.0), BoxRule::Touching));
    }

    #[test]
    fn a_box_inside_an_area_touches_it() {
        let area = [Outline::closed(vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]])];
        assert!(caught(&area, &square(40.0, 40.0, 10.0), BoxRule::Touching), "in the middle of it, clear of its outline");
        assert!(!caught(&area, &square(40.0, 40.0, 10.0), BoxRule::Inside));
        // An open run shaped the same has nothing in the middle to touch.
        let run = [Outline::open(vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]])];
        assert!(!caught(&run, &square(40.0, 40.0, 10.0), BoxRule::Touching));
    }

    #[test]
    fn a_count_is_touched_by_any_of_its_marks_and_inside_with_all_of_them() {
        let geometry = Geometry::Points { pts: vec![markup_model::Pt::new(10.0, 10.0), markup_model::Pt::new(90.0, 90.0)] };
        let marks = measurement_outlines(&geometry);
        assert_eq!(marks.len(), 2, "each mark on its own, not a path through them");
        assert!(caught(&marks, &square(0.0, 0.0, 20.0), BoxRule::Touching));
        assert!(!caught(&marks, &square(40.0, 40.0, 20.0), BoxRule::Touching), "between the marks is not on them");
        assert!(!caught(&marks, &square(0.0, 0.0, 20.0), BoxRule::Inside));
        assert!(caught(&marks, &square(0.0, 0.0, 100.0), BoxRule::Inside));
    }

    #[test]
    fn nothing_drawn_is_never_caught() {
        assert!(!caught(&[], &square(0.0, 0.0, 1000.0), BoxRule::Inside));
        assert!(!caught(&[Outline::open(Vec::new())], &square(0.0, 0.0, 1000.0), BoxRule::Touching));
    }

    #[test]
    fn a_markup_read_from_the_file_is_caught_by_its_box() {
        let mut m = Markup {
            key: None,
            page: 0,
            kind: MarkupKind::Pen,
            points: Vec::new(),
            bounds: square(10.0, 10.0, 20.0),
            color: [1.0, 0.0, 0.0],
            width: 1.0,
            style: Default::default(),
            name: String::new(),
            comment: String::new(),
            author: String::new(),
        };
        assert!(caught(&drawing_outlines(&m), &square(0.0, 0.0, 50.0), BoxRule::Inside));
        // Drawn here, a pen stroke is caught by the stroke itself.
        m.points = vec![[10.0, 10.0], [30.0, 30.0]];
        assert!(!caught(&drawing_outlines(&m), &square(22.0, 10.0, 6.0), BoxRule::Touching));
        assert!(caught(&drawing_outlines(&m), &square(18.0, 18.0, 4.0), BoxRule::Touching));
    }

    /// The first page laid out one screen point to a PDF point, its top-left
    /// corner at the origin, so a point on screen is the same point on the
    /// page upside down. On it: a length across the top, a box drawn beside
    /// it, and a highlight further down.
    struct Page {
        app: App,
        length: RowId,
        drawn: RowId,
        highlight: RowId,
    }

    /// Where a point on the page is on screen.
    fn at(x: f32, y: f32) -> Pos2 {
        pos2(x, 800.0 - y)
    }

    fn page() -> Page {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } });
        app.page_rects.insert(0, Rect::from_min_size(Pos2::ZERO, vec2(600.0, 800.0)));

        let line = Geometry::Line { a: markup_model::Pt::new(100.0, 700.0), b: markup_model::Pt::new(200.0, 700.0) };
        let length = crate::domain::MeasureMarkup::new(0, markup_model::MarkupKind::Length, line);
        let id = length.id;
        doc.session.apply(Command::AddMeasure(Box::new(length)));
        let drawn = Markup {
            key: None,
            page: 0,
            kind: MarkupKind::Rectangle,
            points: vec![[300.0, 700.0], [350.0, 650.0]],
            bounds: PdfBox { left: 300.0, bottom: 650.0, right: 350.0, top: 700.0 },
            color: [1.0, 0.0, 0.0],
            width: 1.0,
            style: Default::default(),
            name: "Box".to_owned(),
            comment: String::new(),
            author: String::new(),
        };
        let drawn = doc.session.apply(Command::AddMarkup(drawn))[0];
        let highlight = Highlight {
            key: None,
            page: 0,
            quads: vec![PdfBox { left: 100.0, bottom: 500.0, right: 200.0, top: 512.0 }],
            color: [1.0, 0.9, 0.2],
            comment: String::new(),
            author: String::new(),
            snippet: String::new(),
        };
        let highlight = doc.session.apply(Command::AddHighlights(vec![highlight]))[0];
        Page { app, length: RowId::Measure(id), drawn: RowId::Drawing(drawn), highlight: RowId::Note(highlight) }
    }

    /// A measured length and a modern drawing, on independently protected layers.
    fn grouped_page() -> (Page, [MarkupId; 2], markup_model::LayerId) {
        let mut page = page();
        let RowId::Measure(length) = page.length else { unreachable!() };
        let session = &mut page.app.doc.as_mut().unwrap().session;
        let mut layers = session.layers().clone();
        let layer = layers.named_path("Drawing");
        session.apply(Command::SetLayers(layers));
        let geometry = Geometry::Line { a: markup_model::Pt::new(400.0, 600.0), b: markup_model::Pt::new(450.0, 600.0) };
        let mut arrow = crate::domain::MeasureMarkup::new(0, markup_model::MarkupKind::Arrow, geometry);
        arrow.layer = layer;
        let ids = [length, arrow.id];
        session.apply(Command::AddMeasure(Box::new(arrow)));
        let command = session.group_command(&ids).expect("modern drawings can be grouped");
        session.apply(command);
        (page, ids, layer)
    }

    #[test]
    fn a_group_is_one_pick_for_click_toggle_range_and_box() {
        let (Page { mut app, highlight, .. }, [length, arrow], _) = grouped_page();
        let group = [RowId::Measure(length), RowId::Measure(arrow)];
        let on_length = at(130.0, 700.0);
        let on_arrow = at(420.0, 600.0);
        app.press_to_pick(0, on_length, false);
        app.click_to_pick(0, on_length, false);
        assert_eq!(app.picked_rows(), group);

        app.pick(&[highlight]);
        app.click_to_pick(0, on_length, true);
        assert_eq!(app.picked_rows(), [highlight, group[0], group[1]]);
        app.click_to_pick(0, on_arrow, true);
        assert_eq!(app.picked_rows(), [highlight], "toggling a different member removes the whole group");
        app.pick_range(&[group[0], highlight], group[0], false);
        assert_eq!(app.picked_rows(), group);
        // The table's reveal path sets the primary row directly.
        app.pick_only(group[1]);
        app.active_measure = Some(arrow);
        assert_eq!(app.picked_rows(), [group[1], group[0]]);

        app.finish_box(0, (90.0, 690.0), (210.0, 710.0), false);
        assert!(app.picked_rows().is_empty(), "a window must contain the whole group");
        app.finish_box(0, (210.0, 710.0), (90.0, 690.0), false);
        assert_eq!(app.picked_rows(), group, "crossing one member catches the whole group");
        app.finish_box(0, (90.0, 590.0), (460.0, 710.0), false);
        assert_eq!(app.picked_rows().len(), 3, "the group is picked once alongside the legacy box");
    }

    #[test]
    fn a_group_corner_moves_both_members_until_ungrouped() {
        let (Page { mut app, .. }, [length, arrow], _) = grouped_page();
        let at_corner = at(100.0, 700.0);
        let left = |app: &App, id| app.doc.as_ref().unwrap().session.measures().get(id).unwrap().geometry.bounds().unwrap().min.x;
        app.start_select_drag(0, at_corner, false);
        assert!(matches!(app.drag, Some(Drag::MovePicked { .. })));
        assert!(app.active_vertex.is_none());
        app.move_picked(0, (100.0, 700.0), at(110.0, 700.0));
        app.move_picked(0, (110.0, 700.0), at(120.0, 700.0));
        assert!((left(&app, length) - 120.0).abs() < 1e-3);
        assert!((left(&app, arrow) - 420.0).abs() < 1e-3);
        app.drag = None;
        app.doc.as_mut().unwrap().session.end_merge();
        app.undo(false);
        assert_eq!((left(&app, length), left(&app, arrow)), (100.0, 400.0));

        let session = &mut app.doc.as_mut().unwrap().session;
        let command = session.ungroup_command(&[length, arrow]).unwrap();
        session.apply(command);
        app.start_select_drag(0, at_corner, false);
        assert!(matches!(app.drag, Some(Drag::MeasureVertex { id, .. }) if id == length));
        assert_eq!(app.picked_rows(), [RowId::Measure(length)]);
    }

    fn group_angles(app: &App, ids: [MarkupId; 2]) -> [f64; 2] {
        ids.map(|id| app.doc.as_ref().unwrap().session.measures().get(id).unwrap().group_angle)
    }

    fn group_lines(app: &App, ids: [MarkupId; 2]) -> [[markup_model::Pt; 2]; 2] {
        ids.map(|id| match app.doc.as_ref().unwrap().session.measures().get(id).unwrap().geometry {
            Geometry::Line { a, b } => [a, b],
            _ => panic!("expected a line"),
        })
    }

    fn group_handle(app: &App, handle: reshape::Handle) -> Pos2 {
        let selection = app.selection().unwrap();
        let g = app.doc.as_ref().unwrap().sheet_geometry(0).unwrap();
        let pos = reshape::handles(&selection, app.page_rects[&0], &g).into_iter().find(|(h, _, _)| *h == handle).unwrap().1;
        assert_eq!(app.handle_at(0, pos), Some(handle));
        pos
    }

    #[test]
    fn an_oriented_group_turn_wraps_on_a_rotated_sheet_and_undoes_as_one() {
        use markup_model::{Affine, Pt};
        let (Page { mut app, .. }, ids, _) = grouped_page();
        let start_angle = 170.0_f64.to_radians();
        let middle = Pt::new(275.0, 650.0);
        let doc = app.doc.as_mut().unwrap();
        doc.arrange.select_all();
        assert!(doc.arrange.rotate(1));
        app.page_rects.insert(0, Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)));
        for id in ids {
            let mut m = doc.session.measures().get(id).unwrap().transformed(&Affine::rotate_about(middle, start_angle));
            m.group_angle = start_angle;
            doc.session.apply(Command::ChangeMeasure(Box::new(m)));
        }
        app.pick(&[RowId::Measure(ids[0])]);
        let before = group_lines(&app, ids);
        let f = app.selection().unwrap().frame;
        assert!((f.width - 350.0).abs() < 1e-8 && (f.height - 100.0).abs() < 1e-8);
        assert!(f.to_user(f.width / 2.0, f.height / 2.0).dist(middle) < 1e-8);
        assert!(f.across.dist(Pt::new(start_angle.cos(), start_angle.sin())) < 1e-8);
        let screen = |app: &App, p: Pt| app.screen_point(0, (p.x as f32, p.y as f32)).unwrap();
        let body = screen(&app, middle);
        app.press_to_pick(0, body, false);
        app.click_to_pick(0, body, false);
        assert!(app.selection().unwrap().turning, "repeated click on the group body toggles handles");
        app.press_to_pick(0, body, false);
        app.click_to_pick(0, body, false);
        assert!(!app.selection().unwrap().turning);
        let handle = reshape::Handle::Corner(1);
        let pos = group_handle(&app, handle);
        app.press_to_pick(0, pos, false);
        app.click_to_pick(0, pos, false);
        assert!(app.selection().unwrap().turning, "clicking the outer handle also toggles");
        let pos = group_handle(&app, handle);
        let ray = app.pdf_point(0, pos).unwrap();
        let ray = Pt::new(f64::from(ray.0), f64::from(ray.1));
        app.start_select_drag(0, pos, false);
        assert!(matches!(app.drag, Some(Drag::Reshape(_))));
        for degrees in [15.0_f64, 40.0] {
            let pointer = screen(&app, Affine::rotate_about(middle, degrees.to_radians()).apply(ray));
            app.drag_reshape(pointer, false, false);
        }
        let after = group_lines(&app, ids);
        let angles = group_angles(&app, ids);
        assert_eq!(angles[0], angles[1]);
        assert!((angles[0] - (-150.0_f64).to_radians()).abs() < 1e-5, "{angles:?}");
        let expected = Affine::rotate_about(middle, 40.0_f64.to_radians());
        for (a, b) in after.into_iter().flatten().zip(before.into_iter().flatten()) {
            assert!(a.dist(expected.apply(b)) < 1e-3, "{a:?}");
        }
        let f = app.selection().unwrap().frame;
        assert!((f.width - 350.0).abs() < 1e-8 && (f.height - 100.0).abs() < 1e-8);
        app.drag = None;
        app.doc.as_mut().unwrap().session.end_merge();
        app.undo(false);
        assert_eq!(group_lines(&app, ids), before);
        assert_eq!(group_angles(&app, ids), [start_angle; 2]);
        app.undo(true);
        assert_eq!(group_lines(&app, ids), after);
        assert_eq!(group_angles(&app, ids), angles);
    }

    #[test]
    fn a_group_side_stretches_along_its_axes_then_the_gap_moves_the_whole_group() {
        use markup_model::{Affine, Pt};
        let (Page { mut app, .. }, ids, _) = grouped_page();
        let angle = 0.6;
        let doc = app.doc.as_mut().unwrap();
        for id in ids {
            let mut m = doc.session.measures().get(id).unwrap().transformed(&Affine::rotate_about(Pt::new(275.0, 650.0), angle));
            m.group_angle = angle;
            doc.session.apply(Command::ChangeMeasure(Box::new(m)));
        }
        app.pick(&[RowId::Measure(ids[0])]);
        let f = app.selection().unwrap().frame;
        let before = group_lines(&app, ids);
        let pos = group_handle(&app, reshape::Handle::Side(1));
        let ray = app.pdf_point(0, pos).unwrap();
        let ray = Pt::new(f64::from(ray.0), f64::from(ray.1));
        let (x, y) = f.to_box(ray);
        let end = f.to_user(2.0 * x, y);
        app.start_select_drag(0, pos, false);
        app.drag_reshape(at(end.x as f32, end.y as f32), false, false);
        let stretched = group_lines(&app, ids);
        let scale = Affine::scale_along(&f, f.origin, 2.0, 1.0);
        for (a, b) in stretched.into_iter().flatten().zip(before.into_iter().flatten()) {
            assert!(a.dist(scale.apply(b)) < 1e-3);
        }
        let resized = app.selection().unwrap().frame;
        assert!((resized.width - 700.0).abs() < 1e-3 && (resized.height - 100.0).abs() < 1e-3);
        assert_eq!(group_angles(&app, ids), [angle; 2]);
        app.drag = None;
        app.doc.as_mut().unwrap().session.end_merge();
        app.undo(false);
        assert_eq!(group_lines(&app, ids), before);
        app.undo(true);
        assert_eq!(group_lines(&app, ids), stretched);

        let body = resized.to_user(resized.width / 2.0, resized.height / 2.0);
        let from = at(body.x as f32, body.y as f32);
        app.press_to_pick(0, from, false);
        app.start_select_drag(0, from, false);
        let Some(Drag::MovePicked { from, .. }) = app.drag else { panic!("the gap is a body drag") };
        let delta = Pt::new(20.0, -10.0);
        app.move_picked(0, from, at((body.x + delta.x) as f32, (body.y + delta.y) as f32));
        for (a, b) in group_lines(&app, ids).into_iter().flatten().zip(stretched.into_iter().flatten()) {
            assert!(a.dist(b + delta) < 1e-3);
        }
        assert_eq!(group_angles(&app, ids), [angle; 2]);
    }

    #[test]
    fn real_markups_inside_the_group_frame_take_precedence_over_its_body() {
        let (Page { mut app, drawn, .. }, ids, _) = grouped_page();
        let geometry = Geometry::Line { a: markup_model::Pt::new(250.0, 650.0), b: markup_model::Pt::new(290.0, 650.0) };
        let line = crate::domain::MeasureMarkup::new(0, markup_model::MarkupKind::Line, geometry);
        let independent = line.id;
        app.doc.as_mut().unwrap().session.apply(Command::AddMeasure(Box::new(line)));
        let group = ids.map(RowId::Measure);
        app.pick(&group);

        // The same resolver drives hover and right-click. The gap still
        // targets the group, but both kinds of real markup win inside it.
        let hit = |point| select_hit(app.doc.as_ref().unwrap(), 0, app.page_rects[&0], point, 1.0, app.selection().as_ref());
        assert!(matches!(hit((245.0, 675.0)), Some(SelectHit::GroupBody(_))));
        assert!(matches!(hit((250.0, 650.0)), Some(SelectHit::Measure(id, _)) if id == independent));
        assert!(matches!(hit((325.0, 675.0)), Some(SelectHit::Drawing(uid)) if RowId::Drawing(uid) == drawn));
        assert!(matches!(hit((130.0, 700.0)), Some(SelectHit::Measure(id, _)) if id == ids[0]));

        let corner = at(250.0, 650.0);
        app.press_to_pick(0, corner, false);
        app.click_to_pick(0, corner, false);
        assert_eq!(app.picked_rows(), [RowId::Measure(independent)]);
        app.pick(&group);
        app.start_select_drag(0, corner, false);
        assert!(matches!(app.drag, Some(Drag::MeasureVertex { id, .. }) if id == independent));
        assert_eq!(app.picked_rows(), [RowId::Measure(independent)]);
    }

    #[test]
    fn an_intervening_member_edit_ends_a_merged_reshape_without_overwriting_it() {
        let (Page { mut app, .. }, ids, layer) = grouped_page();
        let before = group_lines(&app, ids);
        app.pick(&ids.map(RowId::Measure));
        let pos = group_handle(&app, reshape::Handle::Side(1));
        app.start_select_drag(0, pos, false);
        app.drag_reshape(pos + vec2(10.0, 0.0), false, false);
        app.drag_reshape(pos + vec2(20.0, 0.0), false, false);
        let stretched = group_lines(&app, ids);
        assert_ne!(stretched, before);

        let session = &mut app.doc.as_mut().unwrap().session;
        let mut edited = session.measures().get(ids[0]).unwrap().clone();
        edited.meta.name = "Edited during drag".to_owned();
        edited.style.width += 1.0;
        edited.layer = layer;
        session.apply(Command::ChangeMeasure(Box::new(edited.clone())));
        app.drag_reshape(pos + vec2(40.0, 0.0), false, false);
        assert!(app.drag.is_none());
        assert_eq!(app.doc.as_ref().unwrap().session.measures().get(ids[0]), Some(&edited));
        assert_eq!(group_lines(&app, ids), stretched);
        app.undo(false); // The independent edit has its own history step.
        assert_eq!(group_lines(&app, ids), stretched);
        app.undo(false); // Both prior reshape frames undo together.
        assert_eq!(group_lines(&app, ids), before);
    }

    #[test]
    fn a_group_handle_stops_when_a_member_becomes_protected() {
        let (Page { mut app, .. }, ids, layer) = grouped_page();
        app.pick(&[RowId::Measure(ids[0])]);
        let pos = group_handle(&app, reshape::Handle::Side(1));
        let before = group_lines(&app, ids);
        app.start_select_drag(0, pos, false);
        assert!(matches!(app.drag, Some(Drag::Reshape(_))));
        let session = &mut app.doc.as_mut().unwrap().session;
        let mut layers = session.layers().clone();
        layers.set_locked(layer, true);
        session.apply(Command::SetLayers(layers));
        assert!(app.selection().is_none());
        assert!(app.handle_at(0, pos).is_none());
        app.drag_reshape(pos + vec2(50.0, 0.0), false, false);
        assert!(app.drag.is_none());
        assert_eq!(group_lines(&app, ids), before);
    }

    #[test]
    fn alignment_moves_a_drawing_and_group_together_but_rejects_protected_members() {
        let (Page { mut app, drawn, .. }, [a, b], layer) = grouped_page();
        let doc = app.doc.as_mut().unwrap();
        let rows = [drawn, RowId::Measure(a), RowId::Measure(b)];
        let plan = |doc: &Doc| align::Plan::for_target(doc, 0, context::Target::Picked, &rows, None);
        let RowId::Drawing(uid) = drawn else { unreachable!() };
        let command = plan(doc).unwrap().command(&doc.session, 0, align::Operation::End, align::Reference::Page).unwrap();
        doc.session.apply(command);
        let positions = |doc: &Doc| (doc.session.markup(uid).unwrap().markup.points[0][0],
            [a, b].map(|id| doc.session.measures().get(id).unwrap().geometry.bounds().unwrap().min.x));
        assert_eq!(positions(doc), (550.0, [250.0, 550.0]));
        assert!(doc.session.undo());
        assert_eq!(positions(doc), (300.0, [100.0, 400.0]));
        let mut layers = doc.session.layers().clone();
        layers.set_locked(layer, true);
        doc.session.apply(Command::SetLayers(layers));
        assert!(plan(doc).is_none());
    }

    #[test]
    fn a_locked_or_hidden_member_blocks_selection_and_an_in_progress_move() {
        for hidden in [false, true] {
            let (Page { mut app, .. }, [length, arrow], layer) = grouped_page();
            let at_corner = at(100.0, 700.0);
            app.start_select_drag(0, at_corner, false);
            assert!(matches!(app.drag, Some(Drag::MovePicked { .. })));
            let session = &mut app.doc.as_mut().unwrap().session;
            let mut layers = session.layers().clone();
            if hidden { layers.set_visible(layer, false); } else { layers.set_locked(layer, true); }
            session.apply(Command::SetLayers(layers));
            assert!(app.picked_rows().is_empty());
            app.move_picked(0, (100.0, 700.0), at(120.0, 700.0));
            let session = &app.doc.as_ref().unwrap().session;
            for (id, x) in [(length, 100.0), (arrow, 400.0)] {
                assert_eq!(session.measures().get(id).unwrap().geometry.bounds().unwrap().min.x, x);
            }
            app.drag = None;
            app.start_select_drag(0, at_corner, false);
            assert!(app.drag.is_none(), "the visible member has no individual drag target");
            app.finish_box(0, (210.0, 710.0), (90.0, 690.0), false);
            assert!(app.picked_rows().is_empty());
            app.active_measure = Some(length);
            assert!(app.picked_rows().is_empty(), "a direct reveal cannot pick a protected group");
            app.settle_picked();
            assert!(app.active_measure.is_none());
        }
    }

    #[test]
    fn what_s_picked_out_stretches_and_turns_by_its_frame_as_one_step_each() {
        let Page { mut app, length, drawn, .. } = page();
        let close = |a: markup_model::Pt, x: f64, y: f64| (a.x - x).abs() < 1e-3 && (a.y - y).abs() < 1e-3;
        let ends = |app: &App| match app.doc.as_ref().unwrap().session.measures().get(match length { RowId::Measure(id) => id, _ => unreachable!() }).unwrap().geometry {
            Geometry::Line { a, b } => (a, b),
            _ => unreachable!(),
        };
        let corners = |app: &App| app.doc.as_ref().unwrap().session.markup(match drawn { RowId::Drawing(uid) => uid, _ => unreachable!() }).unwrap().markup.points.clone();
        app.pick(&[length, drawn]);
        // Round both, square to the sheet: 100 to 350 across, 650 to 700 up.
        let frame = app.selection().unwrap().frame;
        assert_eq!((frame.origin.x, frame.origin.y, frame.width, frame.height), (100.0, 650.0, 250.0, 50.0));

        // The right side's handle, taken a little off the frame and pulled
        // twice as far from the left: twice as wide, from the left.
        let handle = app.handle_at(0, at(362.0, 675.0)).expect("the right side's handle");
        app.start_reshape(0, at(362.0, 675.0), handle);
        app.drag_reshape(at(500.0, 675.0), false, false);
        app.drag_reshape(at(624.0, 675.0), false, false);
        let (a, b) = ends(&app);
        assert!(close(a, 100.0, 700.0) && close(b, 300.0, 700.0), "{a:?} {b:?}");
        let box_ = corners(&app);
        assert!((box_[0][0] - 500.0).abs() < 1e-3 && (box_[2][0] - 600.0).abs() < 1e-3, "the box moved and stretched with it: {box_:?}");
        app.drag = None;
        app.doc.as_mut().unwrap().session.end_merge();
        app.undo_step(false);
        assert!(close(ends(&app).1, 200.0, 700.0), "the whole drag undoes at once");

        // Turned a quarter anticlockwise about the middle, (225, 675).
        app.swap_handles();
        let handle = app.handle_at(0, at(350.0, 700.0) + vec2(8.5, -8.5)).expect("a corner's turning handle");
        app.start_reshape(0, at(350.0, 675.0), handle);
        app.drag_reshape(at(225.0, 800.0), false, false);
        let (a, b) = ends(&app);
        assert!(close(a, 200.0, 550.0) && close(b, 200.0, 650.0), "{a:?} {b:?}");
        assert_eq!(corners(&app).len(), 4, "the box keeps its corners, turned");
        // With Ctrl, a turn goes in steps of 15 degrees.
        app.drag_reshape(at(225.0 + 125.0 * 0.95, 675.0 + 125.0 * 0.31), true, false);
        let (a, _) = ends(&app);
        let angle = (a.y - 675.0).atan2(a.x - 225.0) - (700.0f64 - 675.0).atan2(100.0 - 225.0);
        let step = std::f64::consts::PI / 12.0;
        assert!(((angle / step).round() * step - angle).abs() < 1e-6, "turned a whole number of steps: {angle}");
    }

    #[test]
    fn a_click_picks_one_out_and_ctrl_click_adds_it_or_takes_it_back() {
        let Page { mut app, length, drawn, .. } = page();
        app.press_to_pick(0, at(150.0, 700.0), false);
        app.click_to_pick(0, at(150.0, 700.0), false);
        assert_eq!(app.picked_rows(), [length]);

        app.click_to_pick(0, at(325.0, 675.0), true);
        assert_eq!(app.picked_rows(), [length, drawn], "Ctrl-click adds");
        app.click_to_pick(0, at(325.0, 675.0), true);
        assert_eq!(app.picked_rows(), [length], "and Ctrl-click again takes it back out");

        // A plain click on one of several keeps them all, and swaps the
        // frame's handles for turning ones; another swaps them back.
        app.pick(&[length, drawn]);
        app.press_to_pick(0, at(150.0, 700.0), false);
        assert_eq!(app.picked_rows().len(), 2, "the press keeps the rest, in case it becomes a drag");
        app.click_to_pick(0, at(150.0, 700.0), false);
        assert_eq!(app.picked_rows(), [length, drawn]);
        assert!(app.selection().is_some_and(|s| s.turning), "turning handles");
        app.press_to_pick(0, at(150.0, 700.0), false);
        app.click_to_pick(0, at(150.0, 700.0), false);
        assert!(app.selection().is_some_and(|s| !s.turning), "and back to stretching ones");
        // A click on a handle swaps them too, and keeps what's picked out.
        let handle = at(100.0, 650.0) + vec2(-8.5, 8.5);
        assert!(app.handle_at(0, handle).is_some());
        app.press_to_pick(0, handle, false);
        app.click_to_pick(0, handle, false);
        assert!(app.selection().is_some_and(|s| s.turning));
        assert_eq!(app.picked_rows(), [length, drawn]);
        app.press_to_pick(0, handle, false);
        app.click_to_pick(0, handle, false);
        assert!(app.selection().is_some_and(|s| !s.turning));
        // Picked out afresh, it starts with stretching ones.
        app.swap_handles();
        app.press_to_pick(0, at(500.0, 100.0), false);
        app.click_to_pick(0, at(500.0, 100.0), false);
        app.press_to_pick(0, at(150.0, 700.0), false);
        app.click_to_pick(0, at(150.0, 700.0), false);
        assert_eq!(app.picked_rows(), [length]);
        assert!(app.selection().is_some_and(|s| !s.turning));

        app.press_to_pick(0, at(500.0, 100.0), false);
        app.click_to_pick(0, at(500.0, 100.0), false);
        assert!(app.picked_rows().is_empty(), "a click on bare page lets go of everything");
    }

    #[test]
    fn a_box_takes_what_is_inside_one_way_and_what_it_touches_the_other() {
        let Page { mut app, length, drawn, highlight } = page();
        // Round the length and the drawn box, not the highlight below them.
        app.finish_box(0, (50.0, 750.0), (400.0, 600.0), false);
        assert_eq!(app.picked_rows(), [length, drawn]);

        // A box over the right-hand end of the length and the corner of the
        // drawn box holds neither wholly...
        app.finish_box(0, (150.0, 750.0), (320.0, 690.0), false);
        assert!(app.picked_rows().is_empty(), "dragged rightwards it takes only what is wholly inside");
        // ...but touches both.
        app.finish_box(0, (320.0, 690.0), (150.0, 750.0), false);
        assert_eq!(app.picked_rows().len(), 2, "dragged leftwards it takes whatever it touches");

        // With Ctrl, a box adds to what is picked out.
        app.finish_box(0, (50.0, 520.0), (250.0, 490.0), true);
        assert_eq!(app.picked_rows(), [length, drawn, highlight]);
        // Without, it replaces it.
        app.finish_box(0, (50.0, 520.0), (250.0, 490.0), false);
        assert_eq!(app.picked_rows(), [highlight]);
    }

    #[test]
    fn a_drag_from_bare_page_draws_a_box_and_from_a_corner_moves_the_corner() {
        let Page { mut app, length, drawn, .. } = page();
        app.start_select_drag(0, at(500.0, 100.0), false);
        assert!(matches!(app.drag, Some(Drag::Pick { adding: false, .. })));
        app.drag = None;
        app.start_select_drag(0, at(150.0, 700.0), true);
        assert!(matches!(app.drag, Some(Drag::Pick { adding: true, .. })), "with Ctrl, even over something, it is a box that adds");
        app.drag = None;

        // A corner is still taken hold of by the Select tool.
        app.pick(&[length, drawn]);
        app.start_select_drag(0, at(100.0, 700.0), false);
        assert!(matches!(app.drag, Some(Drag::MeasureVertex { id, .. }) if RowId::Measure(id) == length));
        assert_eq!(app.picked_rows(), [length], "a corner is one measurement's alone");
        app.drag = None;

        // The body of one of several moves them all.
        app.pick(&[length, drawn]);
        app.start_select_drag(0, at(130.0, 700.0), false);
        assert!(matches!(app.drag, Some(Drag::MovePicked { .. })));
        assert_eq!(app.picked_rows().len(), 2);
    }

    #[test]
    fn ctrl_move_snaps_then_returns_to_raw_pointer_and_undoes_once() {
        let Page { mut app, drawn, .. } = page();
        let RowId::Drawing(uid) = drawn else { unreachable!() };
        app.viewer_rect = app.page_rects[&0];
        app.pick(&[drawn]);
        let start = at(325., 675.);
        app.start_select_drag(0, start, true);
        assert!(matches!(app.drag, Some(Drag::MovePicked { .. })));
        let ctx = egui::Context::default();
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let mut drag = |pos, modifiers, pressed| {
            let events = vec![egui::Event::ModifiersChanged(modifiers), egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers }];
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| app.update_drag(ui));
            out.textures_delta.clear();
            let [x, y] = app.doc.as_ref().unwrap().session.markup(uid).unwrap().markup.points[0];
            pos2(x, y)
        };
        let pointer = at(222., 669.);
        assert!(drag(pointer, ctrl, true).distance(pos2(200., 700.)) < 0.001);
        assert!(drag(pointer, Modifiers::NONE, true).distance(pos2(197., 694.)) < 0.001);
        assert!(drag(pointer, ctrl, true).distance(pos2(200., 700.)) < 0.001);
        assert!(drag(at(213., 669.), ctrl, true).distance(pos2(188., 700.)) < 0.001);
        assert!(drag(pointer, ctrl, false).distance(pos2(200., 700.)) < 0.001);
        app.undo(false);
        assert_eq!(app.doc.as_ref().unwrap().session.markup(uid).unwrap().markup.points[0], [300., 700.]);
    }

    #[test]
    fn everything_picked_out_moves_together_as_one_step() {
        let Page { mut app, length, drawn, highlight } = page();
        let (RowId::Measure(id), RowId::Drawing(uid), RowId::Note(note)) = (length, drawn, highlight) else { unreachable!() };
        app.pick(&[length, drawn, highlight]);
        app.drag = Some(Drag::MovePicked { sheet: 0, from: (150.0, 700.0), guides: None });
        app.move_picked(0, (150.0, 700.0), at(160.0, 710.0));
        app.move_picked(0, (160.0, 710.0), at(170.0, 720.0));
        app.doc.as_mut().unwrap().session.end_merge();

        let session = &app.doc.as_ref().unwrap().session;
        let bounds = session.measures().get(id).unwrap().geometry.bounds().unwrap();
        assert!((bounds.min.x - 120.0).abs() < 1e-3 && (bounds.min.y - 720.0).abs() < 1e-3, "{bounds:?}");
        let corner = session.markup(uid).unwrap().markup.points[0];
        assert!((corner[0] - 320.0).abs() < 1e-3 && (corner[1] - 720.0).abs() < 1e-3, "{corner:?}");
        assert_eq!(session.highlight(note).unwrap().hl.quads[0].left, 100.0, "a highlight stays with its text");

        app.undo(false);
        let session = &app.doc.as_ref().unwrap().session;
        assert_eq!(session.measures().get(id).unwrap().geometry.bounds().unwrap().min.x, 100.0, "one undo takes the whole move back");
        assert_eq!(session.markup(uid).unwrap().markup.points[0], [300.0, 700.0]);
    }

    #[test]
    fn everything_picked_out_is_deleted_together_and_comes_back_together() {
        let Page { mut app, length, drawn, highlight } = page();
        app.pick(&[length, drawn, highlight]);
        app.delete_picked();
        assert!(app.picked_rows().is_empty());
        let there = |app: &App| [length, drawn, highlight].map(|id| app.row_exists(id));
        assert_eq!(there(&app), [false; 3]);
        app.undo(false);
        assert_eq!(there(&app), [true; 3], "one undo brings all three back");
    }

    #[test]
    fn everything_on_the_page_can_be_picked_out_at_once() {
        let Page { mut app, .. } = page();
        app.pick_everything_on_page();
        assert_eq!(app.picked_rows().len(), 3);
    }
}
