//! What a text box says, and how: paragraphs of runs of text, each run in a
//! font, size and colour of its own, laid out in the box by the box's own
//! settings -- alignment, spacing, lists, padding, fit or an embedded Markdown theme.
//!
//! The box itself is the markup's geometry: its four corners, the text's
//! bottom left first and on round anticlockwise, as a clip's are. Its border
//! and background are the markup's `Style`. Callout controls are PDF points;
//! the view and PDF appearance share the curved leader's drawing geometry.
//!
//! PATH: crates/markup-model/src/text.rs
//! CONSUMED BY: markup editing, text layout and PDF appearances

use serde::{Deserialize, Serialize};

use crate::geom::{quadratic_bounds, quadratic_point, Pt, Rect};
use crate::markup::Rgb;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListStyle { #[default] None, Bullets, Numbered }

/// Paragraph defaults for the box. List markers are generated during layout,
/// not inserted into the editable text or its character ranges.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Flow {
    pub line_spacing: f32,
    pub paragraph_spacing: f32,
    pub indent: f32,
    pub list: ListStyle,
}

impl Default for Flow {
    fn default() -> Self { Self { line_spacing: 1.0, paragraph_spacing: 0.0, indent: 0.0, list: ListStyle::None } }
}

impl Flow {
    pub fn valid(self) -> bool {
        (0.5..=4.0).contains(&self.line_spacing) && (0.0..=1000.0).contains(&self.paragraph_spacing) && (0.0..=1000.0).contains(&self.indent)
    }
}

/// Portable snapshot, never a lookup into the author’s profile. Document styles
/// seed subsequent frames; individual overrides travel with their own frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownTheme {
    pub name: String,
    pub css: String,
    #[serde(default)]
    pub document: bool,
    /// Retain the document default when its last frame gets an individual override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<ThemeBase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeBase {
    pub name: String,
    pub css: String,
}

impl MarkdownTheme {
    pub fn base(&self) -> Option<ThemeBase> {
        if self.document { Some(ThemeBase { name: self.name.clone(), css: self.css.clone() }) }
        else { self.inherited.clone() }
    }
}

/// A text box's words and how they're set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextBox {
    /// In a Markdown frame these paragraphs are the editable source, not the rendered text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markdown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_theme: Option<Box<MarkdownTheme>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Box<crate::story::Link>>,
    pub paragraphs: Vec<Paragraph>,
    #[serde(default)]
    pub flow: Flow,
    /// Where the text sits up and down the box.
    #[serde(default)]
    pub valign: VAlign,
    /// Points between the box's edge and the text.
    #[serde(default = "default_padding")]
    pub padding: f64,
    /// Whether text too big for the box is made smaller until it fits,
    /// rather than running out of it.
    #[serde(default = "yes")]
    pub fit: bool,
    /// Where the box's arrow points, in user space, if it has one. The arrow
    /// runs from the nearest side of the box; moving the box leaves it
    /// pointing at the same place.
    #[serde(default)]
    pub callout: Option<Pt>,
    /// Quadratic Bézier control in user space; absent for a straight leader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callout_control: Option<Pt>,
}

/// Curved leader shaft and tangent-aligned arrowhead, in one coordinate space.
/// The shaft is an exact subcurve, ending inside the head rather than leaving
/// a stroke cap exposed at the tip.
#[derive(Clone, Copy, Debug)]
pub struct CurvedCallout {
    pub from: Pt,
    pub control: Pt,
    pub end: Pt,
    pub head: [Pt; 3],
}

impl CurvedCallout {
    pub fn new(from: Pt, control: Pt, tip: Pt, head_length: f64) -> Option<Self> {
        let (leg, chord) = (tip - control, tip - from);
        let tangent = if leg.len() > f64::EPSILON { leg } else { chord };
        let length = tangent.len();
        if !length.is_finite() || length <= f64::EPSILON {
            return None;
        }
        let axis = tangent * (1.0 / length);
        let normal = Pt::new(-axis.y, axis.x);
        let base = tip - axis * head_length;
        let wing = normal * (head_length * 0.4);

        // Walk backwards from the tip within the triangle. A quadratic can
        // double back, so search each triangle edge's first exit separately:
        // each side starts at zero and has at most one positive crossing;
        // along the tangent, stop at the projection's first maximum.
        let speed = 2.0 * leg.dot(axis);
        let accel = chord.dot(axis) - speed;
        let mut trim = if accel < 0.0 { (-speed / (2.0 * accel)).min(1.0) } else { 1.0 };
        let side = chord.dot(normal).abs();
        if side > 0.0 {
            let denominator = side - 0.4 * accel;
            if denominator > 0.0 {
                trim = trim.min(0.4 * speed / denominator);
            }
        }
        if trim * (speed + accel * trim) > head_length * 0.75 {
            let (mut lo, mut hi) = (0.0, trim);
            for _ in 0..24 {
                let mid = (lo + hi) * 0.5;
                if mid * (speed + accel * mid) > head_length * 0.75 { hi = mid; } else { lo = mid; }
            }
            trim = lo;
        }
        let t = 1.0 - trim;
        Some(Self { from, control: from * (1.0 - t) + control * t, end: quadratic_point(from, control, tip, t), head: [tip, base + wing, base - wing] })
    }

    /// Bounds of the round-stroked shaft and filled head after a rigid mapping.
    pub fn bounds(self, width: f64, map: impl Fn(Pt) -> Pt) -> Rect {
        let [tip, left, right] = self.head.map(&map);
        quadratic_bounds(map(self.from), map(self.control), map(self.end)).expand(width / 2.0)
            .union(Rect::from_corners(tip, tip)).union(Rect::from_corners(left, right))
    }
}

/// One paragraph: runs of text in one line of flow, aligned as a whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paragraph {
    pub runs: Vec<Run>,
    #[serde(default)]
    pub align: HAlign,
}

/// Text in one format.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub format: RunFormat,
}

/// How a run of text looks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunFormat {
    /// The font family, by the name it's installed under.
    pub font: String,
    /// Points.
    pub size: f64,
    /// Additional letter spacing in ems, including at mixed-format boundaries.
    #[serde(default)]
    pub tracking: f32,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    pub colour: Rgb,
}

impl Default for RunFormat {
    fn default() -> Self {
        RunFormat { font: "Arial".to_owned(), size: 12.0, tracking: 0.0, bold: false, italic: false, underline: false, colour: [0.0, 0.0, 0.0] }
    }
}

impl RunFormat {
    /// This format with what changed from `before` to `after` changed in it
    /// too, and the rest left as it is: how one change goes to text in
    /// several formats without making them all one.
    pub fn carry(&mut self, before: &RunFormat, after: &RunFormat) {
        if before.font != after.font {
            self.font = after.font.clone();
        }
        if before.size != after.size {
            self.size = after.size;
        }
        if before.tracking != after.tracking { self.tracking = after.tracking; }
        if before.bold != after.bold {
            self.bold = after.bold;
        }
        if before.italic != after.italic {
            self.italic = after.italic;
        }
        if before.underline != after.underline {
            self.underline = after.underline;
        }
        if before.colour != after.colour {
            self.colour = after.colour;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HAlign {
    #[default]
    Left,
    Centre,
    Right,
    Justify,
}

impl HAlign {
    pub const ALL: [HAlign; 4] = [HAlign::Left, HAlign::Centre, HAlign::Right, HAlign::Justify];

    pub fn label(self) -> &'static str {
        match self {
            HAlign::Left => "Left",
            HAlign::Centre => "Centre",
            HAlign::Right => "Right",
            HAlign::Justify => "Justify",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VAlign {
    #[default]
    Top,
    Middle,
    Bottom,
}

impl VAlign {
    pub const ALL: [VAlign; 3] = [VAlign::Top, VAlign::Middle, VAlign::Bottom];

    pub fn label(self) -> &'static str {
        match self {
            VAlign::Top => "Top",
            VAlign::Middle => "Middle",
            VAlign::Bottom => "Bottom",
        }
    }
}

impl TextBox {
    /// A box holding `text`, one paragraph a line of it, all in `format`.
    pub fn plain(text: &str, format: &RunFormat, align: HAlign) -> TextBox {
        TextBox { markdown: false, markdown_theme: None, link: None, paragraphs: paragraphs_of(text, format, align), flow: Flow::default(), valign: VAlign::Top, padding: default_padding(), fit: true, callout: None, callout_control: None }
    }

    pub fn markdown(source: &str) -> Self {
        Self { markdown: true, fit: false, ..Self::plain(source, &RunFormat::default(), HAlign::Left) }
    }

    /// Its words, a line to a paragraph.
    pub fn text(&self) -> String {
        let lines: Vec<String> = self.paragraphs.iter().map(|p| p.runs.iter().map(|r| r.text.as_str()).collect()).collect();
        lines.join("\n")
    }

    /// The format text typed at the end takes: the last run's, or the first
    /// there is.
    pub fn format(&self) -> RunFormat {
        let runs = self.paragraphs.iter().flat_map(|p| &p.runs);
        runs.clone().last().or_else(|| runs.clone().next()).map(|r| r.format.clone()).unwrap_or_default()
    }

    /// How the first paragraph is aligned, which the box's setting shows.
    pub fn align(&self) -> HAlign {
        self.paragraphs.first().map_or(HAlign::Left, |p| p.align)
    }

    /// The same words, all in `format` and aligned `align`.
    pub fn restyled(&self, format: &RunFormat, align: HAlign) -> TextBox {
        TextBox { paragraphs: paragraphs_of(&self.text(), format, align), ..self.clone() }
    }

    /// The same words and settings, the text changed to `text`, in the format
    /// it had.
    pub fn retyped(&self, text: &str) -> TextBox {
        TextBox { paragraphs: paragraphs_of(text, &self.format(), self.align()), ..self.clone() }
    }

    /// Every paragraph aligned `align`.
    pub fn aligned(&self, align: HAlign) -> TextBox {
        let mut aligned = self.clone();
        aligned.paragraphs.iter_mut().for_each(|p| p.align = align);
        aligned
    }

    /// How many characters it holds, a paragraph's end counting as one --
    /// as its `text()` has them, and an editor counts them.
    pub fn char_len(&self) -> usize {
        self.paragraphs.iter().map(|p| p.runs.iter().map(|r| r.text.chars().count()).sum::<usize>()).sum::<usize>() + self.paragraphs.len().saturating_sub(1)
    }

    /// The format text typed at character `at` takes: the character's before
    /// it, or at the start of a paragraph, the first in it.
    pub fn format_at(&self, at: usize) -> RunFormat {
        let flat = Flat::of(self);
        let before = at.checked_sub(1).and_then(|b| flat.cells.get(b)).filter(|(ch, _)| *ch != '\n');
        before.or_else(|| flat.cells.get(at)).map_or(flat.end, |(_, f)| f.clone())
    }

    /// The formats of the characters in `range`, paragraph ends included, so
    /// an empty paragraph picked out has its own; for an empty range, the
    /// one typing there would take.
    pub fn formats_in(&self, range: std::ops::Range<usize>) -> Vec<RunFormat> {
        let flat = Flat::of(self);
        let end = range.end.min(flat.cells.len());
        if range.start >= end {
            return vec![self.format_at(range.start)];
        }
        let mut formats: Vec<RunFormat> = Vec::new();
        for (_, f) in &flat.cells[range.start..end] {
            if !formats.contains(f) {
                formats.push(f.clone());
            }
        }
        formats
    }

    /// The characters in `range` restyled by `change`. Reaching the end, it
    /// restyles what's typed after the last character too.
    pub fn restyled_range(&self, range: std::ops::Range<usize>, change: impl Fn(&mut RunFormat)) -> TextBox {
        let mut flat = Flat::of(self);
        let end = range.end.min(flat.cells.len());
        for (_, f) in flat.cells.iter_mut().take(end).skip(range.start) {
            change(f);
        }
        if range.end >= flat.cells.len() && range.start < range.end.max(1) {
            change(&mut flat.end);
        }
        flat.into_box(self)
    }

    /// The characters in `range` replaced by `text`, in `format`: what an
    /// editor does as it's typed into. A line break in `text` starts a new
    /// paragraph, aligned as the one it broke.
    pub fn replaced(&self, range: std::ops::Range<usize>, text: &str, format: &RunFormat) -> TextBox {
        let mut flat = Flat::of(self);
        let end = range.end.min(flat.cells.len());
        let start = range.start.min(end);
        let paragraph = flat.cells[..start].iter().filter(|(ch, _)| *ch == '\n').count();
        let removed = flat.cells[start..end].iter().filter(|(ch, _)| *ch == '\n').count();
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let added = text.matches('\n').count();
        // Typing into an empty box from the start takes its format for the
        // end as well, which is what's typed next.
        if flat.cells.is_empty() {
            flat.end = format.clone();
        }
        flat.cells.splice(start..end, text.chars().map(|ch| (ch, format.clone())));
        let align = flat.aligns[paragraph];
        flat.aligns.splice(paragraph + 1..paragraph + 1 + removed, std::iter::repeat_n(align, added));
        flat.into_box(self)
    }

    /// `edited` as the edit from this box's words to it: what's the same at
    /// either end kept as it was, and what's new in between typed in
    /// `format`, or in the format where it's typed.
    pub fn edited(&self, edited: &str, format: Option<&RunFormat>) -> TextBox {
        let old: Vec<char> = self.text().chars().collect();
        let new: Vec<char> = edited.chars().collect();
        let same_start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - same_start;
        let same_end = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        let typed: String = new[same_start..new.len() - same_end].iter().collect();
        let format = format.cloned().unwrap_or_else(|| self.format_at(same_start));
        self.replaced(same_start..old.len() - same_end, &typed, &format)
    }
}

/// A box's words a character at a time, each with its format, a paragraph's
/// end as a line break in the format of the paragraph's last run -- which an
/// empty one keeps as its own -- and the last paragraph's end apart.
struct Flat {
    cells: Vec<(char, RunFormat)>,
    end: RunFormat,
    aligns: Vec<HAlign>,
}

impl Flat {
    fn of(text: &TextBox) -> Flat {
        let mut cells = Vec::new();
        let mut end = RunFormat::default();
        let last = text.paragraphs.len().saturating_sub(1);
        for (i, paragraph) in text.paragraphs.iter().enumerate() {
            for run in &paragraph.runs {
                cells.extend(run.text.chars().map(|ch| (ch, run.format.clone())));
            }
            let own = paragraph.runs.last().map_or_else(RunFormat::default, |r| r.format.clone());
            if i < last {
                cells.push(('\n', own));
            } else {
                end = own;
            }
        }
        let mut aligns: Vec<HAlign> = text.paragraphs.iter().map(|p| p.align).collect();
        if aligns.is_empty() {
            aligns.push(HAlign::Left);
        }
        Flat { cells, end, aligns }
    }

    /// Back into paragraphs of runs, each run as long as its format lasts.
    fn into_box(self, like: &TextBox) -> TextBox {
        let mut paragraphs = Vec::with_capacity(self.aligns.len());
        let mut runs: Vec<Run> = Vec::new();
        let mut finish = |runs: &mut Vec<Run>, own: &RunFormat| {
            if runs.is_empty() {
                runs.push(Run { text: String::new(), format: own.clone() });
            }
            let align = self.aligns.get(paragraphs.len()).copied().unwrap_or_default();
            paragraphs.push(Paragraph { runs: std::mem::take(runs), align });
        };
        for (ch, format) in &self.cells {
            if *ch == '\n' {
                finish(&mut runs, format);
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.format == *format => run.text.push(*ch),
                _ => runs.push(Run { text: ch.to_string(), format: format.clone() }),
            }
        }
        finish(&mut runs, &self.end);
        TextBox { paragraphs, ..like.clone() }
    }
}

/// A box placed on a page by its corners -- its bottom left first, on round
/// anticlockwise -- as a text box and a clip are: where it is, which way its
/// right and up run in user space, and how big it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub origin: Pt,
    /// Unit vectors along the box's bottom and up its left side.
    pub across: Pt,
    pub up: Pt,
    pub width: f64,
    pub height: f64,
}

impl Frame {
    /// The frame `corners` make; `None` unless they're four with a size.
    pub fn of(corners: &[Pt]) -> Option<Frame> {
        let [origin, right, _, top] = corners else { return None };
        let (along, rise) = (*right - *origin, *top - *origin);
        let (width, height) = (along.len(), rise.len());
        (width > 0.0 && height > 0.0).then(|| Frame { origin: *origin, across: along * (1.0 / width), up: rise * (1.0 / height), width, height })
    }

    /// A point `x` along and `y` up the box, in user space.
    pub fn to_user(&self, x: f64, y: f64) -> Pt {
        self.origin + self.across * x + self.up * y
    }

    /// A point in user space as how far along and up the box it is.
    pub fn to_box(&self, p: Pt) -> (f64, f64) {
        let d = p - self.origin;
        (d.dot(self.across), d.dot(self.up))
    }

    /// The matrix from the box's space to user space, as PDF writes one.
    pub fn matrix(&self) -> [f64; 6] {
        [self.across.x, self.across.y, self.up.x, self.up.y, self.origin.x, self.origin.y]
    }

    /// The corners of the same box `width` by `height`, its bottom left
    /// where it is.
    pub fn corners(&self, width: f64, height: f64) -> Vec<Pt> {
        vec![self.to_user(0.0, 0.0), self.to_user(width, 0.0), self.to_user(width, height), self.to_user(0.0, height)]
    }
}

/// A box's `corners` with corner `corner` taken to `to` and the one across
/// from it kept where it is: any shape, but the same way up, and never less
/// than `least` points along either side -- however far the pointer strays.
pub fn box_resized(corners: &[Pt], corner: usize, to: Pt, least: f64) -> Option<Vec<Pt>> {
    let frame = Frame::of(corners)?;
    if corner > 3 {
        return None;
    }
    // Each corner as a place on the box, 0 or 1 along and up it.
    let unit = |k: usize| match k {
        0 => (0.0, 0.0),
        1 => (1.0, 0.0),
        2 => (1.0, 1.0),
        _ => (0.0, 1.0),
    };
    let opposite = (corner + 2) % 4;
    let fixed = corners[opposite];
    let (dx, dy) = { let d = to - fixed; (d.dot(frame.across), d.dot(frame.up)) };
    let ((cx, cy), (ox, oy)) = (unit(corner), unit(opposite));
    // Along each side, only as far as the right way from the fixed corner.
    let width = (dx * (cx - ox)).max(least);
    let height = (dy * (cy - oy)).max(least);
    Some(
        (0..4)
            .map(|k| {
                let (x, y) = unit(k);
                fixed + frame.across * (width * (x - ox)) + frame.up * (height * (y - oy))
            })
            .collect(),
    )
}

/// Where a box's arrow leaves it for `tip`, in the box's space: the middle
/// of whichever side is nearest the tip.
pub fn callout_start(width: f64, height: f64, (x, y): (f64, f64)) -> (f64, f64) {
    let sides = [(0.0, height / 2.0), (width, height / 2.0), (width / 2.0, 0.0), (width / 2.0, height)];
    sides.into_iter().min_by(|a, b| ((a.0 - x).hypot(a.1 - y)).total_cmp(&(b.0 - x).hypot(b.1 - y))).unwrap_or((0.0, 0.0))
}

fn paragraphs_of(text: &str, format: &RunFormat, align: HAlign) -> Vec<Paragraph> {
    text.split('\n')
        .map(|line| Paragraph { runs: vec![Run { text: line.trim_end_matches('\r').to_owned(), format: format.clone() }], align })
        .collect()
}

fn default_padding() -> f64 {
    4.0
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_holds_a_paragraph_a_line_and_gives_its_words_back() {
        let format = RunFormat { size: 18.0, ..RunFormat::default() };
        let text = TextBox::plain("Existing kerb\nto be removed", &format, HAlign::Centre);
        assert_eq!(text.paragraphs.len(), 2);
        assert_eq!(text.text(), "Existing kerb\nto be removed");
        assert_eq!((text.format().size, text.align()), (18.0, HAlign::Centre));
        let bold = RunFormat { bold: true, ..format };
        let restyled = text.restyled(&bold, HAlign::Right);
        assert!(restyled.paragraphs.iter().flat_map(|p| &p.runs).all(|r| r.format.bold));
        assert_eq!(restyled.retyped("New kerb").text(), "New kerb");
        assert!(restyled.retyped("New kerb").format().bold, "retyped in the format it had");
    }

    #[test]
    fn a_box_resizes_by_a_corner_keeping_the_one_across_it_and_its_way_up() {
        let square = vec![Pt::new(0.0, 0.0), Pt::new(100.0, 0.0), Pt::new(100.0, 50.0), Pt::new(0.0, 50.0)];
        let wider = box_resized(&square, 2, Pt::new(200.0, 80.0), 5.0).unwrap();
        assert_eq!(wider, vec![Pt::new(0.0, 0.0), Pt::new(200.0, 0.0), Pt::new(200.0, 80.0), Pt::new(0.0, 80.0)], "any shape");
        let past = box_resized(&square, 2, Pt::new(-50.0, -50.0), 5.0).unwrap();
        assert_eq!(past[2], Pt::new(5.0, 5.0), "never turned inside out, never below the least");
        let by_bottom_left = box_resized(&square, 0, Pt::new(-20.0, -10.0), 5.0).unwrap();
        assert_eq!((by_bottom_left[0], by_bottom_left[2]), (Pt::new(-20.0, -10.0), Pt::new(100.0, 50.0)));
        let frame = Frame::of(&square).unwrap();
        assert_eq!((frame.width, frame.height, frame.to_box(Pt::new(30.0, 20.0))), (100.0, 50.0, (30.0, 20.0)));
        assert_eq!(callout_start(100.0, 50.0, (-40.0, 25.0)), (0.0, 25.0), "an arrow to the left leaves by the left side");
    }

    fn runs(text: &TextBox) -> Vec<Vec<(String, bool)>> {
        text.paragraphs.iter().map(|p| p.runs.iter().map(|r| (r.text.clone(), r.format.bold)).collect()).collect()
    }

    #[test]
    fn part_of_a_box_is_restyled_and_typing_takes_the_format_before_it() {
        let text = TextBox::plain("Existing kerb\nto go", &RunFormat::default(), HAlign::Centre);
        assert_eq!(text.char_len(), 19);
        let bold = text.restyled_range(9..13, |f| f.bold = true);
        assert_eq!(runs(&bold), vec![vec![("Existing ".into(), false), ("kerb".into(), true)], vec![("to go".into(), false)]]);
        assert_eq!(bold.formats_in(5..11).len(), 2, "mixed");
        assert!(bold.format_at(13).bold, "typed at the end of the bold word, bold");
        assert!(!bold.format_at(14).bold, "at the start of the next paragraph, as that one starts");

        // Typed in, deleted, and broken into paragraphs, the formats stay.
        let typed = bold.edited("Existing kerbs\nto go", None);
        assert_eq!(runs(&typed)[0], vec![("Existing ".into(), false), ("kerbs".into(), true)]);
        let red = RunFormat { colour: [1.0, 0.0, 0.0], ..RunFormat::default() };
        let broken = typed.edited("Existing\nkerbs\nto go", Some(&red));
        assert_eq!(broken.paragraphs.len(), 3);
        assert!(broken.paragraphs.iter().all(|p| p.align == HAlign::Centre), "a new paragraph aligned as the one it broke");
        assert_eq!(broken.text(), "Existing\nkerbs\nto go");
        let joined = broken.edited("Existingkerbs\nto go", None);
        assert_eq!(runs(&joined)[0], vec![("Existing".into(), false), ("kerbs".into(), true)]);

        // An empty paragraph keeps its own format, which typing there takes.
        let gap = text.edited("Existing kerb\n\nto go", None).restyled_range(14..15, |f| f.size = 30.0);
        assert_eq!(gap.paragraphs[1].runs[0].format.size, 30.0);
        assert_eq!(gap.edited("Existing kerb\nA\nto go", None).paragraphs[1].runs[0].format.size, 30.0);

        // Into an empty box, in the format typing started with.
        let empty = TextBox::plain("", &RunFormat::default(), HAlign::Left);
        let started = empty.edited("Hi", Some(&red));
        assert_eq!(started.format_at(2).colour, [1.0, 0.0, 0.0]);
        assert_eq!(started.format(), red);
    }

    #[test]
    fn a_box_reads_back_as_it_was_written() {
        let mut text = TextBox::plain("A\nB", &RunFormat::default(), HAlign::Left);
        text.callout = Some(Pt::new(10.0, 20.0));
        let back: TextBox = serde_json::from_str(&serde_json::to_string(&text).unwrap()).unwrap();
        assert_eq!(back, text);
    }
}
