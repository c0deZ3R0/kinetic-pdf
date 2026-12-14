//! Align and space editable objects in displayed sheet axes, independent of zoom.
//!
//! PATH: src/app/align.rs
//! CONSUMED BY: pages.rs selection menu, control/markups and drag.rs smart guides.

mod guides;
pub(super) use guides::{snap_move, Guides};

use super::*;
use markup_model::{Pt, Rect as Bounds};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reference { Selection, Page, Key }

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation { Start, Centre, End, Distribute }

struct Object {
    rows: Vec<RowId>,
    bounds: Bounds,
}

pub(super) struct Plan {
    objects: Vec<Object>,
    page: Bounds,
    axes: [Pt; 2],
    key: Option<usize>,
}

fn markup_bounds(session: &Session, m: &markup_model::Markup) -> Option<Bounds> {
    let mut b = m.geometry.bounds()?;
    if let Some(marker) = session.measures().compiled_count_marker(m.id) {
        let local = marker.bounds(m.style.width);
        b = Bounds { min: b.min + local.min, max: b.max + local.max };
    }
    // Only grouped callouts move their arrow tip.
    if m.group_id.is_some() {
        if let Some(tip) = m.extras.text.as_ref().and_then(|t| t.callout) {
            b = b.union(Bounds::from_corners(tip, tip));
        }
    }
    Some(b)
}

fn drawing_bounds(m: &Markup) -> Option<Bounds> {
    let corners = crate::markup::box_corners(m.kind, &m.points);
    let points = corners.as_ref().map_or(m.points.as_slice(), |c| c.as_slice());
    let pts: Vec<_> = points.iter().map(|&[x, y]| Pt::new(x.into(), y.into())).collect();
    Bounds::around(&pts)
}

impl Plan {
    pub(super) fn for_target(doc: &Doc, sheet: usize, target: context::Target, picked: &[RowId], key: Option<RowId>) -> Option<Self> {
        if !doc.session.can_edit() { return None; }
        let single;
        let rows = match target {
            context::Target::Picked => picked,
            context::Target::Measurement(id) => { single = [RowId::Measure(id)]; &single }
            context::Target::Drawing(uid) => { single = [RowId::Drawing(uid)]; &single }
            _ => return None,
        };
        let page = doc.sheet_page(sheet)?;
        let g = doc.sheet_geometry(sheet)?;
        let corner = |x, y| { let [x, y] = g.from_view_f64(x, y); Pt::new(x, y) };
        let origin = corner(0.0, 0.0);
        let across = corner(1.0, 0.0) - origin;
        let down = corner(0.0, 1.0) - origin;
        let size = Pt::new(across.len(), down.len());
        if !(size.x > 0.0 && size.y > 0.0) { return None; }
        let axes = [across * (1.0 / size.x), down * (1.0 / size.y)];
        let view = |p: Pt| Pt::new((p - origin).dot(axes[0]), (p - origin).dot(axes[1]));
        let mut objects: Vec<Object> = Vec::new();
        let mut groups = HashMap::new();
        let session = &doc.session;
        for &row in rows {
            let (bounds, group) = match row {
                RowId::Measure(id) => {
                    let m = session.measures().get(id)?;
                    if m.page as usize != page || !session.layers().is_editable(m) { return None; }
                    (markup_bounds(session, m)?, m.group_id)
                }
                RowId::Drawing(uid) => {
                    let m = &session.markup(uid)?.markup;
                    if m.page != page || m.key.is_some() { return None; }
                    (drawing_bounds(m)?, None)
                }
                RowId::Note(_) => return None,
            };
            if !bounds.min.is_finite() || !bounds.max.is_finite() { return None; }
            let bounds = Bounds::from_corners(view(bounds.min), view(bounds.max));
            let index = group.map_or(objects.len(), |id| *groups.entry(id).or_insert(objects.len()));
            if let Some(object) = objects.get_mut(index) {
                object.bounds = object.bounds.union(bounds);
                object.rows.push(row);
            } else {
                objects.push(Object { rows: vec![row], bounds });
            }
        }
        if objects.is_empty() { return None; }
        for index in groups.into_values() {
            let members = &objects[index].rows;
            let RowId::Measure(id) = members[0] else { return None };
            if session.group_members(id).len() != members.len() { return None; }
        }
        let key = key.and_then(|row| objects.iter().position(|o| o.rows.contains(&row)));
        Some(Self { objects, page: Bounds::from_corners(Pt::new(0.0, 0.0), size), axes, key })
    }

    pub(super) fn object_count(&self) -> usize { self.objects.len() }

    pub(super) fn command(&self, session: &Session, axis: usize, op: Operation, reference: Reference) -> Option<Command> {
        let span = |b: Bounds| if axis == 0 { (b.min.x, b.max.x) } else { (b.min.y, b.max.y) };
        let selection = self.objects.iter().map(|o| o.bounds).reduce(|a, b| a.union(b))?;
        let target = match reference {
            Reference::Page => self.page,
            Reference::Key if op == Operation::Distribute => return None,
            Reference::Key => self.objects[self.key?].bounds,
            Reference::Selection => selection,
        };
        let (start, end) = span(target);
        let mut items: Vec<_> = self.objects.iter().map(|o| (o, span(o.bounds))).collect();
        let mut cursor = start;
        let mut gap = 0.0;
        if op == Operation::Distribute {
            if items.len() < 3 { return None; }
            items.sort_by(|(_, (a, b)), (_, (c, d))| (a + b).total_cmp(&(c + d)));
            let widths: f64 = items.iter().map(|(_, (a, b))| b - a).sum();
            gap = (end - start - widths) / (items.len() - 1) as f64;
            // An overlap can reverse the order of smaller objects. Fall back to
            // even centre spacing between the two outer centres in that case.
            if gap < 0.0 {
                for (_, (lo, hi)) in &mut items {
                    *lo = (*lo + *hi) * 0.5;
                    *hi = *lo;
                }
                let (_, (first, _)) = items.first().copied()?;
                let (_, (last, _)) = items.last().copied()?;
                cursor = first;
                gap = (last - first) / (items.len() - 1) as f64;
            }
        }
        let mut commands = Vec::new();
        for (object, (lo, hi)) in items {
            let offset = match op {
                Operation::Start => start - lo,
                Operation::Centre => (start + end - lo - hi) * 0.5,
                Operation::End => end - hi,
                Operation::Distribute => {
                    let offset = cursor - lo;
                    cursor += hi - lo + gap;
                    offset
                }
            };
            if !offset.is_finite() { return None; }
            if offset.abs() < 1e-7 { continue; }
            let delta = self.axes[axis] * offset;
            for &row in &object.rows {
                commands.push(match row {
                    RowId::Measure(id) => picked::translate(session.measures().get(id)?, delta),
                    RowId::Drawing(uid) => Command::MoveMarkup { uid, by: [delta.x as f32, delta.y as f32] },
                    RowId::Note(_) => return None,
                });
            }
        }
        (!commands.is_empty()).then_some(Command::Batch(commands))
    }

    pub(super) fn menu(&self, ui: &mut Ui, session: &Session, opening: bool) -> Option<Command> {
        let mut result = None;
        let id = ui.make_persistent_id("align-reference");
        if opening { ui.data_mut(|d| d.remove::<Reference>(id)); }
        let many = self.objects.len() > 1;
        let config = egui::containers::menu::MenuConfig::default().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let menu = egui::containers::menu::SubMenuButton::new(if many { "Align and distribute" } else { "Align to page" });
        menu.config(config).ui(ui, |ui| {
            let mut reference = if many { ui.data(|d| d.get_temp(id)).unwrap_or(Reference::Selection) } else { Reference::Page };
            if many {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut reference, Reference::Selection, "Selection");
                    ui.selectable_value(&mut reference, Reference::Page, "Page");
                    if self.key.is_some() {
                        ui.selectable_value(&mut reference, Reference::Key, "Key object").on_hover_text("Keep the right-clicked object fixed");
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, reference));
                ui.separator();
            }
            for (axis, labels) in [["Align left", "Centre horizontally", "Align right", "Distribute horizontally"],
                                   ["Align top", "Centre vertically", "Align bottom", "Distribute vertically"]].iter().enumerate() {
                ui.horizontal(|ui| {
                    for (op, label) in [Operation::Start, Operation::Centre, Operation::End, Operation::Distribute].into_iter().zip(labels) {
                        if op == Operation::Distribute {
                            if self.objects.len() < 3 || reference == Reference::Key { continue; }
                            ui.separator();
                        }
                        if icon_button(ui, axis, op, label) {
                            result = self.command(session, axis, op, reference);
                            ui.close();
                        }
                    }
                });
            }
        });
        result
    }
}

fn icon_button(ui: &mut Ui, axis: usize, op: Operation, label: &str) -> bool {
    let response = ui.add_sized([40.0, 30.0], egui::Button::new("")).on_hover_text(label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let ink = ui.style().interact(&response).fg_stroke.color;
    let at = |x, y| response.rect.center() + if axis == 0 { vec2(x, y) } else { vec2(y, x) };
    let bar = |a, b, y: f32| ui.painter().rect_filled(Rect::from_two_pos(at(a, y - 2.0), at(b, y + 2.0)), 1.0, ink);
    if op == Operation::Distribute {
        for x in [-8.0, 0.0, 8.0] {
            ui.painter().rect_filled(Rect::from_two_pos(at(x - 1.5, -6.0), at(x + 1.5, 6.0)), 1.0, ink);
        }
    } else {
        let side = match op { Operation::Start => -1.0, Operation::End => 1.0, _ => 0.0 };
        let x = 9.0 * side;
        ui.painter().line_segment([at(x, -9.0), at(x, 9.0)], Stroke::new(1.3, ink));
        for (width, y) in [(14.0, -4.0), (9.0, 4.0)] {
            let left = (6.0 - width * 0.5) * side - width * 0.5;
            bar(left, left + width, y);
        }
    }
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::{Geometry, Markup, MarkupKind};

    fn fixture(rotation: u8) -> (App, [RowId; 4]) {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        doc.geometry[0] = Some(PageGeometry { rotation, bounds: PdfBox { left: 20.0, bottom: 30.0, right: 620.0, top: 830.0 } });
        let rows = [(50.0, 20.0), (80.0, 10.0), (120.0, 60.0), (350.0, 40.0)].map(|(x, width)| {
            let m = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(x, x), b: Pt::new(x + width, x) });
            let row = RowId::Measure(m.id);
            doc.session.apply(Command::AddMeasure(Box::new(m)));
            row
        });
        (app, rows)
    }

    fn positions(doc: &Doc, rows: [RowId; 4]) -> [Pt; 4] {
        rows.map(|r| {
            let RowId::Measure(id) = r else { unreachable!() };
            doc.session.measures().get(id).unwrap().geometry.bounds().unwrap().min
        })
    }

    #[test]
    fn distributed_group_keeps_its_spacing_in_one_undo_step() {
        let (mut app, rows) = fixture(0);
        let doc = app.doc.as_mut().unwrap();
        let [RowId::Measure(a), RowId::Measure(b), ..] = rows else { unreachable!() };
        doc.session.apply(doc.session.group_command(&[a, b]).unwrap());
        let before = positions(doc, rows);
        assert!(Plan::for_target(doc, 0, context::Target::Picked, &rows[1..], None).is_none());
        let plan = Plan::for_target(doc, 0, context::Target::Picked, &rows, None).unwrap();
        doc.session.apply(plan.command(&doc.session, 0, Operation::Distribute, Reference::Selection).unwrap());
        assert_eq!(positions(doc, rows).map(|p| p.x), [50.0, 80.0, 190.0, 350.0]);
        assert!(doc.session.undo());
        assert_eq!(positions(doc, rows), before);
        doc.session.apply(plan.command(&doc.session, 1, Operation::Distribute, Reference::Page).unwrap());
        assert_eq!(positions(doc, rows).map(|p| p.y), [30.0, 60.0, 445.0, 830.0]);
        assert!(doc.session.undo());
        assert_eq!(positions(doc, rows), before);
    }

    #[test]
    fn page_alignment_uses_rotated_crop_edges_and_noop_has_no_command() {
        for rotation in 0..4 {
            let (mut app, rows) = fixture(rotation);
            let doc = app.doc.as_mut().unwrap();
            let plan = |doc: &Doc| Plan::for_target(doc, 0, context::Target::Picked, &rows, None).unwrap();
            let before = positions(doc, rows);
            doc.session.apply(plan(doc).command(&doc.session, 0, Operation::Start, Reference::Page).unwrap());
            let aligned = plan(doc);
            assert!(aligned.objects.iter().all(|o| o.bounds.min.x.abs() < 1e-7));
            assert!(aligned.command(&doc.session, 0, Operation::Start, Reference::Page).is_none());
            assert!(doc.session.undo());
            assert_eq!(positions(doc, rows), before);
            doc.session.apply(plan(doc).command(&doc.session, 1, Operation::Centre, Reference::Page).unwrap());
            let centred = plan(doc);
            assert!(centred.objects.iter().all(|o| (o.bounds.center().y - centred.page.center().y).abs() < 1e-7));
            assert!(doc.session.undo());
            assert_eq!(positions(doc, rows), before);
        }
    }
}
