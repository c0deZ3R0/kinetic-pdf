//! Vector reads - the fills and strokes a page's own content paints, for
//! assistants that trace and measure a drawing.
//!
//! Each immutable document revision (`document::Snapshot`) owns one `Cache`.
//! Pages are read on a background thread from that revision's bytes, by the
//! GPU page interpreter in recording mode (`gpu_lines::page_paths`): never on
//! the UI thread and never with PDFium. The thread keeps the parsed document
//! while pages are asked for and ends after a minute idle. Points are PDF
//! points in the page's unrotated user space, crop offsets included.
//!
//! Shape ids carry a tag for the revision and page, so an id read from one
//! revision or page is refused on another rather than naming a different shape.
//!
//! PATH: src/vectors.rs
//! CONSUMED BY: src/document.rs (a cache per revision), src/app/control/vectors.rs

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use gpu_lines::{lopdf, Limits, PagePaths, PaintedPath, Rule};
use markup_model::geom::{self, Pt, Rect};
use markup_model::outline::{self, CleanError, CleanOptions, Cleaned, FillRule, Subpath};

/// Curves are flattened to within this many points.
pub const FLATTEN_TOLERANCE: f32 = 0.05;

/// A page's paths and points held at most; a page over either is read up to
/// it and marked truncated.
pub const LIMITS: Limits = Limits { paths: 200_000, points: 4_000_000 };

/// Memory a revision's pages may hold before the least recently used go.
const BUDGET: usize = 256 << 20;

/// How long the reading thread keeps the parsed document with nothing to do.
const IDLE: Duration = Duration::from_secs(60);

/// One painted path and where it is.
#[derive(Debug)]
pub struct Shape {
    /// Its place in the page's painting order: later shapes cover earlier.
    pub order: usize,
    pub path: PaintedPath,
    pub bounds: Rect,
}

impl Shape {
    /// The area its fill paints by its fill rule, in square points.
    pub fn painted_area(&self) -> Option<f64> {
        self.path.fill.as_ref().and_then(|fill| fill.area).map(f64::from)
    }

    /// How far its stroke runs, scaled by `sx` and `sy` per axis (1 for
    /// points); `None` if it isn't stroked.
    pub fn stroke_length(&self, sx: f64, sy: f64) -> Option<f64> {
        self.path.stroke.as_ref()?;
        let lengths = self.path.subpaths.iter().map(|subpath| {
            let points = points_of(&subpath.points);
            if subpath.closed {
                geom::ring_perimeter(&points, sx, sy)
            } else {
                geom::path_length(&points, sx, sy)
            }
        });
        Some(lengths.sum())
    }

    /// Whether it lies wholly outside the page's visible area.
    pub fn off_page(&self, visible: &Rect) -> bool {
        !self.bounds.intersects(visible)
    }

    /// Whether a clip hides part of what the outline covers.
    pub fn clipped(&self) -> bool {
        self.path.clip.is_some_and(|[left, bottom, right, top]| {
            let clip = Rect::from_corners(Pt::new(left.into(), bottom.into()), Pt::new(right.into(), top.into()));
            !clip.contains_rect(&self.bounds)
        })
    }

    /// Its outline cleaned into simple polygons. A fill is cleaned by its
    /// fill rule; a shape that is only stroked needs every subpath closed.
    pub fn outline(&self) -> Result<Cleaned, CleanError> {
        let subpaths: Vec<Subpath> = self.path.subpaths.iter().map(|s| Subpath { points: points_of(&s.points), closed: s.closed }).collect();
        let (rule, must_close) = match &self.path.fill {
            Some(fill) if fill.rule == Rule::EvenOdd => (FillRule::EvenOdd, false),
            Some(_) => (FillRule::NonZero, false),
            None => (FillRule::NonZero, true),
        };
        outline::clean(&subpaths, rule, must_close, CleanOptions::default())
    }
}

fn points_of(points: &[[f32; 2]]) -> Vec<Pt> {
    points.iter().map(|&[x, y]| Pt::new(x.into(), y.into())).collect()
}

/// A page's painted paths, in painting order.
#[derive(Debug)]
pub struct PageVectors {
    pub shapes: Vec<Shape>,
    /// The page's visible area: its crop box within its media box.
    pub visible: Rect,
    /// Whether `LIMITS` cut the page short.
    pub truncated: bool,
    /// Content the reader couldn't follow, with counts, which may hide or
    /// change shapes.
    pub not_read: Vec<String>,
    bytes: usize,
}

impl PageVectors {
    pub fn from_paths(paths: PagePaths) -> PageVectors {
        let [left, bottom, right, top] = paths.visible.map(f64::from);
        let visible = Rect::from_corners(Pt::new(left, bottom), Pt::new(right, top));
        let not_read = paths.not_read.iter().map(|(what, count)| format!("{what} ({count})")).collect();
        let bytes = paths.points * size_of::<[f32; 2]>() + paths.paths.len() * size_of::<Shape>();
        let shapes = paths.paths.into_iter().enumerate().map(|(order, path)| Shape { order, bounds: bounds_of(&path), path }).collect();
        PageVectors { shapes, visible, truncated: paths.truncated, not_read, bytes }
    }

    /// The shape `order`-th in painting order.
    pub fn shape(&self, order: usize) -> Option<&Shape> {
        self.shapes.get(order)
    }
}

fn bounds_of(path: &PaintedPath) -> Rect {
    let points = path.subpaths.iter().flat_map(|s| &s.points).map(|&[x, y]| Pt::new(x.into(), y.into()));
    let mut bounds: Option<Rect> = None;
    for p in points {
        let around = Rect::from_corners(p, p);
        bounds = Some(bounds.map_or(around, |b| b.union(around)));
    }
    bounds.unwrap_or_else(|| Rect::from_corners(Pt::default(), Pt::default()))
}

/// One shape's outline, for placing an area from it.
#[derive(Debug)]
pub struct ShapeOutline {
    pub order: usize,
    /// The area painted as drawn, before cleaning.
    pub painted_area: Option<f64>,
    pub cleaned: Result<Cleaned, CleanError>,
}

/// The cleaned outlines of shapes `orders` of `page`; `None` for an order
/// the page doesn't have.
pub fn outlines(page: &PageVectors, orders: &[usize]) -> Vec<Option<ShapeOutline>> {
    let outline_of = |shape: &Shape| ShapeOutline { order: shape.order, painted_area: shape.painted_area(), cleaned: shape.outline() };
    orders.iter().map(|&order| page.shape(order).map(outline_of)).collect()
}

/* ---------------------------------------------------------------------- *
 * Colours and ids
 * ---------------------------------------------------------------------- */

/// A colour as `#rrggbb`.
pub fn hex([r, g, b]: [f32; 3]) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
}

/// `#rrggbb` (or `rrggbb`) as bytes.
pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.len() != 6 || !digits.is_ascii() {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Whether `colour` is within `tolerance` of `target` in every channel, on
/// the 0 to 255 scale.
pub fn colour_matches(colour: Option<[f32; 3]>, target: [u8; 3], tolerance: u8) -> bool {
    let Some(colour) = colour else { return false };
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round();
    colour.iter().zip(target).all(|(&v, t)| (byte(v) - f32::from(t)).abs() <= f32::from(tolerance))
}

/// The id of shape `order` on file page `page` of revision `file`.
pub fn shape_id(file: u64, page: usize, order: usize) -> String {
    format!("v{order}-{:08x}", tag(file, page))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdError {
    Malformed,
    /// Read from another revision or page.
    Elsewhere,
}

/// The order of the shape `id` names on file page `page` of revision `file`.
pub fn parse_shape_id(id: &str, file: u64, page: usize) -> Result<usize, IdError> {
    let (order, id_tag) = id.strip_prefix('v').and_then(|rest| rest.split_once('-')).ok_or(IdError::Malformed)?;
    let order: usize = order.parse().map_err(|_| IdError::Malformed)?;
    let id_tag = u32::from_str_radix(id_tag, 16).map_err(|_| IdError::Malformed)?;
    if id_tag != tag(file, page) {
        return Err(IdError::Elsewhere);
    }
    Ok(order)
}

fn tag(file: u64, page: usize) -> u32 {
    let mixed = file ^ (page as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ (mixed >> 32)) as u32
}

/* ---------------------------------------------------------------------- *
 * The per-revision cache and its reading thread
 * ---------------------------------------------------------------------- */

/// Where a page's vectors are.
pub enum Lookup {
    Ready(Arc<PageVectors>),
    Reading,
    Failed(String),
}

/// A revision's pages read so far; clones share it.
#[derive(Clone, Default)]
pub struct Cache {
    shared: Arc<Mutex<Pages>>,
}

#[derive(Default)]
struct Pages {
    entries: HashMap<usize, Entry>,
    /// Bytes held by ready pages.
    held: usize,
    /// Counts lookups, to find the least recently used page.
    clock: u64,
    reader: Option<Sender<usize>>,
}

enum Entry {
    Reading,
    Ready { page: Arc<PageVectors>, used: u64 },
    Failed(String),
}

impl Cache {
    /// File page `page` (from 0) of the revision `bytes` hold: ready, or
    /// being read now.
    pub fn page(&self, bytes: &Arc<Vec<u8>>, page: usize) -> Lookup {
        let mut pages = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        pages.clock += 1;
        let now = pages.clock;
        match pages.entries.get_mut(&page) {
            Some(Entry::Ready { page, used }) => {
                *used = now;
                return Lookup::Ready(Arc::clone(page));
            }
            Some(Entry::Reading) => return Lookup::Reading,
            Some(Entry::Failed(why)) => return Lookup::Failed(why.clone()),
            None => {}
        }
        pages.entries.insert(page, Entry::Reading);
        let sent = pages.reader.as_ref().is_some_and(|reader| reader.send(page).is_ok());
        if !sent {
            pages.reader = Some(self.spawn_reader(bytes, page));
        }
        Lookup::Reading
    }

    /// Starts a reading thread with `first` to read.
    fn spawn_reader(&self, bytes: &Arc<Vec<u8>>, first: usize) -> Sender<usize> {
        let (jobs, asked) = mpsc::channel();
        jobs.send(first).expect("the receiver is held here");
        let (bytes, pages) = (Arc::clone(bytes), Arc::downgrade(&self.shared));
        let started = std::thread::Builder::new().name("vector reads".into()).spawn(move || read_pages(&bytes, &asked, &pages));
        if let Err(e) = started {
            let mut pages = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            pages.entries.insert(first, Entry::Failed(format!("Could not start reading vectors: {e}")));
        }
        jobs
    }
}

impl Pages {
    fn finish(&mut self, page: usize, result: Result<PageVectors, String>) {
        let entry = match result {
            Ok(vectors) => {
                self.held += vectors.bytes;
                Entry::Ready { page: Arc::new(vectors), used: self.clock }
            }
            Err(why) => Entry::Failed(why),
        };
        self.entries.insert(page, entry);
        self.trim(page);
    }

    /// Lets the least recently used pages go, other than `keep`, while over
    /// `BUDGET`.
    fn trim(&mut self, keep: usize) {
        while self.held > BUDGET {
            let oldest = self.entries.iter().filter_map(|(&page, entry)| match entry {
                Entry::Ready { used, page: vectors } if page != keep => Some((*used, page, vectors.bytes)),
                _ => None,
            });
            let Some((_, page, bytes)) = oldest.min() else { return };
            self.entries.remove(&page);
            self.held -= bytes;
        }
    }
}

/// Reads the pages asked for, parsing the document once, until nobody holds
/// the cache or nothing is asked for in `IDLE`.
fn read_pages(bytes: &[u8], asked: &Receiver<usize>, pages: &Weak<Mutex<Pages>>) {
    let mut parsed: Option<Result<lopdf::Document, String>> = None;
    loop {
        let page = match asked.recv_timeout(IDLE) {
            Ok(page) => page,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let Some(shared) = pages.upgrade() else { return };
                let mut pages = shared.lock().unwrap_or_else(|e| e.into_inner());
                // Pages are asked for with the lock held, so one asked for
                // while this decided to stop is found here, not lost.
                match asked.try_recv() {
                    Ok(page) => page,
                    Err(_) => {
                        pages.reader = None;
                        return;
                    }
                }
            }
        };
        let doc = parsed.get_or_insert_with(|| lopdf::Document::load_mem(bytes).map_err(|e| format!("Could not parse the PDF: {e}")));
        let result = match doc {
            Ok(doc) => read_page(doc, page),
            Err(why) => Err(why.clone()),
        };
        let Some(shared) = pages.upgrade() else { return };
        shared.lock().unwrap_or_else(|e| e.into_inner()).finish(page, result);
    }
}

fn read_page(doc: &lopdf::Document, page: usize) -> Result<PageVectors, String> {
    let number = u32::try_from(page + 1).map_err(|_| "Page number out of range".to_owned())?;
    // A malformed drawing must fail its own read, not the thread and every
    // read queued behind it.
    let read = catch_unwind(AssertUnwindSafe(|| gpu_lines::page_paths(doc, number, FLATTEN_TOLERANCE, LIMITS, None)));
    match read {
        Ok(paths) => paths.map(PageVectors::from_paths),
        Err(_) => Err("Reading this page's vectors failed".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpu_lines::{PathFill, PathStroke, Subpath as Painted};

    fn square(x: f32, y: f32, side: f32) -> Painted {
        Painted { points: vec![[x, y], [x + side, y], [x + side, y + side], [x, y + side]], closed: true }
    }

    fn filled(subpaths: Vec<Painted>, area: f32) -> PaintedPath {
        let fill = PathFill { colour: Some([1.0, 0.0, 0.0]), alpha: 1.0, rule: Rule::NonZero, area: Some(area) };
        PaintedPath { subpaths, fill: Some(fill), stroke: None, clip: None }
    }

    fn page(paths: Vec<PaintedPath>) -> PageVectors {
        let points = paths.iter().flat_map(|p| &p.subpaths).map(|s| s.points.len()).sum();
        PageVectors::from_paths(PagePaths { paths, visible: [0.0, 0.0, 100.0, 100.0], points, truncated: false, not_read: Default::default() })
    }

    #[test]
    fn shapes_know_their_bounds_area_and_place_on_the_page() {
        let mut clipped = filled(vec![square(200.0, 200.0, 10.0)], 100.0);
        clipped.clip = Some([0.0, 0.0, 205.0, 205.0]);
        let page = page(vec![filled(vec![square(10.0, 10.0, 5.0)], 25.0), clipped]);
        let [inside, outside] = &page.shapes[..] else { panic!() };
        assert_eq!(inside.bounds, Rect::from_corners(Pt::new(10.0, 10.0), Pt::new(15.0, 15.0)));
        assert_eq!((inside.painted_area(), inside.off_page(&page.visible), inside.clipped()), (Some(25.0), false, false));
        assert!(outside.off_page(&page.visible) && outside.clipped());
        assert_eq!(outside.order, 1);
    }

    #[test]
    fn strokes_measure_their_length_closing_closed_subpaths() {
        let stroke = PathStroke { colour: Some([0.0; 3]), alpha: 1.0, width: 1.0 };
        let line = Painted { points: vec![[0.0, 0.0], [3.0, 4.0]], closed: false };
        let page = page(vec![PaintedPath { subpaths: vec![line, square(0.0, 0.0, 1.0)], fill: None, stroke: Some(stroke), clip: None }]);
        assert_eq!(page.shapes[0].stroke_length(1.0, 1.0), Some(9.0));
        assert_eq!(page.shapes[0].stroke_length(2.0, 2.0), Some(18.0));
        assert_eq!(page.shapes[0].painted_area(), None);
    }

    #[test]
    fn outlines_clean_fills_and_need_strokes_closed() {
        let page = page(vec![
            filled(vec![square(0.0, 0.0, 10.0), Painted { points: vec![[5.0, 5.0]], closed: false }], 100.0),
            PaintedPath { subpaths: vec![Painted { points: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], closed: false }], fill: None, stroke: Some(PathStroke { colour: None, alpha: 1.0, width: 1.0 }), clip: None },
        ]);
        let found = outlines(&page, &[0, 1, 7]);
        let cleaned = found[0].as_ref().unwrap().cleaned.as_ref().unwrap();
        assert_eq!((cleaned.polygons.len(), cleaned.area), (1, 100.0));
        assert_eq!(found[1].as_ref().unwrap().cleaned, Err(CleanError::Open));
        assert!(found[2].is_none(), "no such shape");
    }

    #[test]
    fn colours_match_within_a_tolerance() {
        assert_eq!(hex([1.0, 0.5, 0.0]), "#ff8000");
        assert_eq!(parse_hex("#FF8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("ff8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("#ff80"), None);
        assert!(colour_matches(Some([1.0, 0.5, 0.0]), [250, 130, 0], 5));
        assert!(!colour_matches(Some([1.0, 0.5, 0.0]), [240, 128, 0], 5));
        assert!(!colour_matches(None, [0, 0, 0], 255), "a pattern has no colour to match");
    }

    #[test]
    fn ids_name_one_revision_and_page() {
        let id = shape_id(0xabcdef, 2, 17);
        assert_eq!(parse_shape_id(&id, 0xabcdef, 2), Ok(17));
        assert_eq!(parse_shape_id(&id, 0xabcdee, 2), Err(IdError::Elsewhere));
        assert_eq!(parse_shape_id(&id, 0xabcdef, 3), Err(IdError::Elsewhere));
        for bad in ["17", "v17", "vx-00", "v1-zz", ""] {
            assert_eq!(parse_shape_id(bad, 0xabcdef, 2), Err(IdError::Malformed), "{bad}");
        }
    }

    #[test]
    fn pages_are_read_off_the_calling_thread_and_kept() {
        let bytes = Arc::new(pdf_content::fixtures::stamped_pdf());
        let cache = Cache::default();
        assert!(matches!(cache.page(&bytes, 0), Lookup::Reading));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let ready = loop {
            match cache.page(&bytes, 0) {
                Lookup::Ready(page) => break page,
                Lookup::Reading if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Lookup::Reading => panic!("the page was never read"),
                Lookup::Failed(why) => panic!("{why}"),
            }
        };
        assert_eq!(ready.shapes.len(), 2, "the page's two stroked lines, not its stamp");
        assert!(matches!(cache.page(&bytes, 0), Lookup::Ready(again) if Arc::ptr_eq(&again, &ready)));
        let missing = loop {
            match cache.page(&bytes, 5) {
                Lookup::Failed(why) => break why,
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        assert!(missing.contains("no page"), "{missing}");
    }

    #[test]
    fn the_least_recently_used_pages_go_over_budget() {
        let mut pages = Pages::default();
        let big = |order| {
            let mut vectors = page(vec![filled(vec![square(order as f32, 0.0, 1.0)], 1.0)]);
            vectors.bytes = BUDGET / 2;
            vectors
        };
        pages.finish(0, Ok(big(0)));
        pages.clock += 1;
        pages.finish(1, Ok(big(1)));
        pages.clock += 1;
        pages.finish(2, Ok(big(2)));
        assert!(!pages.entries.contains_key(&0) && pages.entries.contains_key(&1) && pages.entries.contains_key(&2));
        assert_eq!(pages.held, BUDGET);
    }
}
