//! Expand linked-frame edits into one reversible session change, including neighbours.
//!
//! PATH: src/session/story.rs
//! CONSUMED BY: Session::apply, Markdown tools and control guards. No text layout runs here.

use super::*;
use markup_model::story::{self, Story};
use std::sync::Arc;

impl Session {
    pub(crate) fn story_sheet_step(&self, redo: bool) -> Option<usize> {
        let Step::Batch(steps) = (if redo { self.redo.last() } else { self.undo.back() })? else { return None };
        if let Some(Step::StorySheets(first)) = steps.first() { Some(*first) } else { None }
    }

    pub(crate) fn pair_story_sheets(&mut self, first: usize) {
        let step = self.undo.pop_back().expect("story frame insertion just recorded");
        self.undo.push_back(Step::Batch(vec![Step::StorySheets(first), step]));
        self.end_merge();
    }

    pub fn story_editable(&self, m: &MeasureMarkup) -> bool {
        let Some(link) = story::link(m) else { return self.layers.is_editable(m) };
        link.story.as_ref().is_some_and(|story| story.frames.iter().all(|s| self.measures.get(s.id).is_some_and(|peer| self.layers.is_editable(peer))))
    }

    /// Resolve before changing anything. A protected neighbour rejects the whole edit.
    pub(super) fn story_inputs(&self, command: &mut Command, affected: &mut Vec<Arc<Story>>) -> bool {
        let id = match command {
            Command::Batch(items) => return items.iter_mut().all(|item| self.story_inputs(item, affected)),
            Command::ChangeMeasure(m) | Command::AddMeasure(m) => {
                if let Some(link) = story::link(m) {
                    if !link.story.as_ref().and_then(|s| s.frames.get(link.index)).is_some_and(|f| f.id == m.id) {
                        // Clipboard copies must never become members of the original chain.
                        if self.measures.get(m.id).is_some() { return false; }
                        m.extras.text.as_mut().unwrap().link = None;
                    }
                }
                m.id
            }
            Command::RemoveMeasure(id) => *id,
            _ => return true,
        };
        let Some(old) = self.measures.get(id) else { return true };
        let Some(link) = story::link(old) else { return true };
        let Some(input) = link.story.as_ref() else { return false };
        if affected.iter().any(|s| Arc::ptr_eq(s, input)) { return true; }
        if !self.story_editable(old) { return false; }
        affected.push(input.clone());
        true
    }

    /// Carry a new shared input into every dependent annotation so incremental saves
    /// replace all affected search layers. Removing the head promotes its successor.
    pub(super) fn update_stories(&mut self, first: Step, affected: Vec<Arc<Story>>) -> Option<Step> {
        if affected.is_empty() { return Some(first); }
        let mut steps = vec![first];
        for input in affected {
            let mut chain: Vec<_> = input.frames.iter().filter_map(|f| self.measures.get(f.id).cloned()).collect();
            let Some(head) = chain.first() else { continue };
            // An explicit relink/unlink already supplied the complete replacement chain.
            let Some(current) = story::link(head).and_then(|l| l.story.as_ref()) else { continue };
            if current.frames.iter().map(|f| f.id).ne(input.frames.iter().map(|f| f.id)) { continue; }
            let promoted = head.id != input.frames[0].id;
            let Some(first) = chain[0].extras.text.as_mut() else { continue };
            if promoted { *first = first.retyped(&input.source); }
            let theme = first.markdown_theme.clone();
            for peer in chain.iter_mut().skip(1) {
                if let Some(t) = peer.extras.text.as_mut() { t.markdown_theme = theme.clone(); }
            }
            if chain.len() == 1 { chain[0].extras.text.as_mut().unwrap().link = None; }
            else if story::bind(&mut chain).is_err() {
                for step in steps.iter().rev() { self.step_back(step); }
                return None;
            }
            for m in chain {
                if self.measures.get(m.id) != Some(&m) {
                    steps.extend(self.perform(Command::ChangeMeasure(Box::new(m))).0);
                }
            }
        }
        Some(Step::Batch(steps))
    }
}
