//! Shared story pagination and a small revision-keyed cache of frame layouts.
//!
//! PATH: crates/text-layout/src/markdown/flow.rs
//! CONSUMED BY: app viewer and MCP, PDF annotation writer, report planners.

use super::{parse, Document, Theme};
use crate::{catalogue, Catalogue, Laid};
use markup_model::{story::Story, TextBox};
use std::{cell::RefCell, sync::{Arc, Weak}};

pub struct Pagination {
    pub frames: Vec<Arc<Laid>>,
    pub overflow: bool,
}

/// Slot page keys identify columns on the same sheet; order comes from the caller.
pub fn paginate(document: &Document, theme: &Theme, slots: &[(u32, f32, f32)], fonts: &Catalogue) -> Pagination {
    let frames = crate::layout::flow(document, theme, slots, fonts);
    let overflow = frames.last().map_or(!document.blocks.is_empty(), |last| last.overflow);
    Pagination { frames: frames.into_iter().map(Arc::new).collect(), overflow }
}

impl Document {
    pub fn has_tables(&self) -> bool { self.blocks.iter().any(|b| matches!(b.kind, super::Kind::Cell { .. })) }
    pub fn needs_pagination(&self) -> bool { self.has_page_break() || self.has_tables() || !self.drawings.is_empty() }
    pub fn has_page_break(&self) -> bool { self.blocks.iter().any(|b| b.kind == super::Kind::PageBreak) }
    pub fn single_frame(&self, width: f32, height: f32, fonts: &Catalogue, theme: &Theme) -> Laid {
        crate::layout::flow(self, theme, &[(0, width, height)], fonts).pop().unwrap()
    }
}

struct Last {
    story: Weak<Story>,
    doc: Document,
    theme: Theme,
    result: Pagination,
}

thread_local! { static LAST: RefCell<Option<Last>> = const { RefCell::new(None) }; }

/// Separate worker and viewer caches. Resizes reuse parsed source and styles.
pub fn linked(words: &TextBox) -> Option<Arc<Laid>> {
    let link = words.link.as_deref()?;
    fragment(link.story.as_ref()?, link.index)
}

pub fn fragment(story: &Arc<Story>, index: usize) -> Option<Arc<Laid>> {
    LAST.with(|cache| {
        let mut cached = cache.borrow_mut();
        let prior = cached.as_ref().and_then(|l| l.story.upgrade());
        if !prior.as_ref().is_some_and(|p| Arc::ptr_eq(p, story)) {
            let mut old = cached.take();
            let doc = if prior.as_ref().is_some_and(|p| p.source == story.source) { std::mem::take(&mut old.as_mut().unwrap().doc) } else { parse(&story.source) };
            let theme = if prior.as_ref().is_some_and(|p| p.css == story.css) { old.unwrap().theme } else { Theme::compile(&story.css).unwrap_or_default() };
            let slots = story.frames.iter().map(|s| (s.page, s.width, s.height)).collect::<Vec<_>>();
            let result = paginate(&doc, &theme, &slots, catalogue());
            *cached = Some(Last { story: Arc::downgrade(story), doc, theme, result });
        }
        cached.as_ref()?.result.frames.get(index).cloned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Kind;

    fn text(laid: &Laid) -> String { laid.lines.iter().flat_map(|l| &l.words).map(|w| w.text.as_str()).collect() }

    #[test]
    fn table_fragments_repeat_headers_but_not_finished_cells_and_keep_alignment() {
        let body = (0..65).map(|i| format!("z{i:03}")).collect::<Vec<_>>();
        let doc = parse(&format!("Start\n\n| Item | Count |\n| :--- | ---: |\n| {} | 123 |\n| Finish | 999 |\n\nEnd", body.join(" ")));
        assert!(doc.warnings.is_empty());
        let slots = (0..32).map(|i| (i, if i%2==0 { 192. } else { 240. }, 125.)).collect::<Vec<_>>();
        let theme = Theme::compile("th { color: #123456; } td { font-size: 11pt; }").unwrap();
        let result = paginate(&doc, &theme, &slots, catalogue());
        assert!(!result.overflow);
        let mut tables = 0;
        let mut all = String::new();
        for (laid, &(_, w,h)) in result.frames.iter().zip(&slots) {
            assert!(!laid.overflows(w,h));
            let content = text(laid);
            if !laid.cells.is_empty() {
                tables += 1;
                assert_eq!(content.matches("Item").count(), 1);
                assert!(laid.cells.iter().all(|c| c.top + c.height <= h + 0.01));
                assert!(laid.cells.iter().any(|c| c.row > 0));
                let count = laid.lines.iter().flat_map(|l| &l.words).find(|v| v.text == "Count").unwrap();
                assert!((count.x + count.width - (w-4.)).abs() < 0.1);
            }
            all.push_str(&content);
        }
        assert!(tables > 2);
        for token in body.iter().map(String::as_str).chain(["123", "999", "Finish", "End"]) { assert_eq!(all.matches(token).count(), 1, "{token}: {all}"); }
        assert!(paginate(&doc, &theme, &slots[..1], catalogue()).overflow);
    }

    #[test]
    fn heading_moves_with_its_first_line_and_overset_is_reported_only_on_the_tail() {
        let doc = parse("First paragraph.\n\n## Heading\n\nFirst line.");
        let layout = paginate(&doc, &Theme::default(), &[(0, 300., 61.), (0, 300., 130.)], catalogue());
        assert_eq!(text(&layout.frames[0]), "First paragraph.");
        assert_eq!(text(&layout.frames[1]), "HeadingFirst line.");
        let short = paginate(&doc, &Theme::default(), &[(0, 300., 35.), (0, 300., 5.)], catalogue());
        assert!(short.overflow && short.frames[1].overflow && !short.frames[0].overflow);
    }

    #[test]
    fn columns_reflow_both_ways_and_pagebreak_skips_a_column() {
        let slots = [(0, 130., 58.), (0, 130., 58.), (1, 380., 250.)];
        let body = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
        let layout = |s: &str| paginate(&parse(s), &Theme::default(), &slots, catalogue());
        let a = layout(body);
        let b = layout(&format!("Extra paragraph before.\n\n{body}"));
        let c = layout(body);
        assert!(!a.overflow && !b.overflow);
        assert_ne!(text(&a.frames[1]), text(&b.frames[1]));
        for (before, after) in a.frames.iter().zip(&c.frames) { assert_eq!(text(before), text(after)); }
        let join = |p: &Pagination| p.frames.iter().map(|l| text(l)).collect::<String>();
        assert_eq!(join(&a), body);
        assert_eq!(join(&b), format!("Extra paragraph before.{body}"));
        let forced = "Intro\n\n<!-- pagebreak -->\n\n# New sheet\n\nFinal";
        let doc = parse(forced);
        assert_eq!(doc.blocks[1].kind, Kind::PageBreak);
        let pages = layout(forced);
        assert_eq!(text(&pages.frames[0]), "Intro");
        assert!(pages.frames[1].lines.is_empty());
        assert_eq!(text(&pages.frames[2]), "New sheetFinal");
        assert!(paginate(&doc, &Theme::default(), &slots[..2], catalogue()).overflow);
        assert!(!layout("```\n<!-- pagebreak -->\n```").frames[0].lines.is_empty());
    }
}
