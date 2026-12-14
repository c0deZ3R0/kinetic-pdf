//! Compile a bounded, inert subset of CSS to native Markdown typography.
//!
//! PATH: crates/text-layout/src/markdown/theme.rs
//! CONSUMED BY: visual theme editor, Markdown layout and PDF export. No external resources.

use super::{Block, Kind, RunFormat};
use cssparser::{ParseError, Parser, ParserInput, Token};

#[derive(Clone, Debug, Default, PartialEq)]
struct Rule {
    colour: Option<[f32; 3]>,
    size: Option<f64>,
    family: Option<String>,
    bold: Option<bool>,
    italic: Option<bool>,
    spacing: Option<f32>,
    after: Option<f32>,
}

#[derive(Clone, Debug)]
pub(super) struct Style {
    pub format: RunFormat,
    pub spacing: f32,
    pub after: f32,
}

impl Rule {
    fn apply(&self, style: &mut Style) {
        let f = &mut style.format;
        if let Some(c) = self.colour { f.colour = c; }
        if let Some(pt) = self.size { f.size = pt; }
        if let Some(font) = &self.family { f.font.clone_from(font); }
        if let Some(b) = self.bold { f.bold = b; }
        if let Some(i) = self.italic { f.italic = i; }
        if let Some(s) = self.spacing { style.spacing = s; }
        if let Some(a) = self.after { style.after = a; }
    }

    fn set(&mut self, name: &str, token: &Token<'_>) -> Result<(), &'static str> {
        match (name, token) {
            ("color", Token::Hash(hex) | Token::IDHash(hex)) if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                let [_, r, g, b] = u32::from_str_radix(hex, 16).unwrap().to_be_bytes();
                self.colour = Some([r, g, b].map(|v| v as f32 / 255.));
            }
            ("font-family", Token::QuotedString(s) | Token::Ident(s)) if !s.trim().is_empty() && s.len() <= 128 && !s.contains(char::is_control) => self.family = Some(s.to_string()),
            ("font-size", Token::Dimension { value, unit, .. }) if unit.eq_ignore_ascii_case("pt") && (1.0..=512.0).contains(value) => self.size = Some((*value).into()),
            ("font-weight", Token::Number { int_value: Some(n @ (400 | 700)), .. }) => self.bold = Some(*n == 700),
            ("font-weight", Token::Ident(s)) if s.eq_ignore_ascii_case("bold") || s.eq_ignore_ascii_case("normal") => self.bold = Some(s.eq_ignore_ascii_case("bold")),
            ("font-style", Token::Ident(s)) if s.eq_ignore_ascii_case("italic") || s.eq_ignore_ascii_case("normal") => self.italic = Some(s.eq_ignore_ascii_case("italic")),
            ("line-height", Token::Number { value, .. }) if (0.75..=4.0).contains(value) => self.spacing = Some(*value),
            ("margin-bottom", Token::Dimension { value, unit, .. }) if unit.eq_ignore_ascii_case("pt") && (0.0..=1000.0).contains(value) => self.after = Some(*value),
            _ => return Err("Unsupported property or value"),
        }
        Ok(())
    }
}

/// Fixed selector slots keep lookup cost independent of stylesheet length.
#[derive(Clone, Debug, Default)]
pub struct Theme {
    body: Rule,
    paragraph: Rule,
    headings: [Rule; 6],
    list: Rule,
    quote: Rule,
    code: Rule,
    header: Rule,
    cell: Rule,
}

impl Theme {
    /// Compile once on change. A failed edit never partially changes the active theme.
    pub fn compile(css: &str) -> Result<Self, String> {
        if css.len() > 32 * 1024 { return Err("Markdown styles exceed 32 KiB".into()); }
        let mut input = ParserInput::new(css);
        let mut parser = Parser::new(&mut input);
        let mut theme = Self::default();
        while !parser.is_exhausted() {
            let selector = parser.expect_ident().map_err(|e| format!("Expected selector at line {}", e.location.line + 1))?.to_ascii_lowercase();
            let rule = match selector.as_str() {
                "body" => &mut theme.body,
                "p" => &mut theme.paragraph,
                "li" => &mut theme.list,
                "blockquote" => &mut theme.quote,
                "code" => &mut theme.code,
                "th" => &mut theme.header,
                "td" => &mut theme.cell,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => &mut theme.headings[(selector.as_bytes()[1] - b'1') as usize],
                _ => return Err(format!("Unsupported selector: {selector}")),
            };
            let start = parser.position();
            parser.expect_curly_bracket_block().map_err(|e| format!("Expected rule block after {selector} at line {}", e.location.line + 1))?;
            parser.parse_nested_block(|p| -> Result<(), ParseError<'_, String>> {
                while !p.is_exhausted() {
                    let property = p.expect_ident()?.to_ascii_lowercase();
                    p.expect_colon()?;
                    if let Err(message) = rule.set(&property, p.next()?) {
                        return Err(p.new_custom_error(format!("{message}: {property}")));
                    }
                    if !p.is_exhausted() { p.expect_semicolon()?; }
                }
                Ok(())
            }).map_err(|e| e.to_string())?;
            if !parser.slice_from(start).ends_with('}') { return Err(format!("Missing closing brace for {selector}")); }
        }
        Ok(theme)
    }

    pub fn same_metrics(&self, other: &Self) -> bool {
        fn rules(t: &Theme) -> impl Iterator<Item = &Rule> {
            t.headings.iter().chain([&t.body, &t.paragraph, &t.list, &t.quote, &t.code, &t.header, &t.cell])
        }
        rules(self).zip(rules(other)).all(|(a, b)| {
            let mut copy = a.clone();
            copy.colour = b.colour;
            copy == *b
        })
    }

    /// Effective typography for the visual editor, using the same inheritance as the page.
    pub fn typography(&self, selector: &str) -> (RunFormat, f32, f32) {
        let mut block = Block::default();
        match selector {
            "body" => {
                let mut style = Style { format: RunFormat::default(), spacing: 1.15, after: 6. };
                self.body.apply(&mut style);
                return (style.format, style.spacing, style.after);
            }
            "li" => block.depth = 1,
            "blockquote" => block.quotes = 1,
            "code" => block.kind = Kind::Code,
            "th" | "td" => block.kind = Kind::Cell { table: 0, row: usize::from(selector == "td"), align: super::HAlign::Left },
            _ => if let Some(level) = selector.strip_prefix('h').and_then(|s| s.parse().ok()) { block.kind = Kind::Heading(level); },
        }
        let style = self.block(&block);
        (style.format, style.spacing, style.after)
    }

    pub(super) fn block(&self, block: &Block) -> Style {
        let mut style = Style { format: RunFormat::default(), spacing: 1.15, after: 6. };
        self.body.apply(&mut style);
        if block.quotes > 0 {
            style.format.colour = [0.25, 0.32, 0.43];
            self.quote.apply(&mut style);
        }
        if block.depth > 0 { self.list.apply(&mut style); }
        if let Kind::Heading(level) = block.kind {
            let index = level.clamp(1, 6) as usize - 1;
            style.format.size = [26., 22., 18., 16., 14., 12.][index];
            style.format.bold = true;
            self.headings[index].apply(&mut style);
        } else if block.kind == Kind::Body && block.depth == 0 && block.quotes == 0 {
            self.paragraph.apply(&mut style);
        } else if let Kind::Cell { row, .. } = block.kind {
            if row == 0 { style.format.bold = true; self.header.apply(&mut style); }
            else { self.cell.apply(&mut style); }
            style.after = 0.;
        } else if block.kind == Kind::Code {
            self.apply_code(&mut style);
        }
        style
    }

    pub(super) fn apply_code(&self, style: &mut Style) {
        style.format.font = "Consolas".into();
        style.format.size *= 0.92;
        self.code.apply(style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalogue, markdown::parse};

    #[test]
    fn one_compiled_theme_styles_repeated_reflows_without_changing_source() {
        let doc = parse("# Title\n\n**Text**\n\n> Quote\n\n- List\n\n`Code`");
        let theme = Theme::compile("body { color: #112233; line-height: 1.4; } h1 {font-size: 32pt} h1 {color:#334455} li {font-size: 17pt} blockquote {font-style:italic} code {font-size:10pt}").unwrap();
        for width in [340., 460.] {
            let laid = doc.layout_with_theme(width, catalogue(), &theme);
            let words: Vec<_> = laid.lines.iter().flat_map(|line| &line.words).collect();
            assert_eq!(words[0].size, 32.);
            assert_eq!(words[0].colour[0], 51. / 255.);
            assert_eq!(words[1].colour[0], 17. / 255.);
            assert_eq!(words.iter().find(|w| w.text == "List").unwrap().size, 17.);
            assert_eq!(words.last().unwrap().size, 10.);
        }
        assert_eq!(doc.layout(340., catalogue()).lines[0].words[0].size, 26.);
    }

    #[test]
    fn recolouring_preserves_glyphs_and_matches_fresh_layout_even_for_inline_code() {
        let doc = parse("# Title\n\n- **Text** with `longcode`\n\n> Quote\n\n```\nSample\n```");
        let mut laid = doc.layout(85., catalogue());
        let next = Theme::compile("body { color:#010203 } h1 { color:#abc123 } code {color:#771122} li {color:#aabbcc}").unwrap();
        assert!(Theme::default().same_metrics(&next));
        assert!(!Theme::compile("h1 {font-size:38pt}").unwrap().same_metrics(&next));
        let glyphs = laid.lines[0].words[0].glyphs.as_ptr();
        doc.recolour(&mut laid, &next);
        assert_eq!(glyphs, laid.lines[0].words[0].glyphs.as_ptr());
        let fresh = doc.layout_with_theme(85., catalogue(), &next);
        let ink = |layout: &crate::Laid| layout.lines.iter().flat_map(|l| l.words.iter().map(|w| (w.x, w.colour))).collect::<Vec<_>>();
        assert_eq!(ink(&laid), ink(&fresh));
    }

    #[test]
    fn unsupported_external_and_unbounded_styles_are_rejected() {
        for css in ["@import 'other.css';", "body { color:url(file:///x) }", "* {color:#abcdef}", "body {font-size:999999pt}", "p { font-size: 18pt", "h1 {color:#123456;position:absolute}"] {
            assert!(Theme::compile(css).is_err(), "{css}");
        }
    }
}
