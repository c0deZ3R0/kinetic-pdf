//! Positioned text reads - lines and words with boxes for the control contract.
//!
//! Groups a page's per-character boxes into lines and words, filters them to a
//! region and pages the result, so a caller can point at text the app already
//! located. Grouping is deliberately simple: PDFium's reading order, split at its
//! line breaks, at wide gaps and where consecutive glyphs stop sharing a row or
//! column. No paragraph, column or table analysis is attempted.
//!
//! All boxes are PDF points in unrotated user space (bottom-left origin, crop
//! offsets included), the same form `add_highlight` accepts. Pure functions:
//! callable from the UI thread without PDFium.
//!
//! PATH: src/control/text.rs
//! CONSUMED BY: src/app/control.rs (read_text, search_results, list_annotations)
use super::{Error, ErrorCode, PdfRect, TextDetail};
use crate::domain::{PageGeometry, PdfBox, TextChar};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CHARS: u32 = 20_000;
pub const MAX_CHARS: u32 = 100_000;
pub const DEFAULT_LINES: u32 = 200;
pub const DEFAULT_WORD_LINES: u32 = 100;
pub const MAX_LINES: u32 = 1_000;

/// Whether a page has text that can be read and pointed at.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TextLayer {
    Selectable,
    /// Scanned, drawn-only or blank: nothing selectable. No OCR is performed.
    None,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TextRead {
    /// One-based displayed page.
    pub page: usize,
    pub detail: TextDetail,
    pub text_layer: TextLayer,
    /// The visible page (crop box) in PDF points, once its geometry has loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_bounds: Option<PdfRect>,
    /// Plain text for `detail: text`; omitted for other details and textless pages.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<TextLine>,
    /// Characters (`text`) or lines (`lines`/`words`) after region filtering.
    pub total: usize,
    pub offset: usize,
    /// Pass as `offset` to read the next part; present only when truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct TextLine {
    /// `p{page}-l{n}`: stable for this document target, independent of region and paging.
    pub id: String,
    pub text: String,
    /// Union of the line's glyph boxes; pass `[bounds]` as highlight quads.
    pub bounds: PdfRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TextWord>>,
    /// Only part of the line lies in the requested region.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipped: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct TextWord {
    pub text: String,
    pub bounds: PdfRect,
}

pub struct Options {
    pub detail: TextDetail,
    pub region: Option<PdfBox>,
    pub offset: u32,
    pub limit: Option<u32>,
}

/// A line as glyph indices into the page's characters, grouped into words.
/// Whitespace and control characters are separators, never members.
pub struct Line {
    pub words: Vec<Vec<usize>>,
}

/// Group a page's characters, in PDFium order, into lines of words.
pub fn lines(chars: &[TextChar]) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut words: Vec<Vec<usize>> = Vec::new();
    let mut word: Vec<usize> = Vec::new();
    let mut last: Option<PdfBox> = None;
    let flush_word = |word: &mut Vec<usize>, words: &mut Vec<Vec<usize>>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    for (i, c) in chars.iter().enumerate() {
        if matches!(c.ch, '\r' | '\n' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            flush_word(&mut word, &mut words);
            if !words.is_empty() {
                lines.push(Line { words: std::mem::take(&mut words) });
            }
            last = None;
            continue;
        }
        if c.ch.is_whitespace() {
            flush_word(&mut word, &mut words);
            continue;
        }
        if c.ch.is_control() || c.ch == '\u{fffe}' {
            continue;
        }
        if let (Some(prev), Some(b)) = (last, c.bounds) {
            if breaks(&prev, &b) {
                flush_word(&mut word, &mut words);
                if !words.is_empty() {
                    lines.push(Line { words: std::mem::take(&mut words) });
                }
            }
        }
        word.push(i);
        if c.bounds.is_some() {
            last = c.bounds;
        }
    }
    flush_word(&mut word, &mut words);
    if !words.is_empty() {
        lines.push(Line { words });
    }
    lines
}

/// Consecutive glyphs belong to different lines when far apart, or when they
/// share neither a row nor a column (a jump PDFium did not mark).
fn breaks(a: &PdfBox, b: &PdfBox) -> bool {
    let size = |r: &PdfBox| r.width().max(r.height());
    let dx = (b.left - a.right).max(a.left - b.right).max(0.0);
    let dy = (b.bottom - a.top).max(a.bottom - b.top).max(0.0);
    if dx.max(dy) > 1.5 * size(a).max(size(b)) {
        return true;
    }
    let overlap = |lo: f32, hi: f32, lo2: f32, hi2: f32, span: f32| (hi.min(hi2) - lo.max(lo2)) >= 0.5 * span;
    let rows = overlap(a.bottom, a.top, b.bottom, b.top, a.height().min(b.height()));
    let columns = overlap(a.left, a.right, b.left, b.right, a.width().min(b.width()));
    !rows && !columns
}

fn union(boxes: impl IntoIterator<Item = PdfBox>) -> Option<PdfBox> {
    boxes.into_iter().reduce(|a, b| PdfBox {
        left: a.left.min(b.left),
        bottom: a.bottom.min(b.bottom),
        right: a.right.max(b.right),
        top: a.top.max(b.top),
    })
}

/// A box for callers: rounded outward to 0.01 pt and, when the page's visible
/// box is known and overlaps it, clamped to that box so it is accepted back.
pub fn export(b: PdfBox, geometry: Option<PageGeometry>) -> PdfRect {
    // The slack keeps already-rounded values (f32 is inexact) where they are,
    // so a box read back from a highlight made from these comes back unchanged.
    let down = |v: f32| (v * 100.0 + 0.01).floor() / 100.0;
    let up = |v: f32| (v * 100.0 - 0.01).ceil() / 100.0;
    let mut r = PdfRect { left: down(b.left), bottom: down(b.bottom), right: up(b.right), top: up(b.top) };
    if let Some(page) = geometry.map(|g| g.bounds) {
        let clamped = PdfRect {
            left: r.left.max(page.left),
            bottom: r.bottom.max(page.bottom),
            right: r.right.min(page.right),
            top: r.top.min(page.top),
        };
        if clamped.left < clamped.right && clamped.bottom < clamped.top {
            r = clamped;
        }
    }
    r
}

pub fn has_text(chars: &[TextChar]) -> bool {
    chars.iter().any(|c| c.bounds.is_some() && !c.ch.is_whitespace() && !c.ch.is_control())
}

/// Lines (and optionally words) clipped to `region`, numbered over the whole page.
fn positioned(page: usize, chars: &[TextChar], region: Option<&PdfBox>, words: bool, geometry: Option<PageGeometry>) -> Vec<TextLine> {
    let keep = |i: &usize| match region {
        None => true,
        Some(area) => chars[*i].bounds.is_some_and(|b| {
            let (x, y) = b.center();
            area.contains(x, y)
        }),
    };
    lines(chars)
        .into_iter()
        .enumerate()
        .filter_map(|(n, line)| {
            let mut clipped = false;
            let mut kept_words = Vec::new();
            let mut texts = Vec::new();
            for word in &line.words {
                let kept: Vec<usize> = word.iter().copied().filter(keep).collect();
                clipped |= kept.len() != word.len();
                if kept.is_empty() {
                    continue;
                }
                let text: String = kept.iter().map(|&i| chars[i].ch).collect();
                if let Some(b) = union(kept.iter().filter_map(|&i| chars[i].bounds)) {
                    kept_words.push((text.clone(), b));
                }
                texts.push(text);
            }
            let bounds = union(kept_words.iter().map(|(_, b)| *b))?;
            Some(TextLine {
                id: format!("p{page}-l{n}"),
                text: texts.join(" "),
                bounds: export(bounds, geometry),
                words: words.then(|| {
                    kept_words.into_iter().map(|(text, b)| TextWord { text, bounds: export(b, geometry) }).collect()
                }),
                clipped,
            })
        })
        .collect()
}

/// The effective page size for a request, validated before any work starts.
pub fn checked_limit(options: &Options) -> Result<u32, Error> {
    let (default, max) = match options.detail {
        TextDetail::Text => (DEFAULT_CHARS, MAX_CHARS),
        TextDetail::Lines => (DEFAULT_LINES, MAX_LINES),
        TextDetail::Words => (DEFAULT_WORD_LINES, MAX_LINES),
    };
    let limit = options.limit.unwrap_or(default);
    if limit == 0 || limit > max {
        return Err(Error::new(ErrorCode::InvalidParameters, format!("limit must be between 1 and {max} for this detail level")));
    }
    Ok(limit)
}

/// Answer a read_text request for one loaded page. `chars` is the page's
/// selectable text (erasures already removed); `None` marks a blank page
/// inserted this session, which has no text to load.
pub fn read(page: usize, chars: Option<&[TextChar]>, geometry: Option<PageGeometry>, options: Options) -> Result<TextRead, Error> {
    let invalid = |m: String| Error::new(ErrorCode::InvalidParameters, m);
    let limit = checked_limit(&options)?;
    let mut read = TextRead {
        page,
        detail: options.detail,
        text_layer: TextLayer::None,
        page_bounds: geometry.map(|g| export(g.bounds, None)),
        text: String::new(),
        lines: Vec::new(),
        total: 0,
        offset: options.offset as usize,
        next_offset: None,
        truncated: false,
        note: None,
    };
    let Some(chars) = chars.filter(|c| has_text(c)) else {
        read.note = Some(if chars.is_none() {
            "Blank page inserted in this session; it has no text.".into()
        } else {
            "This page has no selectable text: it may be scanned, drawn as vector outlines, or blank. No OCR is performed, so no text or positions are available.".into()
        });
        return Ok(read);
    };
    read.text_layer = TextLayer::Selectable;
    let offset = options.offset as usize;
    let limit = limit as usize;
    let unit = match options.detail {
        TextDetail::Text => {
            let text: Vec<char> = match &options.region {
                None => chars.iter().map(|c| c.ch).collect(),
                Some(area) => positioned(page, chars, Some(area), false, geometry)
                    .into_iter()
                    .map(|l| l.text)
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .collect(),
            };
            read.total = text.len();
            if offset > read.total {
                return Err(invalid(format!("offset is past the end of the text ({} characters)", read.total)));
            }
            read.text = text[offset..(offset + limit).min(read.total)].iter().collect();
            "characters"
        }
        detail => {
            let mut lines = positioned(page, chars, options.region.as_ref(), detail == TextDetail::Words, geometry);
            read.total = lines.len();
            if offset > read.total {
                return Err(invalid(format!("offset is past the last line ({} lines)", read.total)));
            }
            lines.truncate((offset + limit).min(read.total));
            read.lines = lines.split_off(offset);
            "lines"
        }
    };
    let end = (offset + limit).min(read.total);
    if end < read.total {
        read.truncated = true;
        read.next_offset = Some(end);
        read.note = Some(format!(
            "Truncated: returned {unit} {offset}..{end} of {}. Repeat read_text with offset {end} for the next part.",
            read.total
        ));
    } else if read.total == 0 {
        read.note = Some("No text lies inside the requested region.".into());
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(ch: char, left: f32, bottom: f32, w: f32, h: f32) -> TextChar {
        TextChar { ch, bounds: Some(PdfBox { left, bottom, right: left + w, top: bottom + h }), ink_bounds: None }
    }
    fn row(s: &str, x: f32, y: f32) -> Vec<TextChar> {
        s.chars().enumerate().map(|(i, ch)| glyph(ch, x + 6.0 * i as f32, y, 6.0, 12.0)).collect()
    }
    fn brk() -> [TextChar; 2] {
        [TextChar { ch: '\r', bounds: None, ink_bounds: None }, TextChar { ch: '\n', bounds: None, ink_bounds: None }]
    }
    fn options(detail: TextDetail) -> Options {
        Options { detail, region: None, offset: 0, limit: None }
    }
    fn texts(read: &TextRead) -> Vec<&str> {
        read.lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn lines_follow_breaks_and_split_scattered_labels_on_one_row() {
        let mut chars = row("GRID LINE C", 100.0, 700.0);
        chars.extend(brk());
        chars.extend(row("DRAWN", 100.0, 680.0));
        // PDFium joined a label far along the same row with a space.
        chars.push(TextChar { ch: ' ', bounds: None, ink_bounds: None });
        chars.extend(row("CHECKED", 400.0, 680.0));
        let read = read(2, Some(&chars), None, options(TextDetail::Words)).unwrap();
        assert_eq!(texts(&read), ["GRID LINE C", "DRAWN", "CHECKED"]);
        assert_eq!(read.lines[0].id, "p2-l0");
        let words: Vec<_> = read.lines[0].words.as_ref().unwrap().iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["GRID", "LINE", "C"]);
        assert_eq!(read.lines[2].bounds, PdfRect { left: 400.0, bottom: 680.0, right: 442.0, top: 692.0 });
        assert!(read.text.is_empty() && !read.truncated);
    }

    #[test]
    fn vertical_labels_stay_one_line_and_a_diagonal_jump_starts_another() {
        // A label running up the page: glyph boxes stacked in one column.
        let mut chars: Vec<_> = "NORTH".chars().enumerate().map(|(i, ch)| glyph(ch, 50.0, 100.0 + 7.0 * i as f32, 12.0, 7.0)).collect();
        // Next glyph sits beside and below, sharing no row or column, but close.
        chars.extend(row("A1", 64.0, 118.0));
        let read = read(1, Some(&chars), None, options(TextDetail::Lines)).unwrap();
        assert_eq!(texts(&read), ["NORTH", "A1"]);
        assert_eq!(read.lines[0].bounds, PdfRect { left: 50.0, bottom: 100.0, right: 62.0, top: 135.0 });
        assert!(read.lines[0].words.is_none());
    }

    #[test]
    fn regions_clip_lines_but_keep_whole_page_ids() {
        let mut chars = row("qty 12", 100.0, 700.0);
        chars.extend(brk());
        chars.extend(row("nut 400", 100.0, 680.0));
        let region = PdfBox { left: 120.0, bottom: 670.0, right: 200.0, top: 720.0 };
        let read = read(1, Some(&chars), None, Options { region: Some(region), ..options(TextDetail::Words) }).unwrap();
        assert_eq!(texts(&read), ["12", "400"]);
        assert_eq!(read.lines[1].id, "p1-l1");
        assert!(read.lines.iter().all(|l| l.clipped));
        let text = super::read(1, Some(&chars), None, Options { region: Some(region), ..options(TextDetail::Text) }).unwrap();
        assert_eq!(text.text, "12\n400");
        let empty = PdfBox { left: 0.0, bottom: 0.0, right: 10.0, top: 10.0 };
        let none = super::read(1, Some(&chars), None, Options { region: Some(empty), ..options(TextDetail::Lines) }).unwrap();
        assert_eq!((none.total, none.text_layer), (0, TextLayer::Selectable));
        assert!(none.note.is_some());
    }

    #[test]
    fn paging_reports_truncation_and_the_next_offset_until_the_end() {
        let mut chars = Vec::new();
        for i in 0..5 {
            chars.extend(row(&format!("line {i}"), 50.0, 700.0 - 20.0 * i as f32));
            chars.extend(brk());
        }
        let mut offset = 0;
        let mut seen = Vec::new();
        loop {
            let read = read(1, Some(&chars), None, Options { offset, limit: Some(2), ..options(TextDetail::Lines) }).unwrap();
            assert_eq!(read.total, 5);
            seen.extend(read.lines.iter().map(|l| l.text.clone()));
            match read.next_offset {
                Some(next) => {
                    assert!(read.truncated && read.note.as_deref().unwrap().contains(&format!("offset {next}")));
                    offset = next as u32;
                }
                None => break assert!(!read.truncated),
            }
        }
        assert_eq!(seen, ["line 0", "line 1", "line 2", "line 3", "line 4"]);
        let text = read(1, Some(&chars), None, Options { offset: 3, limit: Some(4), ..options(TextDetail::Text) }).unwrap();
        assert_eq!((text.text.as_str(), text.next_offset), ("e 0\r", Some(7)));
        assert_eq!(text.total, chars.len());
        assert!(read(1, Some(&chars), None, Options { limit: Some(0), ..options(TextDetail::Text) }).is_err());
        assert!(read(1, Some(&chars), None, Options { limit: Some(1001), ..options(TextDetail::Words) }).is_err());
        assert!(read(1, Some(&chars), None, Options { offset: 999, ..options(TextDetail::Lines) }).is_err());
        let long = row(&"x".repeat(25_000), 0.0, 0.0);
        let first = read(1, Some(&long), None, options(TextDetail::Text)).unwrap();
        assert_eq!((first.text.len(), first.next_offset), (DEFAULT_CHARS as usize, Some(DEFAULT_CHARS as usize)));
    }

    #[test]
    fn textless_and_inserted_pages_say_so_instead_of_returning_empty_text() {
        let scanned = [TextChar { ch: ' ', bounds: None, ink_bounds: None }];
        for (chars, phrase) in [(Some(&scanned[..]), "no selectable text"), (Some(&[][..]), "no selectable text"), (None, "Blank page inserted")] {
            let read = read(1, chars, None, options(TextDetail::Text)).unwrap();
            assert_eq!(read.text_layer, TextLayer::None);
            assert!(read.note.as_deref().unwrap().contains(phrase));
            let json = serde_json::to_value(&read).unwrap();
            assert!(json.get("text").is_none(), "no empty text that looks like a blank page");
            assert_eq!(json["text_layer"], "none");
        }
    }

    #[test]
    fn exported_boxes_round_outward_and_clamp_to_the_visible_page() {
        let geometry = PageGeometry { rotation: 1, bounds: PdfBox { left: 36.0, bottom: 36.0, right: 576.0, top: 756.0 } };
        let b = export(PdfBox { left: 100.004, bottom: 30.0, right: 200.001, top: 40.126 }, Some(geometry));
        assert_eq!(b, PdfRect { left: 100.0, bottom: 36.0, right: 200.01, top: 40.13 });
        // Entirely outside the visible page: reported where it is, not collapsed.
        let outside = export(PdfBox { left: 0.0, bottom: 0.0, right: 10.0, top: 10.0 }, Some(geometry));
        assert_eq!(outside, PdfRect { left: 0.0, bottom: 0.0, right: 10.0, top: 10.0 });
        for v in [123.45f32, 0.07, 611.99, 1234.56, -20.01] {
            let b = PdfBox { left: v, bottom: v, right: v + 1.0, top: v + 1.0 };
            let once = export(b, None);
            let again = export(PdfBox { left: once.left, bottom: once.bottom, right: once.right, top: once.top }, None);
            assert_eq!(once, again, "export is stable for {v}");
            assert_eq!(once.left, v);
        }
    }
}
