//! Markup deletion, selection and copying by id.
//!
//! Delete removes measurements, shapes, highlights and imported drawings as one
//! undo step, refusing anything on a hidden or locked layer. Select picks items
//! out for the user exactly as the page and the Quantities table do, and can
//! scroll to the first; it is not a document edit. Copy puts items on the
//! clipboard as Ctrl+C does (`copying::copied_rows`), for the content area's paste.
//!
//! PATH: src/app/control/markups/manage.rs
//! CONSUMED BY: src/app/control/markups.rs (delete, select, copy)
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
