//! Markdown source to inert blocks and themed native runs across linked frames. No HTML renderer or asset loading.
//!
//! PATH: crates/text-layout/src/markdown.rs
//! CONSUMED BY: structured page layout, PDF generation and authoring previews.

mod theme;
mod flow;
pub use flow::{fragment, linked, paginate, Pagination};
pub use theme::Theme;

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
    PageBreak,
    Drawing(usize),
    Cell { table: usize, row: usize, align: HAlign },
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
    pub drawings: Vec<String>,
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
        if let Some(mut block) = self.current.take() {
            if block.kind == Kind::Body && block.spans.len() == 1 && !block.spans[0].code {
                if let Some(name) = markup_model::frames::reference(&block.spans[0].text) {
                    block.kind = Kind::Drawing(self.doc.drawings.len());
                    self.doc.drawings.push(name.to_owned());
                }
            }
            self.doc.blocks.push(block);
        }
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
    let mut columns = Vec::new();
    let (mut table, mut row, mut col) = (0, 0, 0);
    for (event, range) in Parser::new_ext(source, pulldown_cmark::Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::Table(alignments)) => {
                b.finish();
                table += 1;
                row = 0;
                columns = alignments;
            }
            Event::Start(Tag::TableHead) => col = 0,
            Event::Start(Tag::TableRow) => { row += 1; col = 0; }
            Event::Start(Tag::TableCell) => {
                let align = match columns.get(col) {
                    Some(pulldown_cmark::Alignment::Right) => HAlign::Right,
                    Some(pulldown_cmark::Alignment::Center) => HAlign::Centre,
                    _ => HAlign::Left,
                };
                b.kind = Kind::Cell { table, row, align };
                b.push("", &range, false);
                col += 1;
            }
            Event::End(TagEnd::TableCell) => { b.finish(); b.kind = Kind::Body; }
            Event::End(TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow) => {}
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
            Event::Html(html) if html.trim().eq_ignore_ascii_case("<!-- pagebreak -->") => {
                b.finish();
                b.doc.blocks.push(Block { kind: Kind::PageBreak, source: range, ..Default::default() });
            }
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

pub(crate) struct StyledBlock<'a> {
    pub block: &'a Block,
    pub paragraphs: Vec<(Paragraph, Vec<bool>)>,
    pub format: RunFormat,
    pub spacing: f32,
    pub after: f32,
}

/// Default formatting is separate from the source tree so reflow never reparses Markdown.
impl Document {
    pub fn layout(&self, width: f32, fonts: &Catalogue) -> Laid {
        static DEFAULT: std::sync::LazyLock<Theme> = std::sync::LazyLock::new(Theme::default);
        self.layout_with_theme(width, fonts, &DEFAULT)
    }

    /// Only for the same source and identical metrics. No glyph lookup or line breaking.
    pub fn recolour(&self, layout: &mut Laid, theme: &Theme) {
        let mut current = None;
        let mut colour = [0.; 3];
        for word in layout.lines.iter_mut().flat_map(|l| &mut l.words) {
            if current != Some(word.ink) {
                let Some(block) = self.blocks.get((word.ink >> 1) as usize) else { continue };
                let mut style = theme.block(block);
                if word.ink & 1 != 0 { theme.apply_code(&mut style); }
                colour = style.format.colour;
                current = Some(word.ink);
            }
            word.colour = colour;
        }
    }

    pub fn layout_with_theme(&self, width: f32, fonts: &Catalogue, theme: &Theme) -> Laid {
        if self.has_tables() || !self.drawings.is_empty() { return self.single_frame(width, f32::MAX, fonts, theme); }
        crate::layout::structured(self.styled(theme), width, fonts)
    }

    pub(crate) fn styled<'a>(&'a self, theme: &'a Theme) -> impl Iterator<Item = StyledBlock<'a>> {
        self.blocks.iter().map(|block| {
            let style = theme.block(block);
            let mut paragraphs = Vec::new();
            let mut runs = Vec::new();
            let mut inline = Vec::new();
            for span in &block.spans {
                let mut run = style.clone();
                if span.code && block.kind != Kind::Code { theme.apply_code(&mut run); }
                let mut format = run.format;
                format.bold |= span.strong;
                format.italic |= span.emphasis;
                for part in span.text.split_inclusive('\n') {
                    inline.push(span.code && block.kind != Kind::Code);
                    runs.push(Run { text: part.trim_end_matches(['\r', '\n']).replace('\t', "    "), format: format.clone() });
                    if part.ends_with('\n') {
                        paragraphs.push((Paragraph { runs: std::mem::take(&mut runs), align: HAlign::Left }, std::mem::take(&mut inline)));
                    }
                }
            }
            if !runs.is_empty() { paragraphs.push((Paragraph { runs, align: HAlign::Left }, inline)); }
            if let Kind::Cell { align, .. } = block.kind {
                for (p, _) in &mut paragraphs { p.align = align; }
            }
            StyledBlock { block, paragraphs, format: style.format, spacing: style.spacing, after: style.after }
        })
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
