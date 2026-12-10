//! Kinetic Compare export regression for raster tint and opacity (issue #11).
//!
//! Builds two revisions with matching test swatches, exports them, then samples
//! the saved PDF through the PDFium worker.
//!
//! PATH: tests/compare_images.rs
//! CONSUMED BY: Cargo integration test runner

mod common;

use std::path::Path;

use common::{next_reply, start_worker_with_context, take_pixels};
use gpu_lines::{lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream}, Tint};
use kinetic_pdf::{overlay::{compare_layers, write_aligned}, protocol::{Reply, Request}};

const WIDTH: i32 = 164;
const HEIGHT: i32 = 72;
const LEFT: i32 = 10;
const CELL: i32 = 24;
const CASES: [(&str, &[(&str, i32)]); 6] = [
    ("image-only", &[("image", 42)]),
    ("mixed vector+image", &[("image", 42), ("vector", 8)]),
    ("vector-only", &[("vector", 42)]),
    ("image with SMask", &[("image", 42)]),
    ("nested form image", &[("image", 42)]),
    ("inline image", &[("image", 42)]),
];

fn image_dict(width: usize, space: &str) -> Dictionary {
    dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => width as i64, "Height" => 1,
        "ColorSpace" => space, "BitsPerComponent" => 8,
    }
}

fn rgb(swatches: &[u8]) -> Vec<u8> {
    swatches.iter().flat_map(|&gray| [gray; 3]).collect()
}

fn form(doc: &mut Document, name: &str, child: ObjectId, content: Vec<u8>) -> ObjectId {
    doc.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "FormType" => 1,
        "BBox" => vec![0.into(), 0.into(), WIDTH.into(), HEIGHT.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { name => child } },
    }, content))
}

fn place_image(name: &str, swatches: usize) -> Vec<u8> {
    format!("q {} 0 0 {CELL} {LEFT} 42 cm /{name} Do Q\n", CELL * swatches as i32).into_bytes()
}

fn paint_vectors(swatches: &[u8], bottom: i32) -> Vec<u8> {
    swatches.iter().enumerate().map(|(i, &gray)| {
        let x = LEFT + CELL * i as i32;
        format!("{} g {x} {bottom} {CELL} {CELL} re f\n", gray / 255)
    }).collect::<String>().into_bytes()
}

fn write_revision(path: &Path, original: bool) {
    // Left to right: A ink only, B ink only, both ink, neither ink.
    let swatches = if original { [0, 255, 0, 255] } else { [255, 0, 0, 255] };
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let image = doc.add_object(Stream::new(image_dict(swatches.len(), "DeviceRGB"), rgb(&swatches)));
    let paint_image = place_image("Im", swatches.len());

    // Two extra black swatches: half-opacity in A and transparent in B, then
    // fully transparent in both. The source pixels are black even under zero alpha.
    let masked: Vec<_> = swatches.into_iter().chain([0, 0]).collect();
    let mask = doc.add_object(Stream::new(image_dict(masked.len(), "DeviceGray"), vec![255, 255, 255, 255, if original { 128 } else { 0 }, 0]));
    let mut masked_dict = image_dict(masked.len(), "DeviceRGB");
    masked_dict.set("SMask", mask);
    let masked_image = doc.add_object(Stream::new(masked_dict, rgb(&masked)));

    let inner = form(&mut doc, "Im", image, paint_image.clone());
    let outer = form(&mut doc, "Inner", inner, b"/Inner Do\n".to_vec());
    let mut mixed = paint_image.clone();
    mixed.extend(paint_vectors(&swatches, 8));
    let mut inline = format!("q {} 0 0 {CELL} {LEFT} 42 cm\nBI /W {} /H 1 /CS /RGB /BPC 8 ID\n", CELL * swatches.len() as i32, swatches.len()).into_bytes();
    inline.extend(rgb(&swatches));
    inline.extend_from_slice(b"\nEI\nQ\n");

    let mut kids = Vec::<Object>::new();
    for (bytes, xobject) in [
        (paint_image, Some(("Im", image))),
        (mixed, Some(("Im", image))),
        (paint_vectors(&swatches, 42), None),
        (place_image("Im", masked.len()), Some(("Im", masked_image))),
        (b"/Outer Do\n".to_vec(), Some(("Outer", outer))),
        (inline, None),
    ] {
        let contents = doc.add_object(Stream::new(Dictionary::new(), bytes));
        let resources = xobject.map_or_else(Dictionary::new, |(name, object)| {
            dictionary! { "XObject" => dictionary! { name => object } }
        });
        kids.push(doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => contents, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), WIDTH.into(), HEIGHT.into()],
        }).into());
    }
    doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids }.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    doc.save(path).unwrap();
}

fn assert_compare_layers(doc: &Document) {
    let [a, b] = compare_layers(doc).expect("the saved PDF identifies each revision's layer");
    assert_ne!(a, b, "revisions must have distinct layers");
    let oc_properties = doc.catalog().unwrap().get(b"OCProperties").unwrap();
    let props = doc.dereference(oc_properties).unwrap().1.as_dict().unwrap();
    let groups = doc.dereference(props.get(b"OCGs").unwrap()).unwrap().1.as_array().unwrap();
    assert_eq!(groups.len(), 2, "one OCG per revision");
    for id in [a, b] {
        assert!(groups.iter().any(|g| g.as_reference().ok() == Some(id)), "OCG {id:?} must be registered");
        assert_eq!(doc.get_dictionary(id).unwrap().get(b"Type").unwrap().as_name().unwrap(), b"OCG");
    }
}

fn byte_rgb(colour: [f32; 3]) -> [u8; 3] {
    colour.map(|c| (c * 255.0).round() as u8)
}

#[test]
fn compare_export_tints_images_and_preserves_opacity() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pdf");
    let b = dir.path().join("b.pdf");
    let output = dir.path().join("compare.pdf");
    write_revision(&a, true);
    write_revision(&b, false);
    let rows: Vec<_> = (0..CASES.len()).map(|i| [Some(i); 2]).collect();
    write_aligned(&a, &b, &rows, &[None; CASES.len()], &output).unwrap();
    assert_compare_layers(&Document::load(&output).unwrap());

    let (tx, rx, wanted, ctx) = start_worker_with_context();
    tx.send(Request::Open { generation: 1, path: output }).unwrap();
    loop {
        match next_reply(&rx) {
            Reply::Opened { page_sizes, .. } => {
                assert_eq!(page_sizes.len(), CASES.len());
                break;
            }
            Reply::OpenFailed { error, .. } => panic!("could not open exported PDF: {error}"),
            _ => {}
        }
    }
    {
        let mut w = wanted.lock().unwrap();
        w.generation = 1;
        w.pages.extend(0..CASES.len());
    }

    let [red, blue] = [Tint::nth(0).colour, Tint::nth(1).colour];
    let white = [255; 3];
    let swatches = [
        ("A only (red)", byte_rgb(red)),
        ("B only (blue)", byte_rgb(blue)),
        ("overlap (multiply)", byte_rgb(std::array::from_fn(|c| red[c] * blue[c]))),
        ("white image/vector samples", white),
        ("half-opacity A under transparent B", byte_rgb(red.map(|c| 1.0 - (128.0 / 255.0) * (1.0 - c)))),
        ("fully transparent black samples", white),
    ];
    let mut failures = Vec::new();
    for (index, (case, bands)) in CASES.iter().enumerate() {
        tx.send(Request::Render { generation: 1, page: index, scale: 1.0 }).unwrap();
        let texture = loop {
            match next_reply(&rx) {
                Reply::Rendered { page, texture, complete: true, .. } if page == index => break texture,
                Reply::RenderFailed { error, .. } => panic!("failed to render {case}: {error}"),
                _ => {}
            }
        };
        let mut rendered = take_pixels(&ctx);
        let (size, pixels) = rendered.remove(&texture.id()).expect("the completed PDFium texture");
        assert_eq!(size, [WIDTH as usize, HEIGHT as usize]);
        for &(kind, bottom) in *bands {
            let count = if *case == "image with SMask" { 6 } else { 4 };
            for (column, &(label, expected)) in swatches[..count].iter().enumerate() {
                // Sample the centre of each swatch, away from resampling and antialiasing edges.
                let x = (LEFT + CELL * column as i32 + CELL / 2) as usize;
                let y = (HEIGHT - (bottom + CELL / 2)) as usize;
                let [r, g, b, _] = pixels[y * size[0] + x].to_array();
                let actual = [r, g, b];
                if actual.into_iter().zip(expected).any(|(a, e)| a.abs_diff(e) > 4) {
                    failures.push(format!("{case}, {kind}, {label} at ({x}, {y}): got {actual:?}, expected {expected:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "unexpected exported RGB swatches:\n{}", failures.join("\n"));
}
