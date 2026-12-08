//! The Quantities table for assistants - its rows, and its CSV written to a path.
//!
//! Rows come from the panel's own `quantity_rows` and `quantity_groups`, so the
//! grouping and order are what the user sees. The CSV is the panel's export
//! (`quantities_csv`), written next to its destination and moved into place, and
//! never over an existing file without `overwrite`. Neither changes the PDF.
//!
//! PATH: src/app/control/markups/table.rs
//! CONSUMED BY: src/app/control/markups.rs (quantities, export_csv)
use super::*;
use crate::control::markups::{Row, DEFAULT_ITEMS, MAX_ITEMS};
use crate::control::{text, Paging};
use std::io::Write;
use std::path::Path;

/// Checks an export path: absolute, `.csv`, in a folder that exists.
fn checked_csv_path(path: &str) -> Result<&Path, Error> {
    let path = Path::new(path);
    let is_csv = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"));
    if !path.is_absolute() || !is_csv {
        return Err(invalid("Use an absolute path ending in .csv"));
    }
    if !path.parent().is_some_and(|p| p.is_dir()) {
        return Err(invalid("The destination folder does not exist"));
    }
    Ok(path)
}

/// Writes `contents` beside `path` and moves it into place, so a reader never
/// sees half a file. Without `overwrite` it never replaces a file, even one
/// created while writing.
fn write_file(path: &Path, contents: &str, overwrite: bool) -> Result<(), Error> {
    let failed = |e: &dyn std::fmt::Display| Error::new(ErrorCode::Failed, format!("Could not write {}: {e}", path.display()));
    let folder = path.parent().unwrap();
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|e| failed(&e))?;
    file.write_all(contents.as_bytes()).map_err(|e| failed(&e))?;
    let written = match overwrite {
        true => file.persist(path).map(|_| ()),
        false => file.persist_noclobber(path).map(|_| ()),
    };
    written.map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::new(ErrorCode::NeedsConfirmation, "A file already exists there; set overwrite to true or choose another path")
        } else {
            failed(&e.error)
        }
    })
}

impl App {
    pub(super) fn quantity_table(&mut self, offset: u32, limit: Option<u32>) -> Result<Reply, Error> {
        let limit = limit.unwrap_or(DEFAULT_ITEMS);
        if limit == 0 || limit > MAX_ITEMS {
            return Err(invalid(format!("limit must be between 1 and {MAX_ITEMS}")));
        }
        self.control_measurements_ready()?;
        let doc = self.control_document()?;
        let rows: Vec<(String, crate::app::quantities::Row)> = self
            .quantity_groups(self.quantity_rows())
            .into_iter()
            .flat_map(|(group, rows)| rows.into_iter().map(move |row| (group.clone(), row)))
            .collect();
        let row = |at: usize| {
            let (group, row) = &rows[at];
            let quantities = row.result.as_ref().map(quantities_of).unwrap_or_default();
            let item = Row {
                group: group.clone(),
                id: row_name(row.id),
                kind: row.kind.label().to_lowercase(),
                page: doc.first_sheet_showing(row.page).map(|sheet| sheet as u32 + 1),
                name: row.name.clone(),
                label: row.label.clone(),
                author: row.author.clone(),
                measured: row.text.clone(),
                quantities,
            };
            (item, 1)
        };
        let (items, next_offset) = text::window(rows.len(), offset as usize, limit as usize, row)?;
        let total = rows.len();
        let note = next_offset.map(|end| text::continuation("quantities", "rows", offset as usize, end, total, "document"));
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: next_offset.is_some(), note };
        Ok(Reply::Quantities { rows: items, paging })
    }

    pub(super) fn export_quantity_csv(&mut self, path: &str, overwrite: bool) -> Result<Reply, Error> {
        let destination = checked_csv_path(path)?;
        self.control_measurements_ready()?;
        if destination.exists() && !overwrite {
            return Err(Error::new(ErrorCode::NeedsConfirmation, "A file already exists there; set overwrite to true or choose another path"));
        }
        let csv = self.quantities_csv();
        write_file(destination, &csv, overwrite)?;
        let rows = csv.lines().count().saturating_sub(1);
        Ok(Reply::Exported { path: destination.display().to_string(), rows })
    }
}
