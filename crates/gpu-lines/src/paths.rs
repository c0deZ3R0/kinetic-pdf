//! Painted paths - the fills and strokes a page's own content draws, kept as
//! outlines rather than triangles.
//!
//! The same `Interpreter` that draws a page for the GPU (and feeds the snap
//! index) records each path as it's painted: colours, transparency, the fill
//! rule, stroke width, and the subpaths flattened to within the tolerance
//! given. Text, images and annotations are left out; a path inside marked
//! content on a layer that's off isn't painted, so isn't recorded either.
//!
//! Points are in whatever space the interpreter is given. `page_paths` gives
//! the page's unrotated user space -- the space a PDF's own coordinates are
//! in, crop offsets included -- rather than the page as displayed.
//!
//! PATH: crates/gpu-lines/src/paths.rs
//! CONSUMED BY: Interpreter (recording mode); kinetic-pdf `src/vectors.rs`

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicBool;

use pdf_content::lopdf::Document;
use pdf_content::objects::dict;

use crate::geometry::{polylines, Piece};
use crate::interpret::Interpreter;
use crate::page::{inherited, visible_box, STOPPED};
use crate::shapes::Clips;

/// How much of a page is recorded at most. A page over either limit is
/// recorded up to it and marked `truncated`, rather than failing.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub paths: usize,
    pub points: usize,
}

/// How a fill decides what's inside where subpaths overlap or cross.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    NonZero,
    EvenOdd,
}

/// One subpath, curves flattened. A closed one doesn't repeat its first
/// point. A fill paints every subpath as if closed, whatever `closed` says.
#[derive(Clone, Debug, PartialEq)]
pub struct Subpath {
    pub points: Vec<[f32; 2]>,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathFill {
    /// Red, green and blue from 0 to 1; `None` for a pattern or a colour
    /// that can't be read.
    pub colour: Option<[f32; 3]>,
    pub alpha: f32,
    pub rule: Rule,
    /// The area painted, in square points, by the fill rule: what the GPU
    /// would cover. `None` if the outline wouldn't tessellate.
    pub area: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathStroke {
    /// As `PathFill::colour`.
    pub colour: Option<[f32; 3]>,
    pub alpha: f32,
    /// In the same space as the points.
    pub width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaintedPath {
    pub subpaths: Vec<Subpath>,
    pub fill: Option<PathFill>,
    pub stroke: Option<PathStroke>,
    /// The box of the clip painting is within, where there is one: what's
    /// outside it doesn't show, though the outline goes there.
    pub clip: Option<[f32; 4]>,
}

/// A page's painted paths, in painting order: a later one is drawn over an
/// earlier one.
#[derive(Debug, Default)]
pub struct PagePaths {
    pub paths: Vec<PaintedPath>,
    /// The page's visible area -- its crop box within its media box -- as
    /// left, bottom, right, top in user space.
    pub visible: [f32; 4],
    /// Points held, across every subpath.
    pub points: usize,
    /// Whether `Limits` stopped recording before the page ended.
    pub truncated: bool,
    /// What the interpreter couldn't follow, and how often: content that
    /// could hide or change what's recorded.
    pub not_read: BTreeMap<&'static str, usize>,
}

/// What's in force when a path is painted, as recording needs it.
pub(crate) struct Paint {
    pub(crate) fill: Option<PathFill>,
    pub(crate) stroke: Option<PathStroke>,
    pub(crate) clip: Option<usize>,
}

/// Collects paths while the interpreter is in recording mode.
pub(crate) struct Recorder {
    limits: Limits,
    page: PagePaths,
    /// Each clip set's box, worked out once.
    clip_boxes: HashMap<usize, Option<[f32; 4]>>,
}

impl Recorder {
    pub(crate) fn new(limits: Limits) -> Recorder {
        Recorder { limits, page: PagePaths::default(), clip_boxes: HashMap::new() }
    }

    /// Records `outline` painted with `paint`, unless the limits are reached.
    pub(crate) fn record(&mut self, outline: &[Piece], paint: Paint, tolerance: f32, clips: &Clips) {
        if self.page.truncated {
            return;
        }
        let mut subpaths = Vec::new();
        polylines(outline, tolerance, |points, closed| {
            if points.len() > 1 {
                subpaths.push(Subpath { points: points.to_vec(), closed });
            }
        });
        if subpaths.is_empty() {
            return;
        }
        let points: usize = subpaths.iter().map(|s| s.points.len()).sum();
        if self.page.paths.len() == self.limits.paths || self.page.points + points > self.limits.points {
            self.page.truncated = true;
            return;
        }
        let clip = paint.clip.and_then(|set| *self.clip_boxes.entry(set).or_insert_with(|| clip_box(clips, set)));
        self.page.points += points;
        self.page.paths.push(PaintedPath { subpaths, fill: paint.fill, stroke: paint.stroke, clip });
    }

    pub(crate) fn finish(self, not_read: BTreeMap<&'static str, usize>) -> PagePaths {
        PagePaths { not_read, ..self.page }
    }
}

/// The box common to every shape of clip set `set`: where its clip can show
/// anything. `None` where nothing can.
fn clip_box(clips: &Clips, set: usize) -> Option<[f32; 4]> {
    let mut common = [f32::MIN, f32::MIN, f32::MAX, f32::MAX];
    for &shape in clips.sets.get(set)? {
        let corners = &clips.vertices[clips.shapes[shape].clone()];
        let mut own = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &[x, y] in corners {
            own = [own[0].min(x), own[1].min(y), own[2].max(x), own[3].max(y)];
        }
        common = [common[0].max(own[0]), common[1].max(own[1]), common[2].min(own[2]), common[3].min(own[3])];
    }
    (common[0] <= common[2] && common[1] <= common[3]).then_some(common)
}

/// The area `triangles` cover, in square points.
pub(crate) fn triangles_area(triangles: &[[[f32; 2]; 3]]) -> f32 {
    let twice: f32 = triangles.iter().map(|[a, b, c]| ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs()).sum();
    // An empty sum is -0.0, which would read as a negative area.
    twice.abs() / 2.0
}

/// The paths page `page_number` (from 1) paints in its own content, in its
/// unrotated user space. Curves are flattened to within `tolerance` points.
/// Stops with `Err(STOPPED)` as soon as `stop` is set.
pub fn page_paths<'d>(doc: &'d Document, page_number: u32, tolerance: f32, limits: Limits, stop: Option<&'d AtomicBool>) -> Result<PagePaths, String> {
    let page_id = *doc.get_pages().get(&page_number).ok_or_else(|| format!("there's no page {page_number}"))?;
    let mut interpreter = Interpreter::new(doc, tolerance, crate::MOST_IMAGE_DENSITY);
    if let Some(stop) = stop {
        interpreter.stop_when(stop);
    }
    interpreter.record_paths(Recorder::new(limits));
    let content = doc.get_page_content(page_id);
    let resources = inherited(doc, page_id, b"Resources").and_then(|r| dict(doc, r));
    interpreter.draw(&content, resources, crate::Matrix::IDENTITY);
    if interpreter.stopped() {
        return Err(STOPPED.to_owned());
    }
    let not_read = std::mem::take(&mut interpreter.shapes.not_drawn);
    let recorder = interpreter.take_paths().expect("recording was turned on above");
    Ok(PagePaths { visible: visible_box(doc, page_id), ..recorder.finish(not_read) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Matrix;
    use pdf_content::lopdf::{dictionary, Object, Stream};

    const ROOMY: Limits = Limits { paths: 1000, points: 100_000 };

    fn record(content: &str, resources: Option<&pdf_content::lopdf::Dictionary>) -> PagePaths {
        let doc = Document::with_version("1.7");
        let mut interpreter = Interpreter::new(&doc, 0.05, crate::MOST_IMAGE_DENSITY);
        interpreter.record_paths(Recorder::new(ROOMY));
        interpreter.draw(content.as_bytes(), resources, Matrix::IDENTITY);
        let not_read = std::mem::take(&mut interpreter.shapes.not_drawn);
        interpreter.take_paths().unwrap().finish(not_read)
    }

    #[test]
    fn fills_keep_their_colour_rule_alpha_and_painted_area() {
        let faint = dictionary! { "ca" => Object::Real(0.5) };
        let resources = dictionary! { "ExtGState" => dictionary! { "Faint" => faint } };
        let page = record("/Faint gs 1 0 0 rg 0 0 10 10 re 2 2 6 6 re f* 0 0 1 rg 20 0 m 30 0 l 30 10 l 20 10 l f", Some(&resources));
        let [ring, square] = &page.paths[..] else { panic!("two paths: {:?}", page.paths) };
        let fill = ring.fill.as_ref().unwrap();
        assert_eq!((fill.colour, fill.alpha, fill.rule), (Some([1.0, 0.0, 0.0]), 0.5, Rule::EvenOdd));
        assert_eq!(fill.area, Some(64.0), "the square less its hole");
        assert_eq!(ring.subpaths.len(), 2);
        assert!(ring.subpaths.iter().all(|s| s.closed && s.points.len() == 4));
        assert_eq!(square.fill.as_ref().unwrap().area, Some(100.0));
        assert!(!square.subpaths[0].closed, "closed only by being filled; the points are as drawn");
        assert!(page.paths.iter().all(|p| p.stroke.is_none() && p.clip.is_none()));
    }

    #[test]
    fn strokes_keep_their_width_in_the_space_drawn_into() {
        let page = record("0 0 1 RG 0.5 w 2 0 0 2 0 0 cm 0 0 m 10 0 l S", None);
        let stroke = page.paths[0].stroke.as_ref().unwrap();
        assert_eq!((stroke.colour, stroke.width), (Some([0.0, 0.0, 1.0]), 1.0));
        assert_eq!(page.paths[0].subpaths[0].points, [[0.0, 0.0], [20.0, 0.0]]);
        assert!(page.paths[0].fill.is_none());
    }

    #[test]
    fn curves_are_flattened_and_moves_alone_are_dropped() {
        let page = record("0 0 m 5 5 m 0 0 m 0 10 10 10 10 0 c f 50 50 m n", None);
        let [curve] = &page.paths[..] else { panic!("one path: {:?}", page.paths) };
        assert_eq!(curve.subpaths.len(), 1, "moves that go nowhere aren't subpaths");
        assert!(curve.subpaths[0].points.len() > 4, "the curve is in steps");
        assert_eq!(*curve.subpaths[0].points.last().unwrap(), [10.0, 0.0]);
    }

    #[test]
    fn text_images_and_hidden_layers_are_not_recorded() {
        let page = record("BT /F1 12 Tf (Hi) Tj ET /OC /Off BDC 0 0 10 10 re f EMC 1 1 2 2 re S", None);
        assert_eq!(page.paths.len(), 2, "no font resource: nothing shows, and the unknown layer stays visible");
        let doc = Document::load_mem(&pdf_content::fixtures::marked_content_pdf()).unwrap();
        let page = page_paths(&doc, 1, 0.05, ROOMY, None).unwrap();
        assert!(page.paths.iter().flat_map(|p| &p.subpaths).flat_map(|s| &s.points).all(|&[x, y]| x >= 5.0 && y >= 5.0), "the layer that's off is left out");
    }

    #[test]
    fn a_clip_in_force_is_kept_as_its_box() {
        let page = record("q 2 2 4 4 re W n 0 0 10 10 re f Q 0 0 1 1 re f", None);
        assert_eq!(page.paths[0].clip, Some([2.0, 2.0, 6.0, 6.0]));
        assert_eq!(page.paths[1].clip, None, "the state restored takes the clip with it");
    }

    #[test]
    fn limits_truncate_rather_than_fail() {
        let doc = Document::with_version("1.7");
        let mut interpreter = Interpreter::new(&doc, 0.05, crate::MOST_IMAGE_DENSITY);
        interpreter.record_paths(Recorder::new(Limits { paths: 2, points: 100 }));
        interpreter.draw(b"0 0 1 1 re f 2 2 1 1 re f 4 4 1 1 re f", None, Matrix::IDENTITY);
        let page = interpreter.take_paths().unwrap().finish(BTreeMap::new());
        assert_eq!((page.paths.len(), page.points, page.truncated), (2, 8, true));
    }

    #[test]
    fn a_fill_with_no_width_paints_no_area_not_negative_area() {
        // Drawings contain zero-width slivers, filled.
        let page = record("0 0 m 0 11 l 0 5 l h f", None);
        let area = page.paths[0].fill.as_ref().unwrap().area.unwrap();
        assert!(area == 0.0 && area.is_sign_positive(), "{area}");
    }

    #[test]
    fn pages_are_read_in_user_space_whatever_their_rotation_and_crop() {
        let mut doc = Document::with_version("1.7");
        let content = doc.add_object(Stream::new(dictionary! {}, b"0 1 0 rg 100 100 50 20 re f".to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Rotate" => 90,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "CropBox" => vec![50.into(), 60.into(), 400.into(), 500.into()],
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1 }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let paths = page_paths(&doc, 1, 0.05, ROOMY, None).unwrap();
        assert_eq!(paths.paths[0].subpaths[0].points, [[100.0, 100.0], [150.0, 100.0], [150.0, 120.0], [100.0, 120.0]]);
        assert_eq!(paths.visible, [50.0, 60.0, 400.0, 500.0]);
        assert!(page_paths(&doc, 2, 0.05, ROOMY, None).is_err());
    }
}
