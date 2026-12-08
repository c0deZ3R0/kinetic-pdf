//! Markups area - read, place, edit, reshape, delete and select markups and measurements.
//!
//! Runs `control::markups::Request` on the UI thread through the same Session
//! commands and guards as the UI: edits need an editable document, refuse items on
//! hidden or locked layers, keep undo (one step per batch) and never touch PDFium.
//! Placement, preview and commit share one core (`place`); `place` also traces
//! areas from vector shapes (`trace`). Ids are measurement ids (`KPDF-...`), or
//! numbers for highlights and drawings held the older way (`older`).
//!
//! PATH: src/app/control/markups.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Markups`, the window's draft),
mod anchor;
mod edit;
mod list;
mod manage;
mod older;
mod place;
mod preview;
mod table;
mod trace;
#[cfg(test)]
mod tests;

use super::*;
use crate::app::quantities::RowId;
use crate::control::markups::{self as contract, Check, Reply, Traced};

pub(super) use preview::Draft;

/// One edit, placement or geometry change that failed, by its position in the batch.
pub(super) type Failure = (usize, Error);

/// An item kind as the contract names it: `area`, `count`, `box`, `text`, ...
fn kind_name(kind: markup_model::MarkupKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|name| name.as_str().map(str::to_lowercase))
        .unwrap_or_default()
}

/// Model quantities as the contract carries them.
fn quantities_of(q: &markup_model::Quantities) -> contract::Quantities {
    contract::Quantities {
        length_m: q.length_m,
        area_m2: q.area_m2,
        perimeter_m: q.perimeter_m,
        volume_m3: q.volume_m3,
        count: q.count,
        angle_deg: q.angle_deg,
        radius_m: q.radius_m,
        diameter_m: q.diameter_m,
        uncalibrated: q.uncalibrated,
    }
}

/// A row id as the contract carries it; also used by the content area.
pub(super) fn row_name(row: RowId) -> String {
    match row {
        RowId::Measure(id) => id.to_nm(),
        RowId::Note(uid) | RowId::Drawing(uid) => uid.to_string(),
    }
}

/// Checks a batch's size before any item is looked at.
fn check_batch(count: usize, most: usize) -> Result<(), Error> {
    if count == 0 || count > most {
        return Err(invalid(format!("Give between 1 and {most} items")));
    }
    Ok(())
}

/// Every item's result in request order, for a `validate_only` reply.
pub(super) fn checks(count: usize, failures: &[Failure]) -> Reply {
    checks_traced(count, failures, Vec::new())
}

/// As `checks`, with what each valid item placed from vector shapes would make.
fn checks_traced(count: usize, failures: &[Failure], traced: Vec<Traced>) -> Reply {
    let mut traced = traced.into_iter().peekable();
    let items = (0..count)
        .map(|index| {
            let error = failures.iter().find(|(at, _)| *at == index).map(|(_, e)| e.message.clone());
            let traced = traced.next_if(|t| t.index == index).filter(|_| error.is_none());
            Check { index, error, traced }
        })
        .collect();
    Reply::Validated { valid: failures.is_empty(), items }
}

/// One error for a whole failed batch, naming each failing item. It keeps the
/// items' own code when they share one, so `busy` still means "retry".
pub(super) fn batch_failure(verb: &str, count: usize, failures: Vec<Failure>) -> Error {
    const LISTED: usize = 20;
    let code = failures[0].1.code.clone();
    let shared = failures.iter().all(|(_, e)| e.code == code);
    let mut message = format!("{} of {count} items failed; nothing was {verb}.", failures.len());
    for (index, error) in failures.iter().take(LISTED) {
        message.push_str(&format!(" Item {index}: {}", error.message));
    }
    if failures.len() > LISTED {
        message.push_str(" Run with validate_only for the rest.");
    }
    let code = if shared { code } else { ErrorCode::InvalidParameters };
    Error::new(code, message)
}

impl App {
    pub(super) fn control_markups(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        use contract::Request as R;
        let reply = match request {
            R::List { page, region, layer, kinds, preset, label, vertices, totals, offset, limit } => {
                let filter = list::Filter { page, region, layer, kinds, preset, label };
                self.list_markups(filter, vertices, totals, offset, limit)?
            }
            R::Place { items, validate_only } => self.place_markups(items, validate_only)?,
            R::Edit { items, validate_only } => self.edit_markups(items, validate_only)?,
            R::Reshape { items, validate_only } => self.reshape_markups(items, validate_only)?,
            R::Delete { ids } => self.delete_markups(ids)?,
            R::Select { ids, reveal } => self.select_markups(ids, reveal)?,
            R::Copy { ids } => self.copy_markups(ids)?,
            R::Quantities { offset, limit } => self.quantity_table(offset, limit)?,
            R::ExportCsv { path, overwrite } => self.export_quantity_csv(&path, overwrite)?,
            R::Preview { item } => self.preview_markup(item)?,
            R::Commit { preview } => self.commit_markup(&preview)?,
            R::Discard => self.discard_markup(),
        };
        Ok(api::Data::Markups(reply))
    }

    /// Places every item as one undo step, or none of them. Also places pins for
    /// the pins area, so both share one placement core.
    pub(super) fn place_markups(&mut self, items: Vec<contract::Placement>, validate_only: bool) -> Result<Reply, Error> {
        check_batch(items.len(), contract::MAX_BATCH)?;
        let vertices: usize = items.iter().map(|item| item.anchor.vertex_count()).sum();
        if vertices > contract::MAX_VERTICES {
            return Err(invalid(format!("A batch may have at most {} vertices; split it", contract::MAX_VERTICES)));
        }
        self.control_measurements()?;
        let outlines = self.trace_items(&items)?;
        let traced_vertices: usize = outlines.iter().flatten().flatten().map(trace::Outlines::vertices).sum();
        if vertices + traced_vertices > contract::MAX_VERTICES {
            return Err(invalid(format!("The shapes trace to {traced_vertices} vertices, more than a batch takes ({}); place fewer per batch", contract::MAX_VERTICES)));
        }
        let mut failures = Vec::new();
        let mut planned = Vec::new();
        let mut positions = Vec::new();
        let mut traced = Vec::new();
        for ((index, item), outlines) in items.iter().enumerate().zip(outlines) {
            let plans = match outlines {
                None => self.plan_placement(item).map(|plan| vec![plan]),
                Some(Ok(outlines)) => self.plan_traced(index, item, &outlines).map(|(plans, summary)| {
                    traced.push(summary);
                    plans
                }),
                Some(Err(error)) => Err(error),
            };
            match plans {
                Ok(plans) => {
                    positions.extend(std::iter::repeat_n(index, plans.len()));
                    planned.extend(plans);
                }
                Err(error) => failures.push((index, error)),
            }
        }
        let staged = match self.stage_placements(planned) {
            Ok(staged) => Some(staged),
            Err(errors) => {
                failures.extend(errors.into_iter().map(|(at, error)| (positions[at], error)));
                None
            }
        };
        failures.sort_by_key(|(index, _)| *index);
        if validate_only {
            return Ok(checks_traced(items.len(), &failures, traced));
        }
        let Some(staged) = staged.filter(|_| failures.is_empty()) else {
            return Err(batch_failure("placed", items.len(), failures));
        };
        let ids = self.apply_staged(staged);
        for summary in &mut traced {
            let made = positions.iter().zip(&ids).filter(|(at, _)| **at == summary.index);
            summary.ids = made.map(|(_, id)| id.clone()).collect();
        }
        Ok(Reply::Placed { ids, traced })
    }

    /// The row an id names: a measurement, or a highlight or imported drawing.
    fn row_of(&self, id: &str) -> Result<RowId, Error> {
        let session = &self.control_document()?.session;
        let missing = || Error::new(ErrorCode::NotFound, format!("No markup has id {id}; list markups or annotations again"));
        if let Some(measure) = markup_model::MarkupId::from_nm(id) {
            return session.measures().get(measure).map(|_| RowId::Measure(measure)).ok_or_else(missing);
        }
        let uid: u64 = id.parse().map_err(|_| missing())?;
        if session.highlight(uid).is_some() {
            return Ok(RowId::Note(uid));
        }
        session.markup(uid).map(|_| RowId::Drawing(uid)).ok_or_else(missing)
    }

    /// A measurement by id, refused when its layer is hidden or locked.
    fn editable_measure(&self, id: &str) -> Result<&markup_model::Markup, Error> {
        let session = &self.control_document()?.session;
        let measure = markup_model::MarkupId::from_nm(id)
            .and_then(|id| session.measures().get(id))
            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No measurement or shape has id {id}; list markups again")))?;
        if !session.layers().is_editable(measure) {
            let path = session.layers().path(measure.layer);
            return Err(Error::new(ErrorCode::Unavailable, format!("{id} is on hidden or locked layer {path}; show and unlock it first")));
        }
        Ok(measure)
    }
}

