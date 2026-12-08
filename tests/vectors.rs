//! Vector reads end to end - a generated takeoff sheet read through a document
//! revision's cache, as the assistant tools read it.
//!
//! The fixture has what takeoff drawings commonly contain: fills of several
//! subpaths, some closed only by returning to their start, moves that go
//! nowhere, a ring that crosses itself by a hair, a driveway drawn over a
//! footpath, a legend swatch in the plan's colour, and the same red at two
//! opacities. Its page is turned and cropped away from the origin, and every
//! coordinate must come back in unrotated user space.
//!
//! PATH: tests/vectors.rs
//! CONSUMED BY: cargo test
use std::time::{Duration, Instant};

use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
use kinetic_pdf::document::Snapshot;
use kinetic_pdf::vectors::{self, Lookup, PageVectors};
use markup_model::geom;

/// Page 2's drawing: what the assertions below name by painting order.
const TAKEOFF: &str = "\
    /Seventy gs 0.9 0.4 0.4 rg \
    100 100 m 300 100 l 300 200 l 100 200 l 100 100 l \
    500 500 m 500 500 m \
    f \
    /Half gs 0.9 0.4 0.4 rg 400 600 20 20 re f \
    /Opaque gs 0.5 0.5 0.5 rg 150 100 m 180 100 l 180 160 l 150 160 l 150 100.00001 l f \
    0.2 0.6 0.2 rg 100 300 m 200 300 l 200 400 l 100 400 l 100.05 299.8 l 99.95 299.8 l h f \
    /Seventy gs 0.9 0.4 0.4 rg 500 700 20 10 re f";

fn takeoff_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let alpha = |a: f32| Object::Dictionary(dictionary! { "ca" => Object::Real(a) });
    let resources = dictionary! { "ExtGState" => dictionary! { "Seventy" => alpha(0.7), "Half" => alpha(0.5), "Opaque" => alpha(1.0) } };
    let pages = doc.new_object_id();
    let mut kids = Vec::new();
    for (content, rotate) in [("0 0 1 RG 0 0 m 10 10 l S", 0), (TAKEOFF, 270)] {
        let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Resources" => resources.clone(), "Rotate" => rotate,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "CropBox" => vec![40.into(), 50.into(), 600.into(), 780.into()],
        });
        kids.push(Object::from(page));
    }
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn ready(snapshot: &Snapshot, page: usize) -> std::sync::Arc<PageVectors> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match snapshot.page_vectors(page) {
            Lookup::Ready(vectors) => return vectors,
            Lookup::Failed(why) => panic!("page {page}: {why}"),
            Lookup::Reading => {
                assert!(Instant::now() < deadline, "page {page} was never read");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn a_turned_cropped_takeoff_sheet_reads_in_user_space_with_clean_outlines() {
    let snapshot = Snapshot::new(takeoff_pdf());
    let page = ready(&snapshot, 1);
    assert_eq!(page.shapes.len(), 5);
    assert_eq!((page.visible.min.x, page.visible.min.y, page.visible.max.x, page.visible.max.y), (40.0, 50.0, 600.0, 780.0));

    // The footpath, closed by returning to its start, with moves that go nowhere.
    let footpath = &page.shapes[0];
    assert_eq!((footpath.bounds.min.x, footpath.bounds.min.y, footpath.bounds.max.x, footpath.bounds.max.y), (100.0, 100.0, 300.0, 200.0), "not turned by /Rotate");
    let fill = footpath.path.fill.as_ref().unwrap();
    assert_eq!((vectors::hex(fill.colour.unwrap()), fill.alpha), ("#e66666".to_owned(), 0.7));
    let cleaned = footpath.outline().unwrap();
    assert_eq!((cleaned.polygons.len(), cleaned.area), (1, 20_000.0));
    assert_eq!(footpath.painted_area(), Some(20_000.0));

    // The same red at half opacity is a different shape to pick out.
    let half = &page.shapes[1];
    assert!(vectors::colour_matches(half.path.fill.as_ref().unwrap().colour, [0xe6, 0x66, 0x66], 0));
    assert_eq!(half.path.fill.as_ref().unwrap().alpha, 0.5);

    // The driveway is drawn later, so over the footpath, and its last corner
    // misses its start by a hair.
    let driveway = &page.shapes[2];
    assert!(driveway.order > footpath.order && driveway.bounds.intersects(&footpath.bounds));
    let cleaned = driveway.outline().unwrap();
    assert!((cleaned.area - 1_800.0).abs() < 0.01);

    // A ring that crosses itself by a hair comes back simple, its sliver gone.
    let crossed = &page.shapes[3];
    let cleaned = crossed.outline().unwrap();
    assert!(cleaned.polygons.iter().all(|p| geom::is_simple(&p.outer)), "{:?}", cleaned.polygons);
    assert!(cleaned.repairs.crossings_split >= 1 && cleaned.repairs.slivers == 1, "{:?}", cleaned.repairs);
    let painted = crossed.painted_area().unwrap();
    // The square, its left edge leaning a twentieth of a point, less the sliver.
    assert!((cleaned.area - 9_997.505).abs() < 0.01, "after {}", cleaned.area);
    assert!((painted - cleaned.area - cleaned.repairs.sliver_area).abs() < 0.01, "before {painted}, after {}", cleaned.area);

    // The legend swatch: same colour and opacity as the footpath, told apart by where it is.
    let swatch = &page.shapes[4];
    assert_eq!(swatch.path.fill.as_ref().unwrap().colour, fill.colour);
    assert!(!swatch.off_page(&page.visible) && !swatch.bounds.intersects(&footpath.bounds));

    // What shows of the footpath: the driveway painted over it taken away,
    // sharing its bottom edge exactly. The swatch, the same red, is elsewhere.
    let red = |shape: &vectors::Shape| vectors::colour_matches(shape.path.fill.as_ref().and_then(|f| f.colour), [0xe6, 0x66, 0x66], 0);
    let any = |_: &vectors::Shape| true;
    let subtract = vectors::Combine { union: false, subtract_above: true, subtract_below: false, subtracts: &any };
    let found = vectors::outlines(&page, &[0, 9], Some(&subtract));
    assert_eq!(found.len(), 1, "an order the page lacks is skipped");
    let subtraction = found[0].subtraction.as_ref().unwrap();
    assert_eq!((subtraction.by.clone(), subtraction.before, subtraction.subtracted), (vec![2], 20_000.0, 1_800.0));
    let shown = found[0].cleaned.as_ref().unwrap();
    assert_eq!((shown.area, shown.polygons.len()), (18_200.0, 1));
    assert!(geom::is_simple(&shown.polygons[0].outer) && shown.polygons[0].holes.is_empty(), "a notch, not a hole");
    let only_red = vectors::Combine { subtracts: &red, ..subtract };
    assert_eq!(vectors::outlines(&page, &[0], Some(&only_red))[0].cleaned.as_ref().unwrap().area, 20_000.0, "grey driveway kept");
}

#[test]
fn revisions_keep_their_own_vectors_and_ids() {
    let bytes = takeoff_pdf();
    let first = Snapshot::new(bytes.clone());
    let shared = first.clone();
    let page = ready(&first, 0);
    assert!(std::sync::Arc::ptr_eq(&page, &ready(&shared, 0)), "clones of a revision share what was read");
    assert_eq!(page.shapes.len(), 1);

    let mut changed = bytes;
    changed.extend_from_slice(b"\n% another revision\n");
    let second = Snapshot::new(changed);
    assert_ne!(first.file(), second.file());
    let id = vectors::shape_id(first.file(), 1, 0);
    assert_eq!(vectors::parse_shape_id(&id, first.file(), 1), Ok(0));
    assert_eq!(vectors::parse_shape_id(&id, second.file(), 1), Err(vectors::IdError::Elsewhere), "an id from one revision names nothing in another");
    assert!(matches!(second.page_vectors(7), Lookup::Reading | Lookup::Failed(_)));
}
