//! Vector takeoff evaluation - measures fills on a private sample PDF against
//! expected areas, lists every shape whose outline can't be made, and times
//! extraction. Ignored, and needs two environment variables:
//!
//! - `KINETIC_VECTORS_SAMPLE`: the PDF, which is only read.
//! - `KINETIC_VECTORS_EXPECTATIONS`: a JSON file (keep it under `target/`):
//!   `{"page": 1, "scale": 100, "colour_tolerance": 2,
//!     "exclude": [[left, bottom, right, top]],
//!     "rows": [{"name": "...", "fill": "#rrggbb",
//!               "rule": "as_painted" | "minus_above" | "minus_above_and_below",
//!               "cutter": "#rrggbb", "expected_m2": 0.0, "tolerance_percent": 0.5}]}`
//!   `page` is one-based; `scale` is the printed 1:N with the drawing at true
//!   paper size; shapes lying wholly inside an `exclude` rectangle (PDF points,
//!   unrotated user space) are left out, such as legend swatches. A row without
//!   `expected_m2` is reported only.
//!
//! Each row unions the page's fills in that colour (any opacity), less fills
//! in the cutter colour painted over them (`minus_above`) or on either side
//! in painting order (`minus_above_and_below`), and compares the area.
//!
//! `cargo test --locked --test vectors_takeoff -- --ignored --nocapture`
//!
//! PATH: tests/vectors_takeoff.rs
//! CONSUMED BY: cargo test (ignored; manual evaluation)
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinetic_pdf::document::Snapshot;
use kinetic_pdf::vectors::{self, Combine, Lookup, PageVectors, Shape};
use markup_model::geom::{Pt, Rect};
use serde::Deserialize;

/// Metres a point on paper stands for at 1:1.
const METRES_PER_POINT: f64 = 0.0254 / 72.0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expectations {
    page: usize,
    scale: f64,
    #[serde(default)]
    colour_tolerance: u8,
    #[serde(default)]
    exclude: Vec<[f64; 4]>,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    name: String,
    fill: String,
    rule: Rule,
    #[serde(default)]
    cutter: Option<String>,
    #[serde(default)]
    expected_m2: Option<f64>,
    #[serde(default)]
    tolerance_percent: f64,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Rule {
    AsPainted,
    MinusAbove,
    MinusAboveAndBelow,
}

/// The sample and its expectations, or `None` when either isn't set.
fn setup() -> Option<(Snapshot, Expectations)> {
    let (Ok(sample), Ok(expectations)) = (std::env::var("KINETIC_VECTORS_SAMPLE"), std::env::var("KINETIC_VECTORS_EXPECTATIONS")) else {
        println!("KINETIC_VECTORS_SAMPLE and KINETIC_VECTORS_EXPECTATIONS not set");
        return None;
    };
    let expectations: Expectations = serde_json::from_str(&std::fs::read_to_string(expectations).expect("expectations read")).expect("expectations parse");
    assert!(expectations.page >= 1 && expectations.scale > 0.0, "page is one-based; scale is the 1:N denominator");
    Some((Snapshot::new(std::fs::read(sample).expect("the sample can be read")), expectations))
}

fn read(snapshot: &Snapshot, page: usize) -> (Arc<PageVectors>, Duration) {
    let started = Instant::now();
    loop {
        match snapshot.page_vectors(page - 1) {
            Lookup::Ready(vectors) => return (vectors, started.elapsed()),
            Lookup::Failed(why) => panic!("{why}"),
            Lookup::Reading => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn colour(hex: &str) -> [u8; 3] {
    vectors::parse_hex(hex).unwrap_or_else(|| panic!("{hex} is not #rrggbb"))
}

impl Expectations {
    fn square_metres(&self, square_points: f64) -> f64 {
        let metres = METRES_PER_POINT * self.scale;
        square_points * metres * metres
    }

    fn fill_is(&self, shape: &Shape, hex: &str) -> bool {
        shape.path.fill.as_ref().is_some_and(|fill| vectors::colour_matches(fill.colour, colour(hex), self.colour_tolerance))
    }

    fn excluded(&self, shape: &Shape) -> bool {
        let rect = |[left, bottom, right, top]: [f64; 4]| Rect::from_corners(Pt::new(left, bottom), Pt::new(right, top));
        self.exclude.iter().any(|&r| rect(r).contains_rect(&shape.bounds))
    }

    /// The page's fills in `hex`, at any opacity, outside the exclusions.
    fn fills(&self, page: &PageVectors, hex: &str) -> Vec<usize> {
        page.shapes.iter().filter(|s| self.fill_is(s, hex) && !self.excluded(s)).map(|s| s.order).collect()
    }
}

struct Measured {
    shapes: usize,
    rings: usize,
    painted: f64,
    outlined: f64,
    subtracted: f64,
}

/// `row`'s fills unioned, less what its rule takes away, in square points.
fn measure(page: &PageVectors, expectations: &Expectations, row: &Row) -> Measured {
    let orders = expectations.fills(page, &row.fill);
    let cutter = row.cutter.as_deref();
    assert_eq!(row.rule == Rule::AsPainted, cutter.is_none(), "{}: a cutter goes with a minus rule", row.name);
    let subtracts = |shape: &Shape| cutter.is_some_and(|hex| expectations.fill_is(shape, hex));
    let combine = Combine {
        union: true,
        subtract_above: row.rule != Rule::AsPainted,
        subtract_below: row.rule == Rule::MinusAboveAndBelow,
        subtracts: &subtracts,
    };
    let [outline] = &vectors::outlines(page, &orders, Some(&combine))[..] else { panic!("{}: no shapes in that colour", row.name) };
    let cleaned = outline.cleaned.as_ref().unwrap_or_else(|why| panic!("{}: {why:?}", row.name));
    let subtraction = outline.subtraction.as_ref().expect("combining reports what it took");
    let shapes = orders.iter().filter_map(|&o| page.shape(o));
    Measured {
        shapes: orders.len(),
        rings: shapes.clone().map(|s| s.path.subpaths.len()).sum(),
        painted: shapes.filter_map(Shape::painted_area).sum(),
        outlined: cleaned.area,
        subtracted: subtraction.subtracted,
    }
}

#[test]
#[ignore]
fn areas_match_the_expectations() {
    let Some((snapshot, expectations)) = setup() else { return };
    let (page, took) = read(&snapshot, expectations.page);
    let points: usize = page.shapes.iter().flat_map(|s| &s.path.subpaths).map(|s| s.points.len()).sum();
    println!("page {} read in {took:?}: {} shapes, {points} points, truncated {}", expectations.page, page.shapes.len(), page.truncated);
    let mut failed = Vec::new();
    for row in &expectations.rows {
        let m = measure(&page, &expectations, row);
        let outlined = expectations.square_metres(m.outlined);
        let compared = match row.expected_m2 {
            Some(expected) => {
                let off = (outlined - expected) / expected * 100.0;
                if off.abs() > row.tolerance_percent {
                    failed.push(format!("{}: {off:+.2}%", row.name));
                }
                format!("expected {expected} m², {off:+.2}%")
            }
            None => "reported only".to_owned(),
        };
        println!(
            "{}: {} shapes, {} rings; painted {:.1} m², outlined {outlined:.1} m², subtracted {:.1} m²; {compared}",
            row.name,
            m.shapes,
            m.rings,
            expectations.square_metres(m.painted),
            expectations.square_metres(m.subtracted)
        );
    }
    assert!(failed.is_empty(), "outside tolerance: {failed:?}");
}

/// The extraction's two steps timed apart, without the cache's polling.
#[test]
#[ignore]
fn extraction_timing() {
    let Some((_, expectations)) = setup() else { return };
    let bytes = std::fs::read(std::env::var("KINETIC_VECTORS_SAMPLE").unwrap()).unwrap();
    let started = Instant::now();
    let doc = gpu_lines::lopdf::Document::load_mem(&bytes).unwrap();
    let parsed = started.elapsed();
    let started = Instant::now();
    let paths = gpu_lines::page_paths(&doc, expectations.page as u32, vectors::FLATTEN_TOLERANCE, vectors::LIMITS, None).unwrap();
    let recorded = started.elapsed();
    let started = Instant::now();
    let page = PageVectors::from_paths(paths);
    println!("{} MB parsed in {parsed:?}; page recorded in {recorded:?}, indexed in {:?}: {} shapes", bytes.len() >> 20, started.elapsed(), page.shapes.len());
}

#[test]
#[ignore]
fn every_shape_outlines_or_says_why() {
    let Some((snapshot, expectations)) = setup() else { return };
    let (page, _) = read(&snapshot, expectations.page);
    let orders: Vec<usize> = (0..page.shapes.len()).collect();
    let started = Instant::now();
    let outlines = vectors::outlines(&page, &orders, None);
    println!("cleaned {} outlines in {:?}", outlines.len(), started.elapsed());
    let mut errors: BTreeMap<(String, String), usize> = BTreeMap::new();
    for outline in &outlines {
        let Err(why) = &outline.cleaned else { continue };
        let shape = page.shape(outline.orders[0]).unwrap();
        let paint = match (&shape.path.fill, &shape.path.stroke) {
            (Some(fill), _) => format!("fill {}", fill.colour.map(vectors::hex).unwrap_or_default()),
            (None, Some(stroke)) => format!("stroke {}", stroke.colour.map(vectors::hex).unwrap_or_default()),
            (None, None) => "nothing".to_owned(),
        };
        *errors.entry((format!("{why:?}"), paint)).or_default() += 1;
    }
    for ((why, paint), count) in &errors {
        println!("{why}: {count} ({paint})");
    }
    // Fills that paint something all outline; zero-width ones are `Empty`.
    let painting = |order: usize| page.shape(order).and_then(Shape::painted_area).is_some_and(|area| area > 0.0);
    let refused: Vec<usize> = outlines.iter().filter(|o| o.cleaned.is_err() && painting(o.orders[0])).map(|o| o.orders[0]).collect();
    assert!(refused.is_empty(), "fills that paint but don't outline: {refused:?}");

    // Each painting fill less every fill painted over it.
    let fills: Vec<usize> = orders.iter().copied().filter(|&o| painting(o)).collect();
    let any = |_: &Shape| true;
    let above = Combine { union: false, subtract_above: true, subtract_below: false, subtracts: &any };
    let started = Instant::now();
    let combined = vectors::outlines(&page, &fills, Some(&above));
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    for outline in combined.iter().filter(|o| o.cleaned.is_err()) {
        let fill = page.shape(outline.orders[0]).and_then(|s| s.path.fill.as_ref()).unwrap();
        let colour = fill.colour.map(vectors::hex).unwrap_or_default();
        *failures.entry(format!("{:?} {colour} {:.2}", outline.cleaned.as_ref().unwrap_err(), fill.alpha)).or_default() += 1;
    }
    println!("{} fills less everything above them in {:?}: {failures:?}", fills.len(), started.elapsed());
    // Only shapes wholly painted over may fail: a region that can't be made
    // valid would be a defect.
    assert!(failures.keys().all(|why| why.starts_with("Covered")), "{failures:?}");
}
