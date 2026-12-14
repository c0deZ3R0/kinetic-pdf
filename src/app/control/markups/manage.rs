//! Markup alignment, grouping, deletion, selection and copying by id or selection.
//!
//! Delete removes measurements, shapes, highlights and imported drawings as one
//! undo step, refusing anything on a hidden or locked layer. Select picks items
//! out for the user exactly as the page and the Quantities table do, and can
//! scroll to the first; it is not a document edit. Copy puts items on the
//! clipboard as Ctrl+C does (`copying::copied_rows`), for the content area's paste.
//!
//! PATH: src/app/control/markups/manage.rs
//! CONSUMED BY: src/app/control/markups.rs
use super::*;
use crate::control::markups::MAX_IDS;

/// Checked removal commands and the canonical ids they remove, in request order.
pub(super) struct Removals {
    pub(super) commands: Vec<Command>,
    pub(super) ids: Vec<String>,
}

impl App {
    /// Rows for ids, each named once, in the order given.
    pub(super) fn rows_of(&self, ids: &[String]) -> Result<Vec<RowId>, Error> {
        if ids.is_empty() || ids.len() > MAX_IDS {
            return Err(invalid(format!("Give between 1 and {MAX_IDS} ids")));
        }
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let row = self.row_of(id)?;
            if rows.contains(&row) {
                return Err(invalid(format!("{id} is listed twice; name each item once")));
            }
            rows.push(row);
        }
        Ok(rows)
    }

    pub(super) fn removals(&self, ids: &[String]) -> Result<Removals, Error> {
        let rows = self.rows_of(ids)?;
        let mut commands = Vec::with_capacity(rows.len());
        for (row, id) in rows.iter().zip(ids) {
            let command = match *row {
                RowId::Measure(measure) => {
                    self.editable_measure(id)?;
                    Command::RemoveMeasure(measure)
                }
                RowId::Note(uid) | RowId::Drawing(uid) => Command::Remove(uid),
            };
            commands.push(command);
        }
        Ok(Removals { commands, ids: rows.into_iter().map(row_name).collect() })
    }

    pub(super) fn align_markups(&mut self, ids: Vec<String>, page: u32, mode: contract::Alignment, reference: contract::AlignReference, key: Option<String>, validate: bool) -> Result<Reply, Error> {
        use crate::app::{align::{Operation as Op, Plan, Reference}, context::Target};
        use contract::{Alignment::*, AlignReference as Ref};
        self.control_editable()?;
        let sheet = self.control_page(page)?;
        let mut rows = self.rows_of(&ids)?;
        let doc = self.control_document()?;
        for index in 0..rows.len() {
            if let RowId::Measure(id) = rows[index] {
                for peer in doc.session.group_members(id) {
                    let row = RowId::Measure(peer);
                    if !rows.contains(&row) { rows.push(row); }
                    check_batch(rows.len(), MAX_IDS)?;
                }
            }
        }
        let (axis, op) = match mode {
            Left => (0, Op::Start), CenterX => (0, Op::Centre), Right => (0, Op::End),
            Top => (1, Op::Start), CenterY => (1, Op::Centre), Bottom => (1, Op::End),
            DistributeHorizontal => (0, Op::Distribute), DistributeVertical => (1, Op::Distribute),
        };
        let key = key.map(|name| self.row_of(&name)).transpose()?;
        let reference = match reference {
            Ref::Page if key.is_none() => Reference::Page,
            Ref::Selection if key.is_none() => Reference::Selection,
            Ref::Key if op != Op::Distribute && key.is_some_and(|k| rows.contains(&k)) => Reference::Key,
            _ => return Err(invalid("Supply key_id only for key alignment and include it among the targets")),
        };
        let plan = Plan::for_target(doc, sheet, Target::Picked, &rows, key)
            .ok_or_else(|| invalid("Use editable shapes or drawings on the requested sheet"))?;
        let min = if op == Op::Distribute { 3 } else if reference == Reference::Page { 1 } else { 2 };
        if plan.object_count() < min { return Err(invalid(format!("Need at least {min} objects; a group counts as one"))); }
        let command = plan.command(&doc.session, axis, op, reference);
        if validate { return Ok(checks(ids.len(), &[])); }
        let Some(command) = command else { return Ok(Reply::Edited { ids: vec![] }); };
        self.doc.as_mut().unwrap().session.apply(command);
        Ok(Reply::Edited { ids: rows.into_iter().map(row_name).collect() })
    }

    pub(super) fn group_markups(&mut self, ids: Vec<String>, grouping: bool) -> Result<Reply, Error> {
        self.control_editable()?;
        let rows = self.rows_of(&ids)?;
        let mut requested = Vec::new();
        for (row, name) in rows.into_iter().zip(&ids) {
            let RowId::Measure(id) = row else { return Err(invalid("Only editable modern markups can be grouped or ungrouped")); };
            self.editable_measure(name)?;
            requested.push(id);
        }
        let session = &mut self.doc.as_mut().unwrap().session;
        let command = if grouping { session.group_command(&requested) } else { session.ungroup_command(&requested) }
            .ok_or_else(|| invalid("Use two distinct objects to group or a grouped member to ungroup. All members must be editable on one page."))?;
        // Include implicit peers in the reply even when ungrouping by one member.
        let mut members = std::collections::BTreeSet::new();
        for id in requested {
            if members.contains(&id) { continue; }
            if grouping { members.insert(id); }
            members.extend(session.group_members(id));
            check_batch(members.len().max(1), MAX_IDS)?;
        }
        let ids = members.into_iter().map(|id| id.to_nm()).collect();
        session.apply(command);
        Ok(if grouping { Reply::Grouped { ids } } else { Reply::Ungrouped { ids } })
    }

    pub(super) fn delete_markups(&mut self, ids: Vec<String>) -> Result<Reply, Error> {
        self.control_editable()?;
        let removal = self.removals(&ids)?;
        self.doc.as_mut().unwrap().session.apply(Command::Batch(removal.commands));
        Ok(Reply::Deleted { ids: removal.ids })
    }

    pub(super) fn select_markups(&mut self, ids: Vec<String>, reveal: bool) -> Result<Reply, Error> {
        self.control_idle()?;
        let rows = self.rows_of(&ids)?;
        self.pick(&rows);
        let picked = self.picked_rows();
        if reveal {
            if let Some(&first) = picked.first() {
                self.reveal_row(first);
            }
        }
        Ok(Reply::Selected { ids: picked.into_iter().map(row_name).collect() })
    }

    /// Copies the items to the clipboard, refusing any a copy would leave out.
    pub(super) fn copy_markups(&mut self, ids: Vec<String>) -> Result<Reply, Error> {
        self.control_idle()?;
        let rows = self.rows_of(&ids)?;
        let session = &self.control_document()?.session;
        let page_of = |row: RowId| match row {
            RowId::Measure(id) => session.measures().get(id).map(|m| m.page as usize),
            RowId::Drawing(uid) => session.markup(uid).filter(|e| !e.markup.points.is_empty()).map(|e| e.markup.page),
            RowId::Note(_) => None,
        };
        let mut page = None;
        for (&row, id) in rows.iter().zip(&ids) {
            let Some(on) = page_of(row) else {
                return Err(Error::new(ErrorCode::Unsupported, format!("{id} cannot be copied: highlights and drawings the file holds have no points of their own")));
            };
            if *page.get_or_insert(on) != on {
                return Err(invalid(format!("{id} is on another page; copy one page's items at a time")));
            }
        }
        let copied = self.copied_rows(&rows).ok_or_else(|| Error::new(ErrorCode::Failed, "Nothing could be copied from that page"))?;
        self.hold(copied);
        Ok(Reply::Copied { ids: rows.into_iter().map(row_name).collect() })
    }

    /// Scrolls the viewer so a row's item is in view.
    fn reveal_row(&mut self, row: RowId) {
        let Some(doc) = self.doc.as_ref() else { return };
        let place = match row {
            RowId::Measure(id) => doc.session.measures().get(id).and_then(|m| Some((m.page as usize, super::list::extent_box(m)?))),
            RowId::Note(uid) => doc.session.highlight(uid).and_then(|e| Some((e.hl.page, *e.hl.quads.first()?))),
            RowId::Drawing(uid) => doc.session.markup(uid).map(|e| (e.markup.page, e.markup.bounds)),
        };
        if let Some((page, bounds)) = place {
            self.scroll_to_box(page, &bounds);
        }
    }
}
