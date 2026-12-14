//! Document fields, reusable PDF templates and shared artwork in displayed sheet coordinates.
//!
//! PATH: src/app/automation.rs
//! CONSUMED BY: Tools menu and MCP workspace/markup adapters. Plan edits before one session step.

use super::*;
use crate::domain::MeasureMarkup;
use markup_model::{
    automation::{self as model, Fields},
    Pt,
};
use std::collections::{BTreeMap, BTreeSet};

mod dialog;
pub(super) use dialog::Dialog;

pub(super) fn inspect(doc: &Doc) -> Result<(Fields, Vec<String>, BTreeMap<String, Vec<String>>), String> {
    let mut values = Fields::new();
    let mut bound = Vec::new();
    let mut masters = BTreeMap::<String, Vec<String>>::new();
    for (m, _) in doc.session.measures().iter() {
        if let Some(fields) = model::fields(m) {
            for (key, value) in fields {
                if values.insert(key, value.clone()).is_some_and(|v| v != value) {
                    return Err("Document contains conflicting field definitions".into());
                }
            }
            bound.push(m.id.to_nm());
        }
        if let Some(name) = model::master(m) {
            masters.entry(name.into()).or_default().push(m.id.to_nm());
        }
    }
    Ok((values, bound, masters))
}

fn editable(doc: &Doc, m: &MeasureMarkup) -> Result<(), String> {
    if !doc.session.can_edit()
        || !doc.session.layers().is_editable(m)
        || m.group_id.is_some()
        || m.kind.is_measurement()
        || markup_model::story::link(m).is_some()
    {
        return Err("Choose editable, ungrouped artwork or standalone text on an unlocked layer".into());
    }
    Ok(())
}

pub(super) fn set_fields(doc: &mut Doc, ids: &[MarkupId], patch: Fields, reset: bool, dry: bool) -> Result<Vec<String>, String> {
    let (mut values, existing, _) = inspect(doc)?;
    if reset {
        for value in values.values_mut() {
            value.clear();
        }
    }
    values.extend(patch);
    model::validate(&values)?;
    let mut targets = ids.to_vec();
    if ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
        return Err("Specify each field owner once".into());
    }
    for id in existing {
        let id = MarkupId::from_nm(&id).ok_or("Invalid field owner")?;
        if !targets.contains(&id) {
            targets.push(id);
        }
    }
    if targets.is_empty() || targets.len() > 512 {
        return Err("Bind one to 512 text frames to the document fields".into());
    }
    let mut commands = Vec::new();
    for id in &targets {
        let mut m = doc.session.measures().get(*id).ok_or("No such text frame")?.clone();
        editable(doc, &m)?;
        model::bind(&mut m, &values)?;
        commands.push(Command::ChangeMeasure(Box::new(m)));
    }
    if !dry {
        doc.session.apply(Command::Batch(commands));
    }
    Ok(targets.iter().map(|id| id.to_nm()).collect())
}

fn project(m: &mut MeasureMarkup, from: PageGeometry, to: PageGeometry) -> Result<(), String> {
    let dims = |g: PageGeometry| {
        let (w, h) = (g.bounds.width(), g.bounds.height());
        if g.rotation % 2 == 0 {
            (w, h)
        } else {
            (h, w)
        }
    };
    let (w, h) = dims(from);
    let (tw, th) = dims(to);
    let bounds = m.geometry.bounds().ok_or("Artwork has no bounds")?;
    let (cx, cy) = from.to_view(((bounds.min.x + bounds.max.x) * 0.5) as f32, ((bounds.min.y + bounds.max.y) * 0.5) as f32);
    // Pin each axis to its nearer edge, keeping physical size and margins.
    let dx = if cx > 0.5 { tw - w } else { 0. };
    let dy = if cy > 0.5 { th - h } else { 0. };
    let mut fits = true;
    m.for_each_place_mut(|p| {
        let (x, y) = from.to_view(p.x as f32, p.y as f32);
        let (x, y) = ((x * w + dx) / tw, (y * h + dy) / th);
        fits &= (-0.0001..=1.0001).contains(&x) && (-0.0001..=1.0001).contains(&y);
        let (x, y) = to.from_view(x, y);
        *p = Pt::new(x.into(), y.into());
    });
    if !fits {
        return Err("Master artwork would fall outside a target sheet".into());
    }
    Ok(())
}

/// An existing member is the update source. Explicit targets add sheets;
/// detach an exception before editing it independently.
pub(super) fn apply_master(
    doc: &mut Doc,
    id: MarkupId,
    name: &str,
    sheets: &[u32],
    detach: bool,
    dry: bool,
) -> Result<Vec<String>, String> {
    let m = doc.session.measures().get(id).ok_or("No such master source")?;
    editable(doc, m)?;
    let mut source = m.clone();
    if detach {
        if model::master(m).is_none() {
            return Err("This is not a master member".into());
        }
        model::set_master(&mut source, None);
        if !dry {
            doc.session.apply(Command::ChangeMeasure(Box::new(source)));
        }
        return Ok(vec![id.to_nm()]);
    }
    if name.trim().is_empty() || name.len() > 96 || name.chars().any(char::is_control) {
        return Err("Choose a master name of 1–96 bytes".into());
    }
    let mut members = BTreeMap::new();
    for (member, _) in doc.session.measures().iter().filter(|(m, _)| model::master(m) == Some(name)) {
        editable(doc, member)?;
        if members.insert(member.page, member).is_some() {
            return Err("Duplicate master on one sheet; detach the extra copy first".into());
        }
    }
    if (!members.is_empty() || model::master(m).is_some()) && model::master(m) != Some(name) {
        return Err("Update a master from one of its members".into());
    }
    let geometry = |page| {
        let sheet = doc.first_sheet_showing(page as usize).ok_or("A master sheet was removed; save the sheet changes first")?;
        if doc.arrange.sheets().iter().filter(|s| s.page() == page as usize).count() != 1 {
            return Err("Save duplicated sheets before applying masters");
        }
        doc.sheet_geometry(sheet).ok_or("Sheet geometry unavailable; open that sheet first")
    };
    let from = geometry(m.page)?;
    let mut pages = members.keys().copied().collect::<BTreeSet<_>>();
    for &n in sheets {
        let sheet = n.checked_sub(1).ok_or("Sheets start at 1")?;
        pages.insert(doc.sheet_page(sheet as usize).ok_or("Unknown target sheet")? as u32);
    }
    pages.remove(&m.page);
    if pages.is_empty() || pages.len() > 511 {
        return Err("Choose 1–511 other sheets".into());
    }
    model::set_master(&mut source, Some(name));
    let mut ids = vec![id.to_nm()];
    let mut commands = vec![Command::ChangeMeasure(Box::new(source.clone()))];
    for page in pages {
        let mut copy = source.clone();
        copy.page = page;
        copy.extras.foreign_nm = None;
        copy.extras.raw.clear();
        copy.extras.missing_pdf_name = false;
        project(&mut copy, from, geometry(page)?)?;
        let existing = members.get(&page);
        copy.id = existing.map_or_else(MarkupId::new, |m| m.id);
        ids.push(copy.id.to_nm());
        if let Some(old) = existing {
            copy.extras.foreign_nm.clone_from(&old.extras.foreign_nm);
            copy.extras.raw.clone_from(&old.extras.raw);
            commands.push(Command::ChangeMeasure(Box::new(copy)));
        } else {
            commands.push(Command::AddMeasure(Box::new(copy)));
        }
    }
    if !dry {
        doc.session.apply(Command::Batch(commands));
    }
    Ok(ids)
}

impl App {
    /// Reuse a saved PDF as a template without ever targeting its path for ordinary Save.
    pub(super) fn template_copy(&mut self, dry: bool) -> Result<(), String> {
        let doc = self.doc.as_ref().ok_or("Open a PDF template first")?;
        if !doc.session.can_edit()
            || doc.session.is_dirty()
            || doc.arrange.edited()
            || self.is_untitled(&doc.path)
            || !self.action_enabled(palette::Action::NewPdf)
        {
            return Err("Open a saved, editable template without pending edits".into());
        }
        if dry {
            return Ok(());
        }
        let dir = tempfile::Builder::new().prefix("kinetic-pdf-template-").tempdir().map_err(|e| e.to_string())?;
        let path = dir.path().join("Untitled.pdf");
        std::fs::write(&path, doc.snapshot.bytes()).map_err(|e| e.to_string())?;
        self.temporary_documents.push(dir);
        self.open(path);
        Ok(())
    }
}
