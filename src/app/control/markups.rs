//! Markup operations, measurements, document automation, reports and linked views.
//!
//! Runs `control::markups::Request` on the UI thread through the same Session
//! commands and guards as the UI: edits need an editable document, refuse items on
//! hidden or locked layers, keep undo (one step per batch) and never touch PDFium.
//! Text measurement, placement, preview and commit share one core (`place`); `place` also traces
//! areas from vector shapes (`trace`), counts matching symbols, and stages replacements before removing anything. Ids are measurement ids (`KPDF-...`), or
//! numbers for highlights and drawings held the older way (`older`).
//!
//! PATH: src/app/control/markups.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Markups`, the window's draft),
mod anchor;
mod edit;
mod list;
mod manage;
mod measure_text;
mod older;
mod place;
mod preview;
mod properties;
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

fn flow_reply(result: Result<stories::Report, String>, validate_only: bool) -> Result<Reply, Error> {
    let stories::Report { ids, overflow, pages } = result.map_err(invalid)?;
    Ok(Reply::MarkdownFlow { ids, overflow, new_pages: pages, validate_only })
}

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
    let mut error = Error::new(code, message);
    error.details = Some(Box::new(serde_json::json!({"failed": failures.len(), "items": failures.iter().take(LISTED)
        .map(|(index, err)| serde_json::json!({"index": index, "error": err})).collect::<Vec<_>>() })));
    error
}

fn replacement_total<'a>(session: &crate::session::Session, shapes: impl Iterator<Item = &'a markup_model::Markup>) -> contract::ReplacementTotal {
    let mut plan_area_pt2 = 0.0;
    let mut total = markup_model::Totals::default();
    for shape in shapes.filter(|s| s.kind.is_measurement()) {
        let scale = session.scales().resolve(shape.page, shape.geometry.first_point(), shape.scale_ref);
        let quantity = markup_model::quantities(shape, scale.map(|(s, _)| s));
        if quantity.is_ok() && shape.kind == markup_model::MarkupKind::Area {
            if let Some((outer, holes)) = shape.geometry.flattened_polygon() {
                let area = markup_model::geom::signed_area;
                plan_area_pt2 += area(&outer).abs() - holes.iter().map(|h| area(h).abs()).sum::<f64>();
            }
        }
        total.add(&quantity);
    }
    contract::ReplacementTotal { measured: list::total(String::new(), total), plan_area_pt2 }
}

impl App {
    fn resolve_markup_ids(&self, ids: contract::Ids) -> Vec<String> {
        match ids {
            contract::Ids::Explicit(ids) => ids,
            contract::Ids::Selected(_) => self.picked_rows().into_iter().map(row_name).collect(),
        }
    }

    pub(super) fn control_markups(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        use contract::Request as R;
        let place_frame = matches!(&request, R::PlaceFrame { .. });
        let reply = match request {
            R::List { page, region, layer, kinds, preset, label, vertices, totals, offset, limit } => {
                let filter = list::Filter { page, region, layer, kinds, preset, label };
                self.list_markups(filter, vertices, totals, offset, limit)?
            }
            R::DrawingFrames => {
                self.control_measurements_ready()?;
                let doc = self.control_document()?;
                let mut names = std::collections::BTreeMap::new();
                let mut views = std::collections::BTreeMap::new();
                let mut references = std::collections::BTreeSet::new();
                for (m,_) in doc.session.measures().iter() {
                    for name in markup_model::frames::names(m) { names.insert(name.to_owned(),m.id.to_nm()); }
                    if let Some(source) = markup_model::frames::source(m) { views.insert(m.id.to_nm(),source.to_nm()); }
                    if let Some(words) = markup_model::story::words(m) {
                        let text = words.text();
                        if text.contains("#frame=") { references.extend(text_layout::markdown::parse(&text).drawings); }
                    }
                }
                let mut missing: Vec<_> = references.into_iter().filter(|name| !names.contains_key(name)).collect();
                missing.extend(views.iter().filter(|(_,id)| !names.values().any(|n| n == *id)).map(|(view,_)| view.clone()));
                Reply::DrawingFrames { ready: self.frames_ready(), names, views, missing }
            }
            R::DefineFrame { id, name, validate_only } | R::PlaceFrame { id, name, validate_only } => {
                self.control_measurements()?;
                let target = self.editable_measure(&id)?.id;
                if place_frame && !self.frames_ready() { return Err(Error::new(ErrorCode::Busy, "Drawing frames are refreshing")); }
                let doc = self.doc.as_mut().unwrap();
                if place_frame { frames::place(doc, &name, target, validate_only) } else { frames::define(doc, target, &name, validate_only) }.map_err(invalid)?;
                if validate_only { checks(1,&[]) } else { Reply::Edited { ids: vec![id] } }
            }
            R::DetachFrame { id, validate_only } => {
                self.control_measurements()?;
                let target = self.editable_measure(&id)?.id;
                if !self.frames_ready() { return Err(Error::new(ErrorCode::Busy, "Drawing frames are refreshing")); }
                frames::detach(self.doc.as_mut().unwrap(), target, validate_only).map_err(invalid)?;
                if validate_only { checks(1,&[]) } else { Reply::Edited { ids: vec![id] } }
            }
            R::DocumentAutomation => {
                self.control_measurements_ready()?;
                let (values, bound, masters) = automation::inspect(self.control_document()?).map_err(invalid)?;
                Reply::DocumentAutomation { values, bound, masters }
            }
            R::SetFields { ids, values, reset, validate_only } => {
                self.control_measurements()?;
                if ids.len() > 512 { return Err(invalid("Bind at most 512 frames")); }
                let targets = ids.iter().map(|id| self.editable_measure(id).map(|m| m.id)).collect::<Result<Vec<_>, _>>()?;
                let ids = automation::set_fields(self.doc.as_mut().unwrap(), &targets, values, reset, validate_only).map_err(invalid)?;
                if validate_only { checks(ids.len(), &[]) } else { Reply::Edited { ids } }
            }
            R::ApplyMaster { id, name, sheets, detach, validate_only } => {
                self.control_measurements()?;
                let id = self.editable_measure(&id)?.id;
                let ids = automation::apply_master(self.doc.as_mut().unwrap(), id, &name, &sheets, detach, validate_only).map_err(invalid)?;
                if validate_only { checks(ids.len(), &[]) } else { Reply::Edited { ids } }
            }
            R::MarkdownFlow { id } => {
                self.control_measurements_ready()?;
                let id = MarkupId::from_nm(&id).ok_or_else(|| invalid("Expected Markdown frame id"))?;
                flow_reply(stories::inspect(self.control_document()?, id), false)?
            }
            R::MarkdownReport { source, after, size, margin, theme, css, validate_only } => {
                self.control_measurements()?;
                let name = theme.unwrap_or_else(|| themes::DEFAULT.into());
                let css = themes::resolve(&name, css).map_err(invalid)?;
                let doc = self.doc.as_mut().unwrap();
                let after = after.unwrap_or_else(|| doc.arrange.sheets().len());
                let plan = stories::report::Plan::build(doc, &source, after, size.unwrap_or([595.,842.]), margin.unwrap_or(48.), &name, &css).map_err(invalid)?;
                let (sheets, warnings) = (plan.sheets.clone(), plan.warnings.clone());
                let ids = if validate_only { Vec::new() } else { plan.insert(doc) };
                Reply::MarkdownReport { ids, sheets, warnings, validate_only }
            }
            R::LinkMarkdown { ids, validate_only } => {
                self.control_measurements()?;
                check_batch(ids.len(), markup_model::story::MAX_FRAMES)?;
                let ordered = ids.iter().map(|id| self.editable_measure(id).map(|m| m.id)).collect::<Result<Vec<_>,_>>()?;
                flow_reply(stories::link(self.doc.as_mut().unwrap(), &ordered, validate_only), validate_only)?
            }
            R::UnlinkMarkdown { id, validate_only } => {
                self.control_measurements()?;
                let id = self.editable_measure(&id)?.id;
                flow_reply(stories::unlink(self.doc.as_mut().unwrap(), id, validate_only), validate_only)?
            }
            R::ContinueMarkdown { id, margin, size, automatic, validate_only } => {
                self.control_measurements()?;
                let id = self.editable_measure(&id)?.id;
                flow_reply(stories::extend(self.doc.as_mut().unwrap(), id, margin.unwrap_or(48.), size, automatic, validate_only), validate_only)?
            }
            R::ListThemes => {
                let library = themes::Library::load();
                Reply::Themes { themes: library.themes, default: library.default.unwrap_or_else(|| themes::DEFAULT.into()) }
            }
            R::SaveTheme { name, css, replace, make_default, validate_only } => {
                self.control_idle()?;
                themes::Library::save(&name, &css, replace, make_default, validate_only).map_err(invalid)?;
                if validate_only { checks(1, &[]) } else { Reply::ThemeSaved { name, make_default } }
            }
            R::ApplyTheme { name, css, ids, document, validate_only } => {
                self.control_measurements()?;
                if ids.is_some() == document { return Err(invalid("Supply ids or document:true, not both")); }
                let css = themes::resolve(&name, css).map_err(invalid)?;
                let targets = ids.map(|ids| self.rows_of(&self.resolve_markup_ids(ids))?.into_iter().map(|row| match row {
                    RowId::Measure(id) => Ok(id), _ => Err(invalid("Expected Markdown frames")),
                }).collect::<Result<Vec<_>, Error>>()).transpose()?;
                let ids = themes::apply(self.doc.as_mut().unwrap(), targets.as_deref(), &name, &css, validate_only).map_err(invalid)?;
                if validate_only { checks(ids.len(), &[]) } else { Reply::Edited { ids } }
            }
            R::MeasureText { item } => self.measure_text_placement(&item)?,
            R::Properties { ids, fields, compact } => self.markup_properties(ids.map(|i| self.resolve_markup_ids(i)), &fields, compact)?,
            R::CopyProperties { source, ids, fields, validate_only } => self.copy_properties(&source, self.resolve_markup_ids(ids), &fields, validate_only)?,
            R::Place { items, validate_only } => self.place_markups(items, validate_only)?,
            R::Replace { ids, items, validate_only } => self.place_or_replace(items, Some(self.resolve_markup_ids(ids)), validate_only)?,
            R::Edit { items, validate_only } => self.edit_markups(items, validate_only)?,
            R::Reshape { items, validate_only } => self.reshape_markups(items, validate_only)?,
            R::Align { ids, page, mode, reference, key_id, validate_only } => self.align_markups(self.resolve_markup_ids(ids), page, mode, reference, key_id, validate_only)?,
            R::Group { ids } => self.group_markups(self.resolve_markup_ids(ids), true)?,
            R::Ungroup { ids } => self.group_markups(self.resolve_markup_ids(ids), false)?,
            R::Delete { ids } => self.delete_markups(self.resolve_markup_ids(ids))?,
            R::Select { ids, reveal } => self.select_markups(self.resolve_markup_ids(ids), reveal)?,
            R::Copy { ids } => self.copy_markups(self.resolve_markup_ids(ids))?,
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
        self.place_or_replace(items, None, validate_only)
    }

    /// Point-based items, including counts whose points come from a server-side vector search.
    fn plan_point_item(&mut self, item: &contract::Placement, vertices: &mut usize, match_work: &mut usize) -> Result<place::Planned, Error> {
        let contract::Anchor::VectorMatches { example, options, percent } = &item.anchor else {
            return self.plan_placement(item);
        };
        let (_, kind, _) = self.placement_tool(item.kind.as_deref(), item.preset.as_ref())?;
        if kind != "measure.count" {
            return Err(invalid("Use vector_matches with measure.count or a count preset"));
        }
        let points = self.matched_centres(item.page, example, options, *percent, match_work)?;
        *vertices += points.len();
        if *vertices > contract::MAX_VERTICES {
            return Err(invalid("Too many matched vertices; split the count by size variant"));
        }
        self.plan_placement(&contract::Placement { anchor: contract::Anchor::PdfPoints { points }, ..item.clone() })
    }

    fn place_or_replace(&mut self, items: Vec<contract::Placement>, replace: Option<Vec<String>>, validate_only: bool) -> Result<Reply, Error> {
        check_batch(items.len(), contract::MAX_BATCH)?;
        let vertices: usize = items.iter().map(|item| item.anchor.vertex_count()).sum();
        if vertices > contract::MAX_VERTICES {
            return Err(invalid(format!("A batch may have at most {} vertices; split it", contract::MAX_VERTICES)));
        }
        self.control_measurements()?;
        let removals = replace.as_ref().map(|ids| self.removals(ids)).transpose()?;
        let outlines = self.trace_items(&items)?;
        let traced_vertices: usize = outlines.iter().flatten().flatten().map(trace::Outlines::vertices).sum();
        if vertices + traced_vertices > contract::MAX_VERTICES {
            return Err(invalid(format!("The shapes trace to {traced_vertices} vertices, more than a batch takes ({}); place fewer per batch", contract::MAX_VERTICES)));
        }
        let mut failures = Vec::new();
        let mut planned = Vec::new();
        let mut positions = Vec::new();
        let mut traced = Vec::new();
        let mut resolved_vertices = vertices + traced_vertices;
        let mut match_work = super::vectors::MATCH_WORK;
        for ((index, item), outlines) in items.iter().enumerate().zip(outlines) {
            let plans = match outlines {
                None => self.plan_point_item(item, &mut resolved_vertices, &mut match_work).map(|plan| vec![plan]),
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
                Err(error) if error.code == ErrorCode::Busy && matches!(item.anchor, contract::Anchor::VectorMatches { .. }) => return Err(error),
                Err(error) => failures.push((index, error)),
            }
        }
        let totals = removals.as_ref().map(|removal| {
            let session = &self.doc.as_ref().unwrap().session;
            let old = removal.commands.iter().filter_map(|cmd| match cmd { Command::RemoveMeasure(id) => session.measures().get(*id), _ => None });
            let new = planned.iter().filter_map(|plan| match &plan.object { place::Object::Shape(shape) => Some(shape.as_ref()), _ => None });
            (replacement_total(session, old), replacement_total(session, new))
        });
        let staged = match self.stage_placements(planned) {
            Ok(staged) => Some(staged),
            Err(errors) => {
                failures.extend(errors.into_iter().map(|(at, error)| (positions[at], error)));
                None
            }
        };
        failures.sort_by_key(|(index, _)| *index);
        if validate_only && (replace.is_none() || !failures.is_empty()) {
            return Ok(checks_traced(items.len(), &failures, traced));
        }
        let Some(mut staged) = staged.filter(|_| failures.is_empty()) else {
            return Err(batch_failure("placed", items.len(), failures));
        };
        let names = std::mem::take(&mut staged.names);
        let removed = if let Some(mut removal) = removals {
            removal.commands.push(staged.command);
            staged.command = Command::Batch(removal.commands);
            Some(removal.ids)
        } else { None };
        let ids = if validate_only { Vec::new() } else { self.apply_staged(staged) };
        for summary in &mut traced {
            let made = positions.iter().zip(&ids).filter(|(at, _)| **at == summary.index);
            summary.ids = made.map(|(_, id)| id.clone()).collect();
        }
        if let (Some(removed), Some((old, new))) = (removed, totals) {
            return Ok(Reply::Replaced { removed, ids, names, traced, old, new, validate_only });
        }
        Ok(Reply::Placed { ids, names, traced })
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
    pub(super) fn editable_measure(&self, id: &str) -> Result<&markup_model::Markup, Error> {
        let session = &self.control_document()?.session;
        let measure = markup_model::MarkupId::from_nm(id)
            .and_then(|id| session.measures().get(id))
            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No measurement or shape has id {id}; list markups again")))?;
        if measure.extras.text.as_ref().is_some_and(|t| t.link.is_some()) && !session.story_editable(measure) {
            return Err(invalid("A linked Markdown frame is missing, hidden or locked"));
        }
        if !session.layers().is_editable(measure) {
            let path = session.layers().path(measure.layer);
            return Err(Error::new(ErrorCode::Unavailable, format!("{id} is on hidden or locked layer {path}; show and unlock it first")));
        }
        Ok(measure)
    }
}

