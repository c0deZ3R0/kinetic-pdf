//! Linked Markdown frames: persisted order, one source on the head, shared immutable layout input.
//!
//! PATH: crates/markup-model/src/story.rs
//! CONSUMED BY: session edits, PDF read/write, native text layout and Markdown controls.

use crate::{Frame, Geometry, Markup, MarkupId, TextBox};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const MAX_FRAMES: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub head: String,
    pub index: usize,
    /// Resolved only from the actual sibling annotations. Never read layout data from the PDF.
    #[serde(skip)]
    pub story: Option<Arc<Story>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Story {
    pub source: String,
    pub css: String,
    pub frames: Vec<Slot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub id: MarkupId,
    pub page: u32,
    pub width: f32,
    pub height: f32,
}

pub fn words(m: &Markup) -> Option<&TextBox> { m.extras.text.as_ref().filter(|t| t.markdown) }
pub fn link(m: &Markup) -> Option<&Link> { words(m)?.link.as_deref() }

pub fn slot(m: &Markup) -> Option<Slot> {
    let Geometry::Polygon { pts, .. } = &m.geometry else { return None };
    let frame = Frame::of(pts)?;
    let pad = words(m)?.padding.max(0.) * 2.;
    let width = (frame.width - pad).max(0.) as f32;
    let height = (frame.height - pad).max(0.) as f32;
    (width.is_finite() && height.is_finite()).then_some(Slot { id: m.id, page: m.page, width, height })
}

/// Bind an ordered chain after checking every member. Continuations must be empty:
/// never replace another author's source when attaching a frame.
pub fn bind(chain: &mut [Markup]) -> Result<(), &'static str> {
    if !(2..=MAX_FRAMES).contains(&chain.len()) { return Err("Link between 2 and 256 Markdown frames"); }
    let mut seen = std::collections::HashSet::new();
    let mut frames = Vec::new();
    for (i, m) in chain.iter().enumerate() {
        if !seen.insert(m.id) { return Err("A frame cannot appear twice"); }
        frames.push(slot(m).ok_or("Expected a Markdown frame")?);
        if i != 0 && !words(m).unwrap().text().is_empty() { return Err("Continuation frames must be empty"); }
    }
    let head = chain[0].id.to_nm();
    let first = words(&chain[0]).unwrap();
    let story = Arc::new(Story { source: first.text(), css: first.markdown_theme.as_ref().map(|t| t.css.clone()).unwrap_or_default(), frames });
    for (index, m) in chain.iter_mut().enumerate() {
        m.extras.text.as_mut().unwrap().link = Some(Box::new(Link { head: head.clone(), index, story: Some(story.clone()) }));
    }
    Ok(())
}

/// Restore complete, unambiguous chains after all pages have been read. If links
/// were damaged externally, keep the head's source readable and refuse to guess.
pub fn restore(markups: &mut [Markup]) {
    let mut groups = std::collections::HashMap::<MarkupId, Vec<(usize,usize)>>::new();
    for (i, m) in markups.iter().enumerate() {
        if let Some(l) = link(m) {
            if let Some(id) = MarkupId::from_nm(&l.head) { groups.entry(id).or_default().push((l.index, i)); }
        }
    }
    for (head, mut group) in groups {
        if group.len() > MAX_FRAMES { continue; }
        group.sort_unstable();
        if markups[group[0].1].id != head || group.iter().enumerate().any(|(i, (index, _))| *index != i) { continue; }
        let mut chain: Vec<_> = group.iter().map(|&(_, i)| markups[i].clone()).collect();
        if bind(&mut chain).is_ok() {
            for ((_, i), m) in group.into_iter().zip(chain) { markups[i] = m; }
        }
    }
}
