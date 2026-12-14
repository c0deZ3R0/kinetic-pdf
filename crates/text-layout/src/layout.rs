//! A text box's text set in lines: where each word goes, in which face and
//! at what size. The screen and the PDF both draw from this, so they break
//! lines in the same places and put every word in the same spot.
//!
//! Tracking, hanging lists and paragraph spacing participate in fitting and line breaks.
//! Themed Markdown wraps long tokens; ordinary boxes keep them whole. With the box's `fit`
//! set, the text is made as big as fits -- all of it together, its sizes
//! kept in proportion -- so a few words fill the box, and more shrink it.
//!
//! PATH: crates/text-layout/src/layout.rs
//! CONSUMED BY: viewer, PDF appearances, Markdown blocks and MCP text measurement

use std::sync::Arc;

mod paginate;
pub(crate) use paginate::flow;
use markup_model::markup::Rgb;
use markup_model::{HAlign, TextBox, VAlign};

use crate::fonts::{Catalogue, Face};

/// Fixed-aspect reservation for a local drawing. The native art fits within it.
#[derive(Clone, Debug)]
pub struct Drawing {
    pub name: String,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Drawing {
    pub fn fit(&self, size: [f64; 2]) -> [f64; 3] {
        let scale = (f64::from(self.width) / size[0]).min(f64::from(self.height) / size[1]);
        let x = (f64::from(self.width) - size[0] * scale) / 2.;
        let y = f64::from(self.top) + (f64::from(self.height) + size[1] * scale) / 2.;
        [x, y, scale]
    }
}

/// One native table cell fragment in points from the padded top left.
#[derive(Clone, Debug)]
pub struct Cell {
    pub row: usize,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// Text set in a box.
#[derive(Clone)]
pub struct Laid {
    /// What its sizes were multiplied by to fit: 1 if they weren't.
    pub scale: f32,
    /// Unplaced source after the last available frame (including a forced sheet break).
    pub overflow: bool,
    pub lines: Vec<Line>,
    pub cells: Vec<Cell>,
    pub drawings: Vec<Drawing>,
    /// Logical lines including empty paragraphs, which have no drawable words.
    pub line_count: usize,
    /// Vertical alignment offset inside the padding.
    pub top: f32,
    /// How tall the text is, in points.
    pub height: f32,
}

impl Laid {
    pub fn overflows(&self, width: f32, height: f32) -> bool {
        self.overflow || self.height > height + 0.01 || self.lines.iter().flat_map(|line| &line.words).any(|w| w.x + w.width > width + 0.01)
    }
}

/// One line of text.
#[derive(Clone)]
pub struct Line {
    /// Its baseline, in points down from the top of the box's inside.
    pub baseline: f32,
    pub words: Vec<Word>,
}

/// A piece of a line in one face and size -- a word, with the space after
/// it -- and where it starts along the line.
#[derive(Clone)]
pub struct Word {
    /// Markdown block index and inline-code flag, for colour changes without reflow.
    pub(crate) ink: u32,
    pub face: Arc<Face>,
    /// Points, shrunk to fit.
    pub size: f32,
    /// Points across from the left of the box's inside.
    pub x: f32,
    /// Extra distance between characters, in fitted points. Glyph advances stay intrinsic.
    pub tracking: f32,
    pub text: String,
    /// Each character's glyph, and how far it moves the pen, in points.
    pub glyphs: Vec<(u16, f32)>,
    /// How wide it is without its space after, in points.
    pub width: f32,
    pub colour: Rgb,
    pub underline: bool,
    /// Bold or italic asked for that the font hasn't got a face for, so
    /// what draws it makes it look so.
    pub fake_bold: bool,
    pub fake_italic: bool,
}

/// A piece of a paragraph before it's put on a line.
#[derive(Clone)]
struct Piece {
    ink: u32,
    face: Arc<Face>,
    size: f32,
    tracking: f32,
    text: String,
    /// Advances in ems until the fit scale is known.
    glyphs: Vec<(u16, f32)>,
    /// Wide without its trailing space, and with it.
    width: f32,
    advance: f32,
    colour: Rgb,
    underline: bool,
    fake_bold: bool,
    fake_italic: bool,
    /// Whether a line may break after it.
    breaks: bool,
}

/// `text` set in a box whose inside is `width` by `height` points, in fonts
/// from `fonts`.
///
/// Every word is measured once, at the sizes set. Text scaled up or down is
/// the same text measured bigger or smaller, so it breaks into lines in a
/// width just as the text as set does in that width over the scale: fitting
/// it tries scales by breaking lines alone, and sets it once.
pub fn layout(text: &TextBox, width: f32, height: f32, fonts: &Catalogue) -> Laid {
    let width = width.max(1.0);
    if text.markdown {
        if let Some(fragment) = crate::markdown::linked(text) { return (*fragment).clone(); }
        let parsed = crate::markdown::parse(&text.text());
        if parsed.needs_pagination() {
            let theme = text.markdown_theme.as_ref().and_then(|s| crate::markdown::Theme::compile(&s.css).ok()).unwrap_or_default();
            return parsed.single_frame(width, height, fonts, &theme);
        }
        return match &text.markdown_theme {
            Some(saved) => parsed.layout_with_theme(width, fonts, &crate::markdown::Theme::compile(&saved.css).unwrap_or_default()),
            None => parsed.layout(width, fonts),
        };
    }
    let paragraphs = prepare(text, fonts);
    // Nothing typed yet has no size to fill the box with.
    let typed = text.paragraphs.iter().flat_map(|p| &p.runs).any(|r| !r.text.trim().is_empty());
    if !text.fit || !typed {
        return place(set(paragraphs, width, 1.0), text.valign, height);
    }
    // The widest single word, which no line break can help.
    let widest = paragraphs.iter().map(|p| {
        let mut width = 0.0f32;
        let mut current = 0.0;
        for piece in &p.pieces {
            width = width.max(current + piece.width);
            current = if piece.breaks { 0.0 } else { current + piece.advance };
        }
        width + p.indent
    }).fold(0.0, f32::max);
    let fits = |scale: f32| widest * scale <= width + 0.01 && tall(&paragraphs, width / scale) * scale <= height + 0.01;
    // Between a scale it fits at and one it doesn't: from 1 up by doubling
    // when it fits already, so a few words fill the box, and down otherwise.
    let (mut fitting, mut over) = if fits(1.0) {
        let (mut fitting, mut over) = (1.0f32, 2.0f32);
        while over < MOST && fits(over) {
            (fitting, over) = (over, over * 2.0);
        }
        (fitting, over)
    } else {
        (LEAST, 1.0)
    };
    if over >= MOST && fits(MOST) {
        return place(set(paragraphs, width, MOST), text.valign, height);
    }
    // The largest scale it fits at, found by halving: a dozen steps pin it
    // to within a fraction of a percent.
    for _ in 0..14 {
        let middle = (fitting + over) / 2.0;
        if fits(middle) {
            fitting = middle;
        } else {
            over = middle;
        }
    }
    place(set(paragraphs, width, fitting), text.valign, height)
}

/// How far fitting text to its box scales it, down and up.
const LEAST: f32 = 0.02;
const MOST: f32 = 256.0;

/// A paragraph measured, at the sizes set.
#[derive(Clone)]
struct Prepared {
    pieces: Vec<Piece>,
    align: HAlign,
    indent: f32,
    marker: Option<Piece>,
    spacing: f32,
    after: f32,
    /// An empty paragraph's line: as tall as its format's.
    empty: f32,
}

fn prepare(text: &TextBox, fonts: &Catalogue) -> Vec<Prepared> {
    use markup_model::text::ListStyle;
    let flow = if text.flow.valid() { text.flow } else { Default::default() };
    text.paragraphs.iter().enumerate().map(|(index, paragraph)| {
            let marker = match flow.list {
                ListStyle::None => None,
                ListStyle::Bullets => Some("• ".to_owned()),
                ListStyle::Numbered => Some(format!("{}. ", index + 1)),
            }.and_then(|label| {
                let mut format = paragraph.runs.first()?.format.clone();
                format.underline = false;
                let prefix = markup_model::Paragraph { runs: vec![markup_model::Run { text: label, format }], align: HAlign::Left };
                pieces(&prefix, fonts).pop()
            });
            let pieces = pieces(paragraph, fonts);
            let empty = if pieces.is_empty() {
                let format = paragraph.runs.first().map(|r| r.format.clone()).unwrap_or_else(|| text.format());
                fonts.face(&format.font, format.bold, format.italic).map_or(0.0, |face| {
                    (face.ascent - face.descent + face.line_gap) * format.size as f32
                })
            } else { 0.0 };
            let indent = flow.indent + marker.as_ref().map_or(0.0, |p| p.advance);
            let after = if index + 1 == text.paragraphs.len() { 0.0 } else { flow.paragraph_spacing };
            Prepared { pieces, align: paragraph.align, empty, indent, marker, spacing: flow.line_spacing, after }
        })
        .collect()
}

/// Structured blocks never auto-fit. Every hard break keeps the same hanging indent,
/// but only the first line gets a list marker. Plain text box behaviour is unchanged.
pub(crate) fn structured<'a>(blocks: impl Iterator<Item = crate::markdown::StyledBlock<'a>>, width: f32, fonts: &Catalogue) -> Laid {
    let width = width.max(1.0);
    set(structured_paragraphs(blocks, width, fonts), width, 1.0)
}

fn structured_paragraphs<'a>(blocks: impl Iterator<Item = crate::markdown::StyledBlock<'a>>, width: f32, fonts: &Catalogue) -> Vec<Prepared> {
    let mut prepared = Vec::new();
    for (number, crate::markdown::StyledBlock { block, paragraphs, format, spacing, after }) in blocks.enumerate() {
        let ink = (number as u32) << 1;
        let mut marker = block.marker.as_ref().and_then(|label| {
            let prefix = markup_model::Run { text: label.clone(), format };
            tagged_pieces(&markup_model::Paragraph { runs: vec![prefix], align: HAlign::Left }, fonts, ink, &[]).pop()
        });
        let indent = block.quotes as f32 * 16.0 + block.depth as f32 * 20.0
            + marker.as_ref().map_or(0.0, |m| (m.advance - 20.0).max(0.0));
        let count = paragraphs.len();
        for (index, (paragraph, inline)) in paragraphs.into_iter().enumerate() {
            let pieces = tagged_pieces(&paragraph, fonts, ink, &inline);
            let empty = paragraph.runs.first().map_or(12., |r| r.format.size as f32);
            prepared.push(Prepared {
                pieces: wrap_parts(pieces, (width - indent).max(1.)), align: paragraph.align, empty, indent, marker: marker.take(), spacing,
                after: if index + 1 == count { after } else { 0.0 },
            });
        }
    }
    if let Some(last) = prepared.last_mut() { last.after = 0.0; }
    prepared
}

fn wrap_parts(pieces: Vec<Piece>, available: f32) -> Vec<Piece> {
    if available == f32::MAX { return pieces; }
    let mut parts: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut unbroken = 0.0;
    for part in pieces {
        // A single token can cross several emphasis or code runs. Only
        // allow breaking at a style boundary when it cannot fit intact.
        if unbroken + part.width > available {
            if let Some(previous) = parts.last_mut() { previous.breaks = true; }
            unbroken = 0.0;
        }
        wrap_long_piece(part, available, &mut parts);
        if let Some(last) = parts.last() {
            unbroken = if last.breaks { 0.0 } else { unbroken + last.advance };
        }
    }
    parts
}

/// Give oversized code tokens break opportunities without remeasuring or losing glyphs.
fn wrap_long_piece(mut piece: Piece, width: f32, out: &mut Vec<Piece>) {
    if piece.width <= width { out.push(piece); return; }
    let text = std::mem::take(&mut piece.text);
    let glyphs = std::mem::take(&mut piece.glyphs);
    piece.width = 0.;
    piece.advance = 0.;
    for (ch, glyph) in text.chars().zip(glyphs) {
        let advance = glyph.1 * piece.size;
        if !piece.text.is_empty() && ch != ' ' && piece.advance + advance > width {
            out.push(Piece {
                face: Arc::clone(&piece.face), text: std::mem::take(&mut piece.text), glyphs: std::mem::take(&mut piece.glyphs),
                breaks: true, ..piece
            });
            piece.width = 0.;
            piece.advance = 0.;
        }
        piece.text.push(ch);
        piece.glyphs.push(glyph);
        piece.advance += advance;
        if ch != ' ' { piece.width = piece.advance; }
        piece.advance += piece.tracking * piece.size;
    }
    out.push(piece);
}

/// How tall the text is set `width` wide, at the sizes set.
fn tall(paragraphs: &[Prepared], width: f32) -> f32 {
    paragraphs
        .iter()
        .map(|p| {
            if p.pieces.is_empty() { return p.empty * p.spacing + p.after; }
            breaks(&p.pieces, width - p.indent).map(|line| {
                // Don't compress the last line's descenders out of the fitted bounds.
                let factor = if line.end == p.pieces.len() { p.spacing.max(1.0) } else { p.spacing };
                line_height(&p.pieces[line]) * factor
            }).sum::<f32>() + p.after
        })
        .sum()
}

/// Above the baseline, below it and the gap to the next, for a line.
fn metrics(line: &[Piece]) -> (f32, f32, f32) {
    let ascent = line.iter().map(|p| p.face.ascent * p.size).fold(0.0, f32::max);
    let descent = line.iter().map(|p| -p.face.descent * p.size).fold(0.0, f32::max);
    let gap = line.iter().map(|p| p.face.line_gap * p.size).fold(0.0, f32::max);
    (ascent, descent, gap)
}

fn line_height(line: &[Piece]) -> f32 {
    let (ascent, descent, gap) = metrics(line);
    ascent + descent + gap
}

/// Where a paragraph's lines are, set `width` wide: each line's pieces.
/// Words are gathered into lines, each taking pieces while they fit.
fn breaks(pieces: &[Piece], width: f32) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= pieces.len() {
            return None;
        }
        let mut end = start;
        let mut used = 0.0f32;
        let mut last_break = None;
        while end < pieces.len() {
            // The pieces up to the next place a line may break go together:
            // a word split across formats stays whole.
            let mut through = end;
            while through < pieces.len() - 1 && !pieces[through].breaks {
                through += 1;
            }
            let group: f32 = pieces[end..through].iter().map(|p| p.advance).sum::<f32>() + pieces[through].width;
            if used + group > width && last_break.is_some() {
                break;
            }
            used += pieces[end..=through].iter().map(|p| p.advance).sum::<f32>();
            end = through + 1;
            last_break = Some(end);
        }
        let end = last_break.unwrap_or(end).max(start + 1);
        let line = start..end;
        start = end;
        Some(line)
    })
}

/// Moves the lines down the box as `valign` says.
fn place(mut laid: Laid, valign: VAlign, height: f32) -> Laid {
    let room = (height - laid.height).max(0.0);
    let down = match valign {
        VAlign::Top => 0.0,
        VAlign::Middle => room / 2.0,
        VAlign::Bottom => room,
    };
    laid.top = down;
    for line in &mut laid.lines {
        line.baseline += down;
    }
    laid
}

/// A paragraph cut where lines may break: after the spaces that follow a
/// word, or where the format changes.
fn pieces(paragraph: &markup_model::Paragraph, fonts: &Catalogue) -> Vec<Piece> {
    tagged_pieces(paragraph, fonts, 0, &[])
}

fn tagged_pieces(paragraph: &markup_model::Paragraph, fonts: &Catalogue, ink: u32, inline: &[bool]) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for (index, run) in paragraph.runs.iter().enumerate() {
        let ink = ink | u32::from(inline.get(index).copied().unwrap_or(false));
        let f = &run.format;
        let Some(face) = fonts.face(&f.font, f.bold, f.italic) else { continue };
        let size = f.size as f32;
        let tracking = f.tracking.clamp(-0.1, 1.0);
        let (fake_bold, fake_italic) = (f.bold && !face.entry.bold, f.italic && !face.entry.italic);
        let mut word = String::new();
        let mut flush = |word: &mut String, breaks: bool| {
            if word.is_empty() {
                return;
            }
            let mut width = 0.0;
            let mut advance = 0.0;
            let glyphs = word.chars().map(|ch| {
                let glyph = face.glyph(ch);
                advance += glyph.1;
                if ch != ' ' { width = advance; }
                advance += tracking;
                glyph
            }).collect();
            out.push(Piece {
                ink,
                face: Arc::clone(&face),
                size,
                glyphs,
                tracking,
                width: width * size,
                advance: advance * size,
                text: std::mem::take(word),
                colour: f.colour,
                underline: f.underline,
                fake_bold,
                fake_italic,
                breaks,
            });
        };
        let mut chars = run.text.chars().peekable();
        while let Some(ch) = chars.next() {
            word.push(ch);
            if ch == ' ' && chars.peek().is_some_and(|next| *next != ' ') {
                flush(&mut word, true);
            }
        }
        // A run ends where the format changes, which isn't a place to break
        // unless it ends in a space.
        let ends_in_space = word.ends_with(' ');
        flush(&mut word, ends_in_space);
    }
    out
}

/// The text set at `scale` in lines `width` points wide, from the top: the
/// lines it breaks into at the sizes set in `width` over the scale, each
/// measure scaled.
fn set(paragraphs: Vec<Prepared>, width: f32, scale: f32) -> Laid {
    let mut lines: Vec<Line> = Vec::new();
    let mut empty_lines = 0;
    let mut ranges = Vec::new();
    let mut top = 0.0f32;
    for mut paragraph in paragraphs {
        let mut pieces = paragraph.pieces;
        if pieces.is_empty() {
            top += (paragraph.empty * paragraph.spacing + paragraph.after) * scale;
            empty_lines += 1;
            continue;
        }
        // Finish breaking before moving the prepared strings and glyphs into the result.
        ranges.clear();
        ranges.extend(breaks(&pieces, width / scale - paragraph.indent));
        for range in &ranges {
            let final_line = range.end == pieces.len();
            let line = &mut pieces[range.clone()];
            let (ascent, descent, gap) = metrics(line);
            let (ascent, descent, gap) = (ascent * scale, descent * scale, gap * scale);
            let last = line.len() - 1;
            let used = (line[..last].iter().map(|p| p.advance).sum::<f32>() + line[last].width) * scale;
            let spare = (width - paragraph.indent * scale - used).max(0.0);
            // Justified, the spare room goes between the words, except on a
            // paragraph's last line.
            let spaces = line[..last].iter().filter(|piece| piece.breaks).count();
            let (mut x, between) = match paragraph.align {
                HAlign::Left => (0.0, 0.0),
                HAlign::Centre => (spare / 2.0, 0.0),
                HAlign::Right => (spare, 0.0),
                HAlign::Justify if final_line || spaces == 0 => (0.0, 0.0),
                HAlign::Justify => (0.0, spare / spaces as f32),
            };
            x += paragraph.indent * scale;
            let baseline = top + ascent;
            let mut words = Vec::with_capacity(line.len());
            let mut marker = paragraph.marker.take();
            let marker_x = marker.as_ref().map(|p| x - p.advance * scale);
            for (i, piece) in marker.iter_mut().chain(line.iter_mut()).enumerate() {
                let prefix = i == 0 && marker_x.is_some();
                let size = piece.size * scale;
                let mut glyphs = std::mem::take(&mut piece.glyphs);
                for (_, advance) in &mut glyphs { *advance *= size; }
                words.push(Word {
                    face: Arc::clone(&piece.face),
                    size,
                    x: if prefix { marker_x.unwrap() } else { x },
                    tracking: piece.tracking * size,
                    text: std::mem::take(&mut piece.text),
                    glyphs,
                    width: piece.width * scale,
                    ink: piece.ink,
                    colour: piece.colour,
                    underline: piece.underline,
                    fake_bold: piece.fake_bold,
                    fake_italic: piece.fake_italic,
                });
                if !prefix { x += piece.advance * scale + if piece.breaks { between } else { 0.0 }; }
            }
            lines.push(Line { baseline, words });
            let factor = if final_line { paragraph.spacing.max(1.0) } else { paragraph.spacing };
            top += (ascent + descent + gap) * factor;
        }
        top += paragraph.after * scale;
    }
    let line_count = lines.len() + empty_lines;
    Laid { scale, lines, cells: Vec::new(), drawings: Vec::new(), height: top, line_count, top: 0.0, overflow: false }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::catalogue;
    use markup_model::RunFormat;

    fn arial(size: f64) -> RunFormat {
        RunFormat { font: "Arial".into(), size, ..RunFormat::default() }
    }

    fn lines_of(laid: &Laid) -> Vec<String> {
        laid.lines.iter().map(|l| l.words.iter().map(|w| w.text.as_str()).collect::<String>().trim_end().to_owned()).collect()
    }

    #[test]
    fn tracking_hanging_lists_and_spacing_share_fit_and_placement() {
        use markup_model::text::{Flow, ListStyle};
        if !catalogue().has("Arial") { return; }
        let mut text = TextBox::plain("Alpha beta gamma delta\nSecond", &arial(12.0), HAlign::Left);
        text.fit = false;
        text.flow = Flow { line_spacing: 1.5, paragraph_spacing: 8.0, indent: 7.0, list: ListStyle::Numbered };
        text = text.restyled_range(0..5, |f| { f.bold = true; f.tracking = 0.1; });
        let laid = layout(&text, 82.0, 500.0, catalogue());
        assert!(laid.lines.len() >= 3);
        let first = &laid.lines[0].words;
        assert_eq!(first[0].text, "1. ");
        assert_eq!(first[0].x, 7.0);
        assert_eq!(first[1].x, laid.lines[1].words[0].x);
        assert!((first[1].width - first[1].face.width("Alpha", 12.0) - 4.8).abs() < 0.01);
        assert_eq!(laid.lines.last().unwrap().words[0].text, "2. ");
        assert_eq!(text.text(), "Alpha beta gamma delta\nSecond");
        assert!((tall(&prepare(&text, catalogue()), 82.0) - laid.height).abs() < 0.01);
        text.fit = true;
        text.flow.list = ListStyle::Bullets;
        let fitted = layout(&text, 82.0, 40.0, catalogue());
        assert_eq!(fitted.lines[0].words[0].text, "• ");
        assert!(fitted.height <= 40.01 && fitted.scale < 1.0);
        assert!(fitted.lines.iter().flat_map(|line| &line.words).all(|w| w.x + w.width <= 82.01));
    }

    #[test]
    fn prepared_glyphs_keep_spaces_and_scaled_advances() {
        if !catalogue().has("Arial") { return; }
        let mut text = TextBox::plain("Café   kerb\n\nNew", &arial(13.0), HAlign::Left);
        for fit in [false, true] {
            text.fit = fit;
            let laid = layout(&text, 320., 90., catalogue());
            assert_eq!(laid.line_count, 3);
            assert_eq!(laid.lines[0].words[0].text, "Café   ");
            for word in laid.lines.iter().flat_map(|line| &line.words) {
                let expected = word.face.width(word.text.trim_end_matches(' '), 13.) * laid.scale;
                assert_eq!(word.width, expected);
                let glyphs: Vec<_> = word.text.chars().map(|c| {
                    let (id, advance) = word.face.glyph(c);
                    (id, advance * word.size)
                }).collect();
                assert_eq!(word.glyphs, glyphs);
            }
        }
    }

    #[test]
    fn lines_break_between_words_and_paragraphs_start_new_lines() {
        if !catalogue().has("Arial") {
            return;
        }
        let mut text = TextBox::plain("Existing kerb and channel to be removed\nNew", &arial(10.0), HAlign::Left);
        text.fit = false;
        let laid = layout(&text, 90.0, 500.0, catalogue());
        let lines = lines_of(&laid);
        assert!(lines.len() >= 3, "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("New"), "a paragraph starts a line");
        assert!(laid.lines.iter().all(|l| l.words.last().is_none_or(|w| w.x + w.width <= 90.01)), "every line within the box");
        assert!(laid.lines.windows(2).all(|pair| pair[1].baseline > pair[0].baseline));
        assert_eq!(laid.scale, 1.0);
    }

    #[test]
    fn text_too_big_shrinks_to_fit_and_alignment_moves_it_across_and_down() {
        if !catalogue().has("Arial") {
            return;
        }
        let text = TextBox::plain("A great deal of text that will never fit in so small a box at this size", &arial(24.0), HAlign::Centre);
        let laid = layout(&text, 80.0, 40.0, catalogue());
        assert!(laid.scale < 1.0, "it shrank");
        assert!(laid.height <= 40.01, "and fits: {}", laid.height);

        let mut short = TextBox::plain("Hi", &arial(10.0), HAlign::Right);
        short.valign = VAlign::Bottom;
        short.fit = false;
        let laid = layout(&short, 100.0, 100.0, catalogue());
        let word = &laid.lines[0].words[0];
        assert!((word.x + word.width - 100.0).abs() < 0.01, "right-aligned: {} + {}", word.x, word.width);
        assert!(laid.lines[0].baseline > 80.0, "at the bottom: {}", laid.lines[0].baseline);
    }

    #[test]
    fn a_few_words_grow_to_fill_the_box_and_more_shrink_them() {
        if !catalogue().has("Arial") {
            return;
        }
        let few = TextBox::plain("Kerb", &arial(10.0), HAlign::Left);
        let laid = layout(&few, 200.0, 100.0, catalogue());
        assert!(laid.scale > 3.0, "grown: {}", laid.scale);
        let word = &laid.lines[0].words[0];
        let filled = (200.0 - word.width).min(100.0 - laid.height);
        assert!((-0.05..1.0).contains(&filled), "to one side or the other of the box: {} wide, {} tall", word.width, laid.height);

        let more = TextBox::plain("Kerb and channel to be removed and replaced", &arial(10.0), HAlign::Left);
        let smaller = layout(&more, 200.0, 100.0, catalogue()).scale;
        assert!(smaller < laid.scale, "more words, smaller: {smaller}");
        assert_eq!(layout(&TextBox::plain("", &arial(10.0), HAlign::Left), 200.0, 100.0, catalogue()).scale, 1.0, "nothing typed is as set");
    }

    #[test]
    fn justified_lines_reach_both_edges_but_the_last() {
        if !catalogue().has("Arial") {
            return;
        }
        let mut text = TextBox::plain("one two three four five six seven eight nine ten", &arial(10.0), HAlign::Justify);
        text.fit = false;
        let laid = layout(&text, 100.0, 500.0, catalogue());
        let first = &laid.lines[0];
        let end = first.words.last().map(|w| w.x + w.width).unwrap();
        assert!((end - 100.0).abs() < 0.05, "the first line reaches the right edge: {end}");
        let last = laid.lines.last().unwrap();
        assert!(last.words.last().map(|w| w.x + w.width).unwrap() < 99.0, "the last doesn't");
    }
}
