//! Positioned reads - text lines and words with boxes, and bounded paging.
//!
//! Groups a page's per-character boxes into approximate runs ("lines") and
//! words, filters them to a region and pages the result, so a caller can point
//! at text the app already located. Grouping is deliberately simple: PDFium's
//! text order, split at its line breaks, at wide gaps, where consecutive glyphs
//! leave the run's established direction, and every `MAX_LINE_GLYPHS` glyphs.
//! No paragraph, column or table analysis is attempted.
//!
//! Boxes are PDF points in unrotated user space (bottom-left origin, crop
//! offsets included). `placeable` boxes lie inside the exact visible page and
//! are accepted as highlight quads; `extent` boxes only describe where
//! something is. Responses are budgeted by item count, boxes and serialized
//! bytes, and always make forward progress. Pure functions: run on the UI
//! thread without PDFium.
//!
//! PATH: src/control/text.rs
//! CONSUMED BY: src/app/control/reads.rs (read_text, search_results), src/app/control/markups (list extents)
use super::{Error, ErrorCode, PdfRect, TextDetail};
use crate::domain::{PageGeometry, PdfBox, TextChar};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CHARS: u32 = 20_000;
pub const MAX_CHARS: u32 = 100_000;
pub const DEFAULT_LINES: u32 = 200;
pub const DEFAULT_WORD_LINES: u32 = 100;
pub const MAX_LINES: u32 = 1_000;
/// A run longer than this is continued as a new line, bounding one line's size.
pub const MAX_LINE_GLYPHS: usize = 500;
/// Budget for one positioned response (lines, search results, annotations).
/// Plain text is bounded by its character limit instead.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_RESPONSE_BOXES: usize = 1_000;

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
    /// The exact visible page (crop box within the media box), in PDF points.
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
    /// The visible part of the run's glyph boxes; a valid highlight quad.
    /// Absent when the run lies wholly outside the visible page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<PdfRect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TextWord>>,
    /// Only part of the line lies in the requested region.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipped: bool,
    /// Wholly outside the visible page: readable, but nothing to place on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off_page: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct TextWord {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<PdfRect>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off_page: bool,
}

pub struct Options {
    pub detail: TextDetail,
    pub region: Option<PdfBox>,
    pub offset: u32,
    pub limit: Option<u32>,
}

impl Options {
    /// Whether answering needs the page's visible box as well as its text.
    pub fn positioned(&self) -> bool {
        self.detail != TextDetail::Text || self.region.is_some()
    }
}

/// A line as glyph indices into the page's characters, grouped into words.
/// Whitespace and control characters are separators, never members.
pub struct Line {
    pub words: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Flow {
    Free,
    Across,
    Down,
}

/// Group a page's characters, in PDFium order, into lines of words.
pub fn lines(chars: &[TextChar]) -> Vec<Line> {
    struct Run {
        lines: Vec<Line>,
        words: Vec<Vec<usize>>,
        word: Vec<usize>,
        glyphs: usize,
        last: Option<PdfBox>,
        flow: Flow,
    }
    impl Run {
        fn end_word(&mut self) {
            if !self.word.is_empty() {
                self.words.push(std::mem::take(&mut self.word));
            }
        }
        fn end_line(&mut self) {
            self.end_word();
            if !self.words.is_empty() {
                self.lines.push(Line { words: std::mem::take(&mut self.words) });
            }
            self.glyphs = 0;
            self.last = None;
            self.flow = Flow::Free;
        }
    }
    let mut run = Run { lines: Vec::new(), words: Vec::new(), word: Vec::new(), glyphs: 0, last: None, flow: Flow::Free };
    for (i, c) in chars.iter().enumerate() {
        if matches!(c.ch, '\r' | '\n' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            run.end_line();
            continue;
        }
        if c.ch.is_whitespace() {
            run.end_word();
            continue;
        }
        if c.ch.is_control() || c.ch == '\u{fffe}' {
            continue;
        }
        if run.glyphs >= MAX_LINE_GLYPHS {
            run.end_line();
        }
        if let (Some(prev), Some(b)) = (run.last, c.bounds) {
            match step(&prev, &b, run.flow) {
                None => run.end_line(),
                Some(flow) => run.flow = flow,
            }
        }
        run.word.push(i);
        run.glyphs += 1;
        if c.bounds.is_some() {
            run.last = c.bounds;
        }
    }
    run.end_line();
    run.lines
}

/// Whether glyph `b` continues the run ending at `a`, and the run's direction
/// after it; `None` starts a new line. A pair sharing a row (but not a column)
/// sets the run going across, and the reverse sets it going down; once set,
/// the run ends where a glyph leaves that row or column, so two baselines
/// touching at one corner are not joined.
fn step(a: &PdfBox, b: &PdfBox, flow: Flow) -> Option<Flow> {
    let size = |r: &PdfBox| r.width().max(r.height());
    let dx = (b.left - a.right).max(a.left - b.right).max(0.0);
    let dy = (b.bottom - a.top).max(a.bottom - b.top).max(0.0);
    if dx.max(dy) > 1.5 * size(a).min(size(b)) {
        return None;
    }
    let overlap = |lo: f32, hi: f32, lo2: f32, hi2: f32, span: f32| (hi.min(hi2) - lo.max(lo2)) >= 0.5 * span;
    let row = overlap(a.bottom, a.top, b.bottom, b.top, a.height().min(b.height()));
    let column = overlap(a.left, a.right, b.left, b.right, a.width().min(b.width()));
    match (flow, row, column) {
        (_, false, false) | (Flow::Across, false, _) | (Flow::Down, _, false) => None,
        (Flow::Free, true, false) => Some(Flow::Across),
        (Flow::Free, false, true) => Some(Flow::Down),
        (flow, _, _) => Some(flow),
    }
}

fn union(boxes: impl IntoIterator<Item = PdfBox>) -> Option<PdfBox> {
    boxes.into_iter().reduce(|a, b| PdfBox {
        left: a.left.min(b.left),
        bottom: a.bottom.min(b.bottom),
        right: a.right.max(b.right),
        top: a.top.max(b.top),
    })
}

/// The nearest 0.01 pt at or below `v` when that is representable, else `v`.
fn snap_down(v: f32) -> f32 {
    let scaled = v as f64 * 100.0;
    [scaled.round(), scaled.floor()].into_iter().map(|s| (s / 100.0) as f32).find(|r| *r <= v).unwrap_or(v)
}

fn snap_up(v: f32) -> f32 {
    let scaled = v as f64 * 100.0;
    [scaled.round(), scaled.ceil()].into_iter().map(|s| (s / 100.0) as f32).find(|r| *r >= v).unwrap_or(v)
}

pub fn rect(b: PdfBox) -> PdfRect {
    PdfRect { left: b.left, bottom: b.bottom, right: b.right, top: b.top }
}

/// Where something is: rounded outward to 0.01 pt, never inward. Not clamped
/// to the page and possibly zero in width or height (a horizontal line).
pub fn extent(b: PdfBox) -> PdfRect {
    PdfRect { left: snap_down(b.left), bottom: snap_down(b.bottom), right: snap_up(b.right), top: snap_up(b.top) }
}

/// The part of `b` on the visible page `page`, as a box a highlight quad
/// takes: covering that part, inside `page`, with positive size, rounded
/// outward to 0.01 pt where that stays inside. `None` when nothing of `b` is
/// visible; an off-page glyph never yields a sliver along the page edge.
pub fn placeable(b: PdfBox, page: PdfBox) -> Option<PdfRect> {
    let visible = PdfBox {
        left: b.left.max(page.left),
        bottom: b.bottom.max(page.bottom),
        right: b.right.min(page.right),
        top: b.top.min(page.top),
    };
    let finite = [visible.left, visible.bottom, visible.right, visible.top].iter().all(|v| v.is_finite());
    if !finite || visible.left >= visible.right || visible.bottom >= visible.top {
        return None;
    }
    Some(PdfRect {
        left: snap_down(visible.left).max(page.left),
        bottom: snap_down(visible.bottom).max(page.bottom),
        right: snap_up(visible.right).min(page.right),
        top: snap_up(visible.top).min(page.top),
    })
}

pub fn has_text(chars: &[TextChar]) -> bool {
    chars.iter().any(|c| c.bounds.is_some() && !c.ch.is_whitespace() && !c.ch.is_control())
}

/// Accumulates one response's items up to its count, box and byte budgets.
/// The first item is always admitted, so paging never stalls.
pub struct Budget {
    bytes: usize,
    boxes: usize,
    items: usize,
}

impl Budget {
    pub fn new() -> Self {
        Self { bytes: 0, boxes: 0, items: 0 }
    }
    pub fn admit<T: Serialize>(&mut self, item: &T, boxes: usize) -> bool {
        let bytes = serde_json::to_string(item).map_or(0, |s| s.len() + 1);
        if self.items > 0 && (self.bytes + bytes > MAX_RESPONSE_BYTES || self.boxes + boxes > MAX_RESPONSE_BOXES) {
            return false;
        }
        self.bytes += bytes;
        self.boxes += boxes;
        self.items += 1;
        true
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::new()
    }
}

/// Items `offset..` of `total`, built lazily by `build(i) -> (item, boxes)`,
/// stopping at `limit` or the response budget. Returns the items and the next
/// offset when more remain. Only the returned window is ever built.
pub fn window<T: Serialize>(total: usize, offset: usize, limit: usize, mut build: impl FnMut(usize) -> (T, usize)) -> Result<(Vec<T>, Option<usize>), Error> {
    if offset > total {
        return Err(Error::new(ErrorCode::InvalidParameters, format!("offset is past the end ({total} items)")));
    }
    let mut budget = Budget::new();
    let mut items = Vec::new();
    for i in offset..total.min(offset.saturating_add(limit)) {
        let (item, boxes) = build(i);
        if !budget.admit(&item, boxes) {
            break;
        }
        items.push(item);
    }
    let end = offset + items.len();
    Ok((items, (end < total).then_some(end)))
}

/// The continuation note for a truncated read.
pub fn continuation(command: &str, unit: &str, offset: usize, end: usize, total: usize, same: &str) -> String {
    format!("Truncated: returned {unit} {offset}..{end} of {total}. Repeat {command} with offset {end} and the same {same} for the next part; offsets are valid only for this document target.")
}

/// The positioned form of one line, clipped to `region`.
fn positioned(page: usize, n: usize, chars: &[TextChar], line: &Line, region: Option<&PdfBox>, words: bool, crop: PdfBox) -> (TextLine, usize) {
    let keep = |i: &usize| match region {
        None => true,
        Some(area) => chars[*i].bounds.is_some_and(|b| {
            let (x, y) = b.center();
            area.contains(x, y)
        }),
    };
    let mut clipped = false;
    let mut texts = Vec::new();
    let mut boxes = Vec::new();
    let mut word_items = Vec::new();
    for word in &line.words {
        let kept: Vec<usize> = word.iter().copied().filter(keep).collect();
        clipped |= kept.len() != word.len();
        if kept.is_empty() {
            continue;
        }
        let text: String = kept.iter().map(|&i| chars[i].ch).collect();
        let raw = union(kept.iter().filter_map(|&i| chars[i].bounds));
        boxes.extend(raw);
        if words {
            if let Some(raw) = raw {
                let bounds = placeable(raw, crop);
                word_items.push(TextWord { text: text.clone(), off_page: bounds.is_none(), bounds });
            }
        }
        texts.push(text);
    }
    let bounds = union(boxes).and_then(|b| placeable(b, crop));
    let count = 1 + word_items.len();
    let line = TextLine {
        id: format!("p{page}-l{n}"),
        text: texts.join(" "),
        off_page: bounds.is_none(),
        bounds,
        words: words.then_some(word_items),
        clipped,
    };
    (line, count)
}

/// Whether any glyph of `line` with a box has its centre in `region`.
fn shows(chars: &[TextChar], line: &Line, region: Option<&PdfBox>) -> bool {
    line.words.iter().flatten().any(|&i| {
        chars[i].bounds.is_some_and(|b| {
            let (x, y) = b.center();
            region.is_none_or(|area| area.contains(x, y))
        })
    })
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
/// inserted this session, which has no text to load. Positioned reads of a
/// page with text need its `geometry`.
pub fn read(page: usize, chars: Option<&[TextChar]>, geometry: Option<PageGeometry>, options: Options) -> Result<TextRead, Error> {
    let limit = checked_limit(&options)? as usize;
    let offset = options.offset as usize;
    let mut read = TextRead {
        page,
        detail: options.detail,
        text_layer: TextLayer::None,
        page_bounds: geometry.map(|g| rect(g.bounds)),
        text: String::new(),
        lines: Vec::new(),
        total: 0,
        offset,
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
    let crop = match geometry {
        Some(g) => g.bounds,
        None if options.positioned() => return Err(Error::new(ErrorCode::Busy, "The page's visible box has not loaded; retry shortly")),
        None => PdfBox { left: 0.0, bottom: 0.0, right: 0.0, top: 0.0 },
    };
    let region = options.region.as_ref();
    let (unit, same) = match options.detail {
        TextDetail::Text => {
            let end;
            match region {
                None => {
                    read.total = chars.len();
                    if offset > read.total {
                        return Err(Error::new(ErrorCode::InvalidParameters, format!("offset is past the end of the text ({} characters)", read.total)));
                    }
                    read.text = chars[offset..].iter().take(limit).map(|c| c.ch).collect();
                    end = (offset + limit).min(read.total);
                }
                Some(_) => {
                    let all = lines(chars);
                    let text = all
                        .iter()
                        .enumerate()
                        .filter(|(_, l)| shows(chars, l, region))
                        .map(|(n, l)| positioned(page, n, chars, l, region, false, crop).0.text)
                        .collect::<Vec<_>>()
                        .join("\n");
                    read.total = text.chars().count();
                    if offset > read.total {
                        return Err(Error::new(ErrorCode::InvalidParameters, format!("offset is past the end of the text ({} characters)", read.total)));
                    }
                    read.text = text.chars().skip(offset).take(limit).collect();
                    end = (offset + limit).min(read.total);
                }
            }
            read.next_offset = (end < read.total).then_some(end);
            ("characters", "page and region")
        }
        detail => {
            let all = lines(chars);
            let shown: Vec<usize> = (0..all.len()).filter(|&n| shows(chars, &all[n], region)).collect();
            read.total = shown.len();
            let words = detail == TextDetail::Words;
            let (items, next) = window(read.total, offset, limit, |i| positioned(page, shown[i], chars, &all[shown[i]], region, words, crop))?;
            read.lines = items;
            read.next_offset = next;
            ("lines", "page, detail and region")
        }
    };
    if let Some(end) = read.next_offset {
        read.truncated = true;
        read.note = Some(continuation("read_text", unit, offset, end, read.total, same));
    } else if read.total == 0 {
        read.note = Some("No text lies inside the requested region.".into());
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: PageGeometry = PageGeometry { rotation: 0, bounds: PdfBox { left: 0.0, bottom: 0.0, right: 2000.0, top: 2000.0 } };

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
    fn r(left: f32, bottom: f32, right: f32, top: f32) -> PdfRect {
        PdfRect { left, bottom, right, top }
    }

    #[test]
    fn lines_follow_breaks_and_split_scattered_labels_on_one_row() {
        let mut chars = row("GRID LINE C", 100.0, 700.0);
        chars.extend(brk());
        chars.extend(row("DRAWN", 100.0, 680.0));
        // PDFium joined a label far along the same row with a space.
        chars.push(TextChar { ch: ' ', bounds: None, ink_bounds: None });
        chars.extend(row("CHECKED", 400.0, 680.0));
        let read = read(2, Some(&chars), Some(PAGE), options(TextDetail::Words)).unwrap();
        assert_eq!(texts(&read), ["GRID LINE C", "DRAWN", "CHECKED"]);
        assert_eq!(read.lines[0].id, "p2-l0");
        let words: Vec<_> = read.lines[0].words.as_ref().unwrap().iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["GRID", "LINE", "C"]);
        assert_eq!(read.lines[2].bounds, Some(r(400.0, 680.0, 442.0, 692.0)));
        assert!(read.text.is_empty() && !read.truncated);
    }

    #[test]
    fn vertical_labels_stay_one_line_and_a_diagonal_jump_starts_another() {
        // A label running up the page: glyph boxes stacked in one column.
        let mut chars: Vec<_> = "NORTH".chars().enumerate().map(|(i, ch)| glyph(ch, 50.0, 100.0 + 7.0 * i as f32, 12.0, 7.0)).collect();
        // Next glyph sits beside and below, sharing no row or column, but close.
        chars.extend(row("A1", 64.0, 118.0));
        let read = read(1, Some(&chars), Some(PAGE), options(TextDetail::Lines)).unwrap();
        assert_eq!(texts(&read), ["NORTH", "A1"]);
        assert_eq!(read.lines[0].bounds, Some(r(50.0, 100.0, 62.0, 135.0)));
        assert!(read.lines[0].words.is_none());
    }

    #[test]
    fn a_run_keeps_its_direction_so_touching_baselines_split() {
        // A→B goes across; C sits under B, sharing only its column.
        let chars = [glyph('A', 80.0, 300.0, 6.0, 12.0), glyph('B', 86.0, 300.0, 6.0, 12.0), glyph('C', 86.0, 282.0, 6.0, 12.0), glyph('D', 92.0, 282.0, 6.0, 12.0)];
        let read = read(1, Some(&chars), Some(PAGE), options(TextDetail::Lines)).unwrap();
        assert_eq!(texts(&read), ["AB", "CD"]);
        // A genuine vertical label still holds together once it is going down.
        let column: Vec<_> = "ABCD".chars().enumerate().map(|(i, ch)| glyph(ch, 80.0, 300.0 - 12.0 * i as f32, 6.0, 12.0)).collect();
        assert_eq!(texts(&super::read(1, Some(&column), Some(PAGE), options(TextDetail::Lines)).unwrap()), ["ABCD"]);
    }

    #[test]
    fn regions_clip_lines_but_keep_whole_page_ids() {
        let mut chars = row("qty 12", 100.0, 700.0);
        chars.extend(brk());
        chars.extend(row("nut 400", 100.0, 680.0));
        let region = PdfBox { left: 120.0, bottom: 670.0, right: 200.0, top: 720.0 };
        let read = read(1, Some(&chars), Some(PAGE), Options { region: Some(region), ..options(TextDetail::Words) }).unwrap();
        assert_eq!(texts(&read), ["12", "400"]);
        assert_eq!(read.lines[1].id, "p1-l1");
        assert!(read.lines.iter().all(|l| l.clipped));
        let text = super::read(1, Some(&chars), Some(PAGE), Options { region: Some(region), ..options(TextDetail::Text) }).unwrap();
        assert_eq!(text.text, "12\n400");
        let empty = PdfBox { left: 0.0, bottom: 0.0, right: 10.0, top: 10.0 };
        let none = super::read(1, Some(&chars), Some(PAGE), Options { region: Some(empty), ..options(TextDetail::Lines) }).unwrap();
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
            let read = read(1, Some(&chars), Some(PAGE), Options { offset, limit: Some(2), ..options(TextDetail::Lines) }).unwrap();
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
        assert!(read(1, Some(&chars), Some(PAGE), Options { offset: 999, ..options(TextDetail::Lines) }).is_err());
        let long = row(&"x".repeat(25_000), 0.0, 0.0);
        let first = read(1, Some(&long), None, options(TextDetail::Text)).unwrap();
        assert_eq!((first.text.len(), first.next_offset), (DEFAULT_CHARS as usize, Some(DEFAULT_CHARS as usize)));
        assert_eq!(read(1, Some(&chars), None, options(TextDetail::Lines)).unwrap_err().code, ErrorCode::Busy, "positions wait for the visible box");
    }

    #[test]
    fn dense_pages_are_budgeted_and_paging_never_skips_or_stalls() {
        // 100 rows of 400 one-letter words, the shape that once returned 3 MB.
        let mut chars = Vec::new();
        for y in 0..100 {
            for x in 0..400 {
                chars.push(glyph('w', 10.0 * x as f32, 1500.0 - 14.0 * y as f32, 4.0, 12.0));
                chars.push(TextChar { ch: ' ', bounds: None, ink_bounds: None });
            }
            chars.extend(brk());
        }
        let mut offset = 0u32;
        let mut words = 0;
        let mut calls = 0;
        loop {
            let read = read(1, Some(&chars), Some(PAGE), Options { offset, ..options(TextDetail::Words) }).unwrap();
            let bytes = serde_json::to_string(&read).unwrap().len();
            let boxes: usize = read.lines.iter().map(|l| 1 + l.words.as_ref().unwrap().len()).sum();
            assert!(bytes <= MAX_RESPONSE_BYTES + 4096 && boxes <= MAX_RESPONSE_BOXES, "{bytes} bytes, {boxes} boxes");
            assert!(!read.lines.is_empty(), "every page makes progress");
            words += read.lines.iter().map(|l| l.words.as_ref().unwrap().len()).sum::<usize>();
            calls += 1;
            match read.next_offset {
                Some(next) => {
                    assert!(read.truncated);
                    assert_eq!(next, offset as usize + read.lines.len());
                    offset = next as u32;
                }
                None => break,
            }
        }
        assert_eq!(words, 40_000);
        assert!(calls > 1);
        // One unbroken run far longer than a line: split so each part fits.
        let giant: Vec<_> = (0..3000).flat_map(|x| [glyph('g', 4.0 * x as f32 * 0.1, 10.0, 0.4, 12.0), TextChar { ch: ' ', bounds: None, ink_bounds: None }]).collect();
        let read = read(1, Some(&giant), Some(PAGE), options(TextDetail::Words)).unwrap();
        assert_eq!(read.total, 3000 / MAX_LINE_GLYPHS);
        assert!(serde_json::to_string(&read).unwrap().len() <= MAX_RESPONSE_BYTES + 64 * 1024);
    }

    #[test]
    fn textless_and_inserted_pages_say_so_instead_of_returning_empty_text() {
        let scanned = [TextChar { ch: ' ', bounds: None, ink_bounds: None }];
        for (chars, phrase) in [(Some(&scanned[..]), "no selectable text"), (Some(&[][..]), "no selectable text"), (None, "Blank page inserted")] {
            let read = read(1, chars, None, options(TextDetail::Words)).unwrap();
            assert_eq!(read.text_layer, TextLayer::None);
            assert!(read.note.as_deref().unwrap().contains(phrase));
            let json = serde_json::to_value(&read).unwrap();
            assert!(json.get("text").is_none(), "no empty text that looks like a blank page");
            assert_eq!(json["text_layer"], "none");
        }
    }

    #[test]
    fn off_page_glyphs_are_never_placeable_and_page_bounds_are_exact() {
        let crop = PdfBox { left: 36.005, bottom: 34.003, right: 580.004, top: 750.005 };
        let geometry = PageGeometry { rotation: 1, bounds: crop };
        let chars = [
            // Wholly left of the crop, ending just short of it.
            glyph('X', 30.0, 100.0, 6.001, 10.0),
            TextChar { ch: '\n', bounds: None, ink_bounds: None },
            // Straddling the crop's left edge.
            glyph('Y', 34.0, 200.0, 6.0, 10.0),
            TextChar { ch: '\n', bounds: None, ink_bounds: None },
            // A sliver of positive width that rounding must not collapse.
            TextChar { ch: 'Z', bounds: Some(PdfBox { left: 109.99995, bottom: 300.0, right: 110.00005, top: 310.0 }), ink_bounds: None },
        ];
        let read = read(1, Some(&chars), Some(geometry), options(TextDetail::Words)).unwrap();
        assert_eq!(read.page_bounds, Some(rect(crop)), "reported exactly, not rounded");
        let x = &read.lines[0];
        assert!(x.off_page && x.bounds.is_none() && x.words.as_ref().unwrap()[0].off_page);
        assert_eq!(x.text, "X", "off-page text is still readable");
        let y = read.lines[1].bounds.unwrap();
        assert_eq!(y.left, 36.005);
        assert!(y.right > y.left && y.right <= crop.right);
        let z = read.lines[2].bounds.unwrap();
        assert!(z.left < z.right && z.left <= 109.99995 && z.right >= 110.00005);
        let json = serde_json::to_value(&read).unwrap();
        assert!(json["lines"][0].get("bounds").is_none() && json["lines"][0]["off_page"] == true);
    }

    #[test]
    fn exported_boxes_round_outward_stay_inside_and_are_stable() {
        let crop = PdfBox { left: 36.0, bottom: 36.0, right: 576.0, top: 756.0 };
        let b = placeable(PdfBox { left: 100.004, bottom: 30.0, right: 200.001, top: 40.126 }, crop).unwrap();
        assert_eq!(b, r(100.0, 36.0, 200.01, 40.13));
        assert_eq!(placeable(PdfBox { left: 0.0, bottom: 0.0, right: 10.0, top: 10.0 }, crop), None);
        assert_eq!(placeable(PdfBox { left: 575.999, bottom: 100.0, right: 576.004, top: 110.0 }, crop).unwrap().right, 576.0);
        for v in [123.45f32, 36.07, 511.99, 234.56, 40.01] {
            let b = PdfBox { left: v, bottom: v, right: v + 1.0, top: v + 1.0 };
            let once = placeable(b, crop).unwrap();
            let again = placeable(PdfBox { left: once.left, bottom: once.bottom, right: once.right, top: once.top }, crop).unwrap();
            assert_eq!(once, again, "export is stable for {v}");
            assert_eq!(once.left, v);
        }
        let line = extent(PdfBox { left: 10.0, bottom: 200.0, right: 90.004, top: 200.0 });
        assert_eq!(line, r(10.0, 200.0, 90.01, 200.0), "an extent may have no height");
    }
}
