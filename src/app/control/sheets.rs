//! Sheets area - list, label, turn, move, duplicate, insert and delete displayed pages.
//!
//! Runs `control::sheets::Request` on the UI thread. Sheet changes pick the named
//! sheets out and apply the `Arrangement` operation through `sheets_mut`, exactly as
//! the sheet view's menu and keys do, so the order's own undo history, the
//! one-sheet minimum and the save gates are the UI's. Labels go through the Session
//! as the page-label editor's do. Nothing is written to the file until saved.
//!
//! PATH: src/app/control/sheets.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Sheets`)
use super::*;
use crate::arrange::Arrangement;
use crate::control::sheets::{self as contract, Reply, DEFAULT_SHEETS, MAX_PICKED, MAX_SHEETS};
use crate::control::{text, Paging};

/// Longest page label, in bytes.
const MOST_LABEL: usize = 1024;
/// Largest blank sheet side, in PDF points (200 inches, the PDF limit).
const LARGEST_SIDE: f32 = 14_400.0;

impl App {
    pub(super) fn control_sheets(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        use contract::Request as R;
        let reply = match request {
            R::List { offset, limit } => self.list_sheets(offset, limit)?,
            R::SetLabel { page, label } => self.label_sheet(page, label)?,
            R::Rotate { pages, quarters } => {
                if quarters == 0 || !(-3..=3).contains(&quarters) {
                    return Err(invalid("quarters must be 1, 2 or 3, or -1 to -3 anticlockwise"));
                }
                self.arrange_sheets(&pages, |a| a.rotate(quarters), Some("Nothing to turn"))?
            }
            R::Move { pages, to } => {
                let sheets = self.control_document()?.arrange.len();
                if to == 0 || to as usize > sheets + 1 {
                    return Err(invalid(format!("to must be between 1 and {}", sheets + 1)));
                }
                // Dropping sheets back where they are changes nothing and is not an error.
                self.arrange_sheets(&pages, |a| a.move_selected(to as usize - 1), None)?
            }
            R::Duplicate { pages } => self.arrange_sheets(&pages, Arrangement::duplicate, Some("Nothing to duplicate"))?,
            R::InsertBlank { at, size } => self.insert_blank_sheet(at, size)?,
            R::Delete { pages, confirm } => {
                if !confirm {
                    let message = format!("Taking out {} sheets removes them from the order (undo with sheets undo); repeat with confirm: true", pages.len());
                    return Err(Error::new(ErrorCode::NeedsConfirmation, message));
                }
                self.arrange_sheets(&pages, Arrangement::delete, Some("At least one sheet must remain; take out fewer"))?
            }
            R::Undo => self.undo_sheet_change(false)?,
            R::Redo => self.undo_sheet_change(true)?,
        };
        Ok(api::Data::Sheets(reply))
    }

    fn list_sheets(&self, offset: u32, limit: Option<u32>) -> Result<Reply, Error> {
        let limit = limit.unwrap_or(DEFAULT_SHEETS);
        if limit == 0 || limit > MAX_SHEETS {
            return Err(invalid(format!("limit must be between 1 and {MAX_SHEETS}")));
        }
        let doc = self.control_document()?;
        let row = |at: usize| {
            let sheet = doc.arrange.sheets()[at];
            let page = sheet.page();
            let listed = contract::Sheet {
                page: at as u32 + 1,
                file_page: doc.in_file(page).then_some(page as u32 + 1),
                label: doc.session.page_labels().get(page).cloned().flatten(),
                size: arrange::sheet_size(doc, at).map_or([0.0, 0.0], |s| [s.x, s.y]),
                turns: sheet.turns(),
                rotation_quarters: doc.sheet_geometry(at).map(|g| g.rotation),
            };
            (listed, 1)
        };
        let total = doc.arrange.len();
        let (sheets, next_offset) = text::window(total, offset as usize, limit as usize, row)?;
        let note = next_offset.map(|end| text::continuation("list", "sheets", offset as usize, end, total, "document"));
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: next_offset.is_some(), note };
        Ok(Reply::Listed { sheets, paging })
    }

    fn label_sheet(&mut self, page: u32, label: Option<String>) -> Result<Reply, Error> {
        self.control_editable()?;
        let sheet = self.control_page(page)?;
        if label.as_ref().is_some_and(|label| label.len() > MOST_LABEL) {
            return Err(invalid("A page label may be at most 1024 bytes"));
        }
        let doc = self.doc.as_mut().unwrap();
        let file_page = doc.sheet_page(sheet).unwrap();
        let mut labels = doc.session.page_labels().to_vec();
        labels.resize(doc.sizes.len(), None);
        labels[file_page] = label;
        doc.session.apply(Command::SetPageLabels(labels));
        Ok(Reply::Labelled { page })
    }

    /// Picks out exactly these sheets, as clicking them would.
    fn pick_sheets(&mut self, pages: &[u32]) -> Result<(), Error> {
        if pages.is_empty() || pages.len() > MAX_PICKED {
            return Err(invalid(format!("Name between 1 and {MAX_PICKED} sheets")));
        }
        let mut sheets = Vec::with_capacity(pages.len());
        for &page in pages {
            let sheet = self.control_page(page)?;
            if sheets.contains(&sheet) {
                return Err(invalid(format!("Sheet {page} is named twice; name each sheet once")));
            }
            sheets.push(sheet);
        }
        let arrange = &mut self.doc.as_mut().unwrap().arrange;
        arrange.clear_selection();
        for sheet in sheets {
            arrange.click(sheet, true, false);
        }
        Ok(())
    }

    /// Picks the sheets out and applies one change to them, as the sheet view
    /// does. `refused` is the error when the change does nothing; `None` when
    /// doing nothing is a fine answer.
    fn arrange_sheets(&mut self, pages: &[u32], change: impl FnOnce(&mut Arrangement) -> bool, refused: Option<&str>) -> Result<Reply, Error> {
        self.control_editable()?;
        self.pick_sheets(pages)?;
        let mut changed = false;
        self.sheets_mut(|arrange| changed = change(arrange));
        match refused {
            Some(message) if !changed => Err(invalid(message)),
            _ => Ok(self.arranged()),
        }
    }

    fn insert_blank_sheet(&mut self, at: u32, size: [f32; 2]) -> Result<Reply, Error> {
        self.control_editable()?;
        let sheets = self.control_document()?.arrange.len();
        if at == 0 || at as usize > sheets + 1 {
            return Err(invalid(format!("at must be between 1 and {}", sheets + 1)));
        }
        if !size.iter().all(|side| side.is_finite() && (1.0..=LARGEST_SIDE).contains(side)) {
            return Err(invalid("Each side must be from 1 to 14400 PDF points"));
        }
        self.sheets_mut(|arrange| {
            arrange.insert_blank(at as usize - 1, size);
        });
        Ok(self.arranged())
    }

    fn undo_sheet_change(&mut self, redo: bool) -> Result<Reply, Error> {
        self.control_editable()?;
        if !self.undo_sheets(redo) {
            let what = if redo { "redo" } else { "undo" };
            return Err(invalid(format!("There is no sheet change to {what}")));
        }
        Ok(self.arranged())
    }

    /// The reply after a sheet change: what is picked out and how many sheets there are.
    fn arranged(&self) -> Reply {
        let arrange = &self.doc.as_ref().unwrap().arrange;
        let pages = arrange.selected().iter().map(|&at| at as u32 + 1).collect();
        Reply::Arranged { pages, sheets: arrange.len() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::control::sheets::Request;

    fn run(app: &mut App, request: Request) -> Result<Reply, Error> {
        let target = app.control_state().document;
        let response = app.execute_control(api::Request { command: api::Command::Sheets { request }, target })?;
        match response.data {
            Some(api::Data::Sheets(reply)) => Ok(reply),
            other => panic!("not a sheets reply: {other:?}"),
        }
    }

    fn order(app: &App) -> Vec<(usize, u8)> {
        app.doc.as_ref().unwrap().arrange.sheets().iter().map(|s| (s.page(), s.turns())).collect()
    }

    fn listed(app: &mut App) -> Vec<contract::Sheet> {
        match run(app, Request::List { offset: 0, limit: None }).unwrap() {
            Reply::Listed { sheets, .. } => sheets,
            other => panic!("not listed: {other:?}"),
        }
    }

    #[test]
    fn sheets_are_listed_and_labelled_on_their_file_page() {
        let (mut app, _) = app_with_a_document();
        assert!(matches!(run(&mut app, Request::SetLabel { page: 2, label: Some("A-101".into()) }).unwrap(), Reply::Labelled { page: 2 }));
        let sheets = listed(&mut app);
        assert_eq!(sheets.len(), 3);
        assert_eq!((sheets[1].file_page, sheets[1].label.as_deref(), sheets[1].size), (Some(2), Some("A-101"), [600.0, 800.0]));
        let long = "x".repeat(MOST_LABEL + 1);
        assert!(run(&mut app, Request::SetLabel { page: 1, label: Some(long) }).is_err());
        assert!(app.doc.as_mut().unwrap().session.undo(), "labels undo with markup edits");
        assert_eq!(listed(&mut app)[1].label, None);
    }

    #[test]
    fn turning_moving_and_duplicating_use_the_sheet_order_and_its_own_undo() {
        let (mut app, _) = app_with_a_document();
        let Reply::Arranged { pages, sheets } = run(&mut app, Request::Rotate { pages: vec![1], quarters: 1 }).unwrap() else { panic!() };
        assert_eq!((pages, sheets), (vec![1], 3));
        assert_eq!(order(&app), [(0, 1), (1, 0), (2, 0)]);
        run(&mut app, Request::Move { pages: vec![1], to: 4 }).unwrap();
        assert_eq!(order(&app), [(1, 0), (2, 0), (0, 1)]);
        let Reply::Arranged { pages, sheets } = run(&mut app, Request::Duplicate { pages: vec![1, 2] }).unwrap() else { panic!() };
        assert_eq!((pages, sheets), (vec![3, 4], 5));
        assert!(!app.doc.as_ref().unwrap().session.can_undo(), "sheet changes are not markup edits");
        run(&mut app, Request::Undo).unwrap();
        assert_eq!(order(&app), [(1, 0), (2, 0), (0, 1)]);
        run(&mut app, Request::Redo).unwrap();
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 5);
        assert!(run(&mut app, Request::Redo).is_err(), "nothing left to redo");
        assert!(run(&mut app, Request::Rotate { pages: vec![1], quarters: 4 }).is_err());
        assert!(run(&mut app, Request::Rotate { pages: vec![1, 1], quarters: 1 }).is_err(), "a sheet named twice");
        assert!(run(&mut app, Request::Move { pages: vec![9], to: 1 }).is_err());
    }

    #[test]
    fn blanks_and_deletions_keep_at_least_one_sheet_and_need_confirmation() {
        let (mut app, _) = app_with_a_document();
        let Reply::Arranged { pages, sheets } = run(&mut app, Request::InsertBlank { at: 2, size: [300.0, 400.0] }).unwrap() else { panic!() };
        assert_eq!((pages, sheets), (vec![2], 4));
        let blank = &listed(&mut app)[1];
        assert_eq!((blank.file_page, blank.size), (None, [300.0, 400.0]));
        assert!(run(&mut app, Request::InsertBlank { at: 2, size: [0.0, 400.0] }).is_err());
        let asked = run(&mut app, Request::Delete { pages: vec![2], confirm: false }).unwrap_err();
        assert_eq!(asked.code, ErrorCode::NeedsConfirmation);
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 4);
        run(&mut app, Request::Delete { pages: vec![2], confirm: true }).unwrap();
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 3);
        let every = Request::Delete { pages: vec![1, 2, 3], confirm: true };
        assert!(run(&mut app, every).unwrap_err().message.contains("At least one sheet"));
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 3);
    }

    #[test]
    fn saving_and_protection_gate_sheet_changes_but_not_the_list() {
        let (mut app, _) = app_with_a_document();
        app.lifecycle.start_save(true);
        assert_eq!(run(&mut app, Request::Rotate { pages: vec![1], quarters: 1 }).unwrap_err().code, ErrorCode::Busy);
        assert!(run(&mut app, Request::List { offset: 0, limit: None }).is_ok());
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().session.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
        assert_eq!(run(&mut app, Request::Duplicate { pages: vec![1] }).unwrap_err().code, ErrorCode::Busy);
        assert_eq!(app.doc.as_ref().unwrap().arrange.len(), 3);
        let no_target = app.execute_control(api::Request { command: api::Command::Sheets { request: Request::Undo }, target: None });
        assert_eq!(no_target.unwrap_err().code, ErrorCode::InvalidParameters);
    }
}
