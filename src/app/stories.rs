//! Link, inspect, detach and extend an ordered Markdown story without splitting its source.
//!
//! PATH: src/app/stories.rs
//! CONSUMED BY: Markdown dock and MCP. Plan all geometry and overflow before any sheet or session edit.

pub(super) mod report;

use super::*;
use crate::domain::MeasureMarkup;
use markup_model::{story, Geometry, MarkupKind, Pt, TextBox};
use text_layout::{catalogue, markdown::{self, Theme}};

pub(super) struct Report {
    pub ids: Vec<String>,
    pub overflow: bool,
    pub pages: usize,
}

pub(super) fn ids(doc: &Doc, id: MarkupId) -> Vec<MarkupId> {
    doc.session.measures().get(id).and_then(story::link).and_then(|l| l.story.as_ref())
        .map_or_else(|| vec![id], |s| s.frames.iter().map(|s| s.id).collect())
}

fn checked(doc: &Doc, ordered: &[MarkupId], write: bool) -> Result<Vec<MeasureMarkup>, String> {
    if ordered.is_empty() || ordered.len() > story::MAX_FRAMES { return Err("Choose 1–256 frames".into()); }
    let mut chain = Vec::new();
    let mut prior = 0;
    for (i, &id) in ordered.iter().enumerate() {
        let m = doc.session.measures().get(id).ok_or("Markdown frame not found")?;
        let words = story::words(m).ok_or("Expected Markdown frames")?;
        if write && (!doc.session.can_edit() || !doc.session.layers().is_editable(m) || m.group_id.is_some()) {
            return Err("Every frame must be editable, visible and ungrouped".into());
        }
        if write && (markup_model::automation::fields(m).is_some() || markup_model::automation::master(m).is_some()) {
            return Err("Use standalone Markdown frames for fields and masters".into());
        }
        if let Some(link) = &words.link {
            let story = link.story.as_ref().ok_or("Incomplete story — link metadata is missing")?;
            if link.index != i || !ordered.starts_with(&story.frames.iter().map(|s| s.id).collect::<Vec<_>>()) {
                return Err("Include the complete existing chain in order, or unlink it first".into());
            }
        }
        let sheet = doc.first_sheet_showing(m.page as usize).ok_or("A story sheet was removed")?;
        if sheet < prior || doc.arrange.sheets().iter().filter(|s| s.page() == m.page as usize).count() != 1 {
            return Err("Link unique sheets in reading order, on the same or a later page".into());
        }
        prior = sheet;
        if i > 0 && !words.text().is_empty() { return Err("Only an empty frame can receive a continuation".into()); }
        chain.push(m.clone());
    }
    Ok(chain)
}

fn report(chain: &[MeasureMarkup]) -> Result<Report, String> {
    let last = chain.last().unwrap();
    let s = story::slot(last).ok_or("Invalid text frame")?;
    let words = story::words(last).unwrap();
    let overflow = if let Some(fragment) = markdown::linked(words) { fragment.overflows(s.width, s.height) }
        else { text_layout::layout(words, s.width, s.height, catalogue()).overflows(s.width, s.height) };
    Ok(Report { ids: chain.iter().map(|m| m.id.to_nm()).collect(), overflow, pages: 0 })
}

pub(super) fn inspect(doc: &Doc, id: MarkupId) -> Result<Report, String> {
    report(&checked(doc, &ids(doc, id), false)?)
}

fn prepare(chain: &mut [MeasureMarkup]) -> Result<(), String> {
    let theme = story::words(&chain[0]).unwrap().markdown_theme.clone();
    for m in chain.iter_mut().skip(1) { m.extras.text.as_mut().unwrap().markdown_theme = theme.clone(); }
    story::bind(chain).map_err(String::from)
}

fn commit(doc: &mut Doc, chain: Vec<MeasureMarkup>) {
    let now = chrono::Utc::now().timestamp_millis();
    let commands = chain.into_iter().map(|mut m| {
        m.meta.modified_ms = Some(now);
        if doc.session.measures().get(m.id).is_none() { Command::AddMeasure(Box::new(m)) }
        else { Command::ChangeMeasure(Box::new(m)) }
    }).collect();
    doc.session.apply(Command::Batch(commands));
}

pub(super) fn link(doc: &mut Doc, ordered: &[MarkupId], dry: bool) -> Result<Report, String> {
    let mut chain = checked(doc, ordered, true)?;
    prepare(&mut chain)?;
    let result = report(&chain)?;
    if !dry { commit(doc, chain); }
    Ok(result)
}

pub(super) fn unlink(doc: &mut Doc, id: MarkupId, dry: bool) -> Result<Report, String> {
    let mut chain = checked(doc, &ids(doc, id), true)?;
    if chain.len() < 2 { return Err("This frame is not linked".into()); }
    for m in &mut chain { m.extras.text.as_mut().unwrap().link = None; }
    let result = report(&chain[..1])?;
    if !dry { commit(doc, chain); }
    Ok(result)
}

/// Continue manually by one sheet, or plan enough sheets to exhaust the source.
/// A failed automatic plan leaves both histories untouched.
pub(super) fn extend(doc: &mut Doc, id: MarkupId, margin: f32, size: Option<[f32; 2]>, automatic: bool, dry: bool) -> Result<Report, String> {
    let mut chain = checked(doc, &ids(doc, id), true)?;
    let mut current = report(&chain)?;
    if automatic && !current.overflow { return Ok(current); }
    let last = chain.last().unwrap();
    let sheet = doc.first_sheet_showing(last.page as usize).unwrap();
    let [w,h] = size.or_else(|| arrange::sheet_size(doc, sheet).map(|v| [v.x, v.y])).ok_or("No sheet size")?;
    if !margin.is_finite() || margin < 0. || [w,h].iter().any(|v| !v.is_finite() || *v > 14400. || *v - margin * 2. < 24.) {
        return Err("Use a positive page size up to 14400 pt and margins leaving at least 24 pt".into());
    }
    let first_page = doc.arrange.file_pages() + doc.arrange.new_pages().len();
    let mut count = 1;
    let available = story::MAX_FRAMES - chain.len();
    if available == 0 { return Err("Story already has 256 frames".into()); }
    if automatic {
        let source = story::words(&chain[0]).unwrap();
        let parsed = markdown::parse(&source.text());
        let style = source.markdown_theme.as_ref().map(|s| Theme::compile(&s.css)).transpose()?.unwrap_or_default();
        let mut slots = chain.iter().map(|m| story::slot(m).map(|s| (s.page, s.width, s.height)).ok_or("Invalid frame")).collect::<Result<Vec<_>,_>>()?;
        slots.extend((0..available).map(|i| ((first_page+i) as u32, w - 2.*margin, h - 2.*margin)));
        let result = markdown::paginate(&parsed, &style, &slots, catalogue());
        if result.overflow { return Err("Cannot fit the source within 256 frames. Check margins and typography.".into()); }
        count = result.frames.iter().rposition(|f| f.line_count > 0).map_or(0, |i| (i+1).saturating_sub(chain.len()));
        if count == 0 { return Err("No drawable continuation".into()); }
    }
    let [x,y,right,top] = [margin, margin, w-margin, h-margin].map(f64::from);
    for i in 0..count {
        let mut m = MeasureMarkup::new((first_page+i) as u32, MarkupKind::Text, Geometry::Polygon {
            pts: vec![Pt::new(x,y), Pt::new(right,y), Pt::new(right,top), Pt::new(x,top)], holes: vec![],
        });
        m.layer = chain[0].layer;
        m.style = chain[0].style.clone();
        m.meta.author = chain[0].meta.author.clone();
        m.meta.created_ms = Some(chrono::Utc::now().timestamp_millis());
        let mut words = TextBox::markdown("");
        words.padding = 0.;
        m.extras.text = Some(words);
        chain.push(m);
    }
    prepare(&mut chain)?;
    current = report(&chain)?;
    current.pages = count;
    if automatic && current.overflow { return Err("Continuation still overflows; no pages inserted".into()); }
    if !dry {
        commit(doc, chain);
        doc.session.pair_story_sheets(first_page);
        doc.arrange.insert_story_pages(sheet+1, [w,h], count);
        doc.take_in_new_pages();
    } else { current.ids.truncate(current.ids.len()-count); }
    Ok(current)
}
