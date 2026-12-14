//! Markdown source to inert blocks and native formatted runs. No HTML renderer or asset loading.
//!
//! PATH: crates/text-layout/src/markdown.rs
//! CONSUMED BY: structured page layout, PDF generation and authoring previews.

use std::ops::Range;
use markup_model::{HAlign, Paragraph, Run, RunFormat};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use crate::{Catalogue, Laid};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Body,
    Heading(u8),
    Code,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub strong: bool,
    pub emphasis: bool,
    pub code: bool,
}

#[derive(Debug, Default)]
pub struct Block {
    pub kind: Kind,
    pub quotes: usize,
    pub depth: usize,
    pub marker: Option<String>,
    pub spans: Vec<Span>,
    /// Byte offsets into the original UTF-8 input, not the formatted display text.
    pub source: Range<usize>,
}

#[derive(Debug, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub warnings: Vec<(Range<usize>, &'static str)>,
}

#[derive(Default)]
struct Builder {
    doc: Document,
    current: Option<Block>,
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    quotes: usize,
    strong: usize,
    emphasis: usize,
    kind: Kind,
}

impl Builder {
    fn finish(&mut self) {
        if let Some(block) = self.current.take() { self.doc.blocks.push(block); }
    }

    fn push(&mut self, value: &str, range: &Range<usize>, code: bool) {
        let block = self.current.get_or_insert_with(|| Block {
            kind: self.kind, quotes: self.quotes, depth: self.lists.len(), marker: self.marker.take(),
            source: range.clone(), spans: Vec::new(),
        });
        block.source.end = range.end;
        let (strong, emphasis) = (self.strong != 0, self.emphasis != 0);
        if let Some(last) = block.spans.last_mut().filter(|s| (s.strong, s.emphasis, s.code) == (strong, emphasis, code)) {
            last.text.push_str(value);
        } else {
            block.spans.push(Span { text: value.into(), strong, emphasis, code });
        }
    }
}

/// Parse once per source revision. Links have no actions and images are text placeholders.
pub fn parse(source: &str) -> Document {
    let mut b = Builder::default();
    for (event, range) in Parser::new(source).into_offset_iter() {
        match event {
            Event::Start(Tag::List(start)) => { b.finish(); b.lists.push(start); }
            Event::End(TagEnd::List(_)) => { b.finish(); b.lists.pop(); }
            Event::Start(Tag::Item) => {
                b.finish();
                b.marker = Some(match b.lists.last_mut() {
                    Some(Some(n)) => { let label = format!("{n}. "); *n += 1; label }
                    _ => "• ".into(),
                });
            }
            Event::End(TagEnd::Item) => { b.finish(); b.marker = None; }
            Event::Start(Tag::BlockQuote(_)) => { b.finish(); b.quotes += 1; }
            Event::End(TagEnd::BlockQuote(_)) => { b.finish(); b.quotes -= 1; }
            Event::Start(Tag::Heading { level, .. }) => { b.finish(); b.kind = Kind::Heading(level as u8); }
            Event::Start(Tag::CodeBlock(_)) => { b.finish(); b.kind = Kind::Code; }
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => { b.finish(); b.kind = Kind::Body; }
            Event::Start(Tag::Paragraph | Tag::HtmlBlock) | Event::End(TagEnd::Paragraph | TagEnd::HtmlBlock) => b.finish(),
            Event::Start(Tag::Strong) => b.strong += 1,
            Event::End(TagEnd::Strong) => b.strong -= 1,
            Event::Start(Tag::Emphasis) => b.emphasis += 1,
            Event::End(TagEnd::Emphasis) => b.emphasis -= 1,
            Event::Start(Tag::Image { .. }) => {
                b.doc.warnings.push((range.clone(), "Image shown as a placeholder"));
                b.push("[Image: ", &range, false);
            }
            Event::End(TagEnd::Image) => b.push("]", &range, false),
            Event::Text(text) => b.push(&text, &range, b.kind == Kind::Code),
            Event::Code(text) => b.push(&text, &range, true),
            Event::SoftBreak => b.push(" ", &range, false),
            Event::HardBreak => b.push("\n", &range, false),
            Event::Html(html) | Event::InlineHtml(html) => {
                b.doc.warnings.push((range.clone(), "HTML displayed literally"));
                b.push(&html, &range, false);
            }
            Event::Rule => { b.finish(); b.push(&source[range.clone()], &range, false); b.finish(); }
            // Link labels arrive as normal text. No destination enters the display model.
            Event::Start(Tag::Link { .. }) | Event::End(TagEnd::Link) => {}
            _ => b.doc.warnings.push((range, "Unsupported Markdown construct")),
        }
    }
    b.finish();
    b.doc
}

/// Default formatting is separate from the source tree so reflow never reparses Markdown.
impl Document {
    pub fn layout(&self, width: f32, fonts: &Catalogue) -> Laid {
        let blocks = self.blocks.iter().map(|block| {
            let mut paragraphs = Vec::new();
            let mut runs = Vec::new();
            for span in &block.spans {
                let mut format = RunFormat { bold: span.strong, italic: span.emphasis, ..RunFormat::default() };
                if let Kind::Heading(level) = block.kind {
                    format.size = [26., 22., 18., 16., 14., 12.][level.clamp(1, 6) as usize - 1];
                    format.bold = true;
                }
                if block.quotes > 0 { format.colour = [0.25, 0.32, 0.43]; }
                if span.code {
                    format.font = "Consolas".into();
                    format.size *= 0.92;
                }
                for part in span.text.split_inclusive('\n') {
                    runs.push(Run { text: part.trim_end_matches(['\r', '\n']).replace('\t', "    "), format: format.clone() });
                    if part.ends_with('\n') {
                        paragraphs.push(Paragraph { runs: std::mem::take(&mut runs), align: HAlign::Left });
                    }
                }
            }
            if !runs.is_empty() { paragraphs.push(Paragraph { runs, align: HAlign::Left }); }
            (block, paragraphs)
        });
        crate::layout::structured(blocks, width, fonts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue;

    #[test]
    fn nested_formatting_lists_and_quotes_do_not_leak() {
        let source = "Title\n=====\n\n**outer *both*** plain\n\n3. first\n   - nested\n4. second\n\n> quote\n\nplain\n\n1. restart";
        let doc = parse(source);
        let b = &doc.blocks;
        assert_eq!(b[0].kind, Kind::Heading(1));
        assert!(b[1].spans[1].strong && b[1].spans[1].emphasis);
        assert!(!b[1].spans[2].strong && !b[1].spans[2].emphasis);
        assert_eq!(b[2].marker.as_deref(), Some("3. "));
        assert_eq!((b[3].depth, b[3].marker.as_deref()), (2, Some("• ")));
        assert_eq!(b[4].marker.as_deref(), Some("4. "));
        assert_eq!((b[5].quotes, b[6].quotes, b[6].depth), (1, 0, 0));
        assert_eq!(b[7].marker.as_deref(), Some("1. "));
        assert!(b.iter().all(|block| source.get(block.source.clone()).is_some()));
    }

    #[test]
    fn unsupported_content_is_inert_and_readable() {
        let source = "![Plan](file:///secret.png) [label](https://example.invalid)\n\n<script>alert(1)</script>\n\n~~literal~~";
        let doc = parse(source);
        let text: String = doc.blocks.iter().flat_map(|b| &b.spans).map(|s| s.text.as_str()).collect();
        assert!(text.contains("[Image: Plan] label") && text.contains("<script>alert(1)</script>") && text.contains("~~literal~~"));
        assert!(!text.contains("secret") && !text.contains("example.invalid"));
        assert!(doc.warnings.len() >= 2);
    }

    #[test]
    fn overlong_mixed_style_word_wraps_without_dropping_letters() {
        let doc = parse("alpha**bravo**charlie");
        let laid = doc.layout(48., catalogue());
        assert!(laid.lines.len() >= 2);
        let mut result = String::new();
        for word in laid.lines.iter().flat_map(|l| &l.words) {
            assert!(word.x + word.width <= 48.01);
            result.push_str(&word.text);
        }
        assert_eq!(result, "alphabravocharlie");
    }

    #[test]
    fn reflow_preserves_tokens_hanging_indents_and_explicit_breaks() {
        let token = "ABCDEFGHIJ".repeat(12);
        let doc = parse(&format!("- one\n  two  \n  three\n\n```\n  {token}\n```"));
        let narrow = doc.layout(100., catalogue());
        let wide = doc.layout(400., catalogue());
        assert!(narrow.lines.len() > wide.lines.len());
        assert_eq!(wide.lines[0].words[0].text, "• ");
        assert_eq!(wide.lines[1].words[0].text, "three");
        assert_eq!(wide.lines[0].words[1].x, wide.lines[1].words[0].x);
        let code: String = narrow.lines[2..].iter().flat_map(|l| &l.words).map(|w| w.text.as_str()).collect();
        assert_eq!(code, format!("  {token}"));
        assert!(narrow.lines.iter().flat_map(|l| &l.words).all(|w| w.x + w.width <= 100.01));
    }
}
