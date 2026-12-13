//! Image import regression tests: verify the saved PDF and GPU clip preview.
//!
//! PATH: tests/image_import.rs
//! CONSUMED BY: cargo test --test image_import

use kinetic_pdf::image_import::{import, sniff, Format, ImageSource, ImportError, MAX_ENCODED_BYTES, MAX_RASTER_SIDE, MAX_SVG_BYTES, MAX_SVG_DEPTH, MAX_SVG_NODES, MAX_SVG_PATH_SEGMENTS};
use markup_model::ClipArt;
use pdf_content::lopdf::{Document, Object, Stream};

const PROGRESSIVE: &[u8] = include_bytes!("fixtures/image_import/progressive.jpg");
const CMYK: &[u8] = include_bytes!("fixtures/image_import/cmyk.jpg");
const INTERLACED: &[u8] = include_bytes!("fixtures/image_import/interlaced.png");

fn png(width: u32, height: u32, colour: png::ColorType, data: &[u8], density: Option<(u32, u32)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(colour);
    encoder.set_pixel_dims(density.map(|(xppu, yppu)| png::PixelDimensions { xppu, yppu, unit: png::Unit::Meter }));
    encoder.write_header().unwrap().write_image_data(data).unwrap();
    bytes
}

fn jpeg(colour: image::ExtendedColorType, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode(data, 2, 1, colour).unwrap();
    bytes
}

fn jpeg_segment(jpeg: &[u8], marker: u8, body: &[u8]) -> Vec<u8> {
    let mut result = vec![0xff, 0xd8, 0xff, marker];
    result.extend_from_slice(&u16::try_from(body.len() + 2).unwrap().to_be_bytes());
    result.extend_from_slice(body);
    result.extend_from_slice(&jpeg[2..]);
    result
}

fn svg(body: &str) -> ImageSource {
    ImageSource::Svg(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 8">{body}</svg>"#).into_bytes())
}

fn pdf_and_preview(art: &ClipArt) -> (Document, gpu_lines::Shapes) {
    let doc = Document::load_mem(&art.pdf).unwrap();
    assert_eq!(doc.get_pages().len(), 1);
    let (shapes, size) = gpu_lines::clip_shapes(&art.pdf, 0.05, 10.0).unwrap();
    assert!(shapes.not_drawn.is_empty(), "{:?}", shapes.not_drawn);
    for axis in 0..2 { assert!((art.size[axis] - f64::from(size[axis])).abs() < 0.0001); }
    assert_eq!(art.crop, [0.0, 0.0, art.size[0], art.size[1]]);
    (doc, shapes)
}

fn images(doc: &Document) -> impl Iterator<Item = &Stream> {
    doc.objects.values().filter_map(|o| o.as_stream().ok())
        .filter(|stream| stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image"))
}

fn rejects(source: ImageSource, predicate: fn(&ImportError) -> bool, expected: &str) {
    let error = import(source).err().expect("expected image rejection");
    assert!(predicate(&error) && error.to_string().contains(expected), "expected {expected:?}, got {error}");
}

fn unsupported(e: &ImportError) -> bool { matches!(e, ImportError::Unsupported(_)) }
fn limited(e: &ImportError) -> bool { matches!(e, ImportError::Limit(_)) }
fn invalid(e: &ImportError) -> bool { matches!(e, ImportError::Invalid(_)) }

#[test]
fn sniff_uses_magic_and_xml_root() {
    assert_eq!(sniff(b"\x89PNG\r\n\x1a\n"), Some(Format::Png));
    assert_eq!(sniff(b"\xff\xd8\xff\xe0"), Some(Format::Jpeg));
    assert_eq!(sniff(b"\xef\xbb\xbf<?xml version='1.0'?>\n<!-- svg -->\n<s:svg xmlns:s='http://www.w3.org/2000/svg'/>"), Some(Format::Svg));
    assert_eq!(sniff(b"<!DOCTYPE svg SYSTEM 'https://example.com/svg.dtd'><svg/>"), Some(Format::Svg));
    for bytes in [b"some.svg".as_slice(), b"<svgfoo/>", b"<html><svg></svg></html>", b"<!-- <svg /> -->", b"garbage"] {
        assert_eq!(sniff(bytes), None);
    }
}

#[test]
fn png_and_clipboard_keep_straight_alpha_and_top_row_order() {
    let pixels = [255, 0, 0, 100, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 0];
    for (source, expected_w) in [
        (ImageSource::Png(png(2, 2, png::ColorType::Rgba, &pixels, Some((7874, 3937)))), 0.72),
        (ImageSource::Rgba { width: 2, height: 2, pixels: pixels.to_vec() }, 1.5),
    ] {
        let art = import(source).unwrap();
        assert!((art.size[0] - expected_w).abs() < 1e-5);
        let (doc, shapes) = pdf_and_preview(&art);
        let image = images(&doc).find(|s| s.dict.has(b"SMask")).unwrap();
        assert_eq!(image.dict.get(b"Filter").unwrap().as_name().unwrap(), b"FlateDecode");
        assert_eq!(image.decompressed_content().unwrap(), [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
        let stride = 2048 * 4;
        assert_eq!(&shapes.atlas.pages[0][stride + 4..stride + 12], &[100, 0, 0, 100, 0, 255, 0, 255]);
        assert_eq!(&shapes.atlas.pages[0][2 * stride + 4..2 * stride + 12], &[0, 0, 255, 255, 0, 0, 0, 0]);
    }
}

#[test]
fn interlaced_16bit_and_indexed_png_normalise() {
    let art = import(ImageSource::Png(INTERLACED.to_vec())).unwrap();
    let (doc, shapes) = pdf_and_preview(&art);
    assert_eq!(shapes.images, 1);
    let image = images(&doc).find(|s| s.dict.has(b"SMask")).unwrap();
    assert_eq!(image.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), b"DeviceGray");
    assert_eq!(image.decompressed_content().unwrap(), [255, 0, 18].repeat(3));

    let mut indexed = Vec::new();
    let mut encoder = png::Encoder::new(&mut indexed, 2, 1);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::One);
    encoder.set_palette(vec![255, 0, 0, 0, 255, 0]);
    encoder.set_trns(vec![0, 255]);
    encoder.write_header().unwrap().write_image_data(&[0b0100_0000]).unwrap();
    let art = import(ImageSource::Png(indexed)).unwrap();
    let (doc, shapes) = pdf_and_preview(&art);
    assert_eq!(shapes.images, 1);
    let image = images(&doc).find(|s| s.dict.has(b"SMask")).unwrap();
    assert_eq!(image.decompressed_content().unwrap(), [255, 0, 0, 0, 255, 0]);
}

#[test]
fn baseline_gray_and_progressive_jpeg_preserve_dct_and_density() {
    for (jpeg, width, space) in [
        (jpeg(image::ExtendedColorType::Rgb8, &[255, 0, 0, 255, 0, 0]), 1.5, b"DeviceRGB".as_slice()),
        (jpeg(image::ExtendedColorType::L8, &[80, 80]), 1.5, b"DeviceGray".as_slice()),
        (PROGRESSIVE.to_vec(), 1.92, b"DeviceRGB".as_slice()),
    ] {
        let art = import(ImageSource::Jpeg(jpeg.clone())).unwrap();
        assert!((art.size[0] - width).abs() < 1e-6);
        let (doc, shapes) = pdf_and_preview(&art);
        assert_eq!(shapes.images, 1);
        let image = images(&doc).next().unwrap();
        assert_eq!(image.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), space);
        assert_eq!(image.dict.get(b"Filter").unwrap().as_name().unwrap(), b"DCTDecode");
        assert_eq!(image.content, jpeg);
    }
}

#[test]
fn jpeg_exif_resolution_and_orientation() {
    // Little-endian TIFF IFD0: rotate 90 degrees clockwise, DPI [200, 100].
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x04\0".to_vec();
    for (tag, kind, value) in [(0x112_u16, 3_u16, 6_u32), (0x11a, 5, 62), (0x11b, 5, 70), (0x128, 3, 2)] {
        exif.extend(tag.to_le_bytes());
        exif.extend(kind.to_le_bytes());
        exif.extend(1_u32.to_le_bytes());
        exif.extend(value.to_le_bytes());
    }
    for value in [0_u32, 200, 1, 100, 1] { exif.extend(value.to_le_bytes()); }
    let original = jpeg(image::ExtendedColorType::Rgb8, &[255, 0, 0, 0, 255, 0]);
    let art = import(ImageSource::Jpeg(jpeg_segment(&original, 0xe1, &exif))).unwrap();
    assert!(art.size.iter().all(|n| (n - 0.72).abs() < 1e-6));
    let (doc, _) = pdf_and_preview(&art);
    let content = doc.get_and_decode_page_content(doc.get_pages()[&1]).unwrap();
    let matrix = &content.operations.iter().find(|op| op.operator == "cm").unwrap().operands;
    assert!(matrix[1].as_float().unwrap() < 0.0 && matrix[2].as_float().unwrap() > 0.0);
}

#[test]
fn solid_svg_keeps_vectors_viewbox_stroke_and_paint_alpha() {
    let source = svg(r##"<g transform="translate(1 1)"><path d="M0 0 L8 4 Q4 8 0 4Z" style="fill:#ff0000;fill-opacity:0.5;stroke:#0000ff;stroke-width:0.3"/></g>"##);
    let art = import(source).unwrap();
    assert_eq!(art.size, [9.0, 6.0]);
    let (doc, shapes) = pdf_and_preview(&art);
    assert_eq!(images(&doc).count(), 0);
    assert_eq!(shapes.images, 0);
    assert!(shapes.lines > 0 && shapes.triangles > 0);
    assert!(shapes.styles.iter().any(|s| s.colour[3] == 0.5));
    let content = doc.get_and_decode_page_content(doc.get_pages()[&1]).unwrap();
    for op in ["m", "l", "c", "f", "S"] { assert!(content.operations.iter().any(|o| o.operator == op), "missing PDF operation {op}"); }
    let art = import(ImageSource::Svg(b"<svg width='1in' height='25.4mm'><rect width='96' height='96'/></svg>".to_vec())).unwrap();
    assert_eq!(art.size, [72.0, 72.0]);
}

#[test]
fn svg2pdf_uses_pdf_clip_operators_or_soft_masks_depending_on_the_clip_rules() {
    for (geometry, units, expected, soft_mask) in [
        (r#"<rect width="8" height="20" transform="translate(2 0)"/>"#, "userSpaceOnUse", Some("W"), false),
        (r#"<path clip-rule="evenodd" d="M0 0H.5V1H0Z M.2 .2H.3V.8H.2Z"/>"#, "objectBoundingBox", Some("W*"), false),
        (r#"<rect width="8" height="20"/><rect x="2" width="8" height="20" clip-rule="evenodd"/>"#, "userSpaceOnUse", None, true),
    ] {
        let xml = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><clipPath id="test" clipPathUnits="{units}">{geometry}</clipPath></defs><rect width="20" height="20" clip-path="url(#test)"/></svg>"##);
        let tree = svg2pdf::usvg::Tree::from_str(&xml, &Default::default()).unwrap();
        let bytes = svg2pdf::to_pdf(&tree, Default::default(), Default::default()).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        let stream = doc.get_and_decode_page_content(doc.get_pages()[&1]).unwrap();
        assert_eq!(doc.objects.values().filter_map(|o| o.as_dict().ok()).any(|d| d.has(b"SMask")), soft_mask);
        if let Some(expected) = expected {
            assert!(stream.operations.windows(2).any(|pair| pair[0].operator == expected && pair[1].operator == "n"));
            let (shapes, _) = gpu_lines::clip_shapes(&bytes, 0.05, 1.0).unwrap();
            assert!(shapes.not_drawn.is_empty());
            assert!(painted_at(&shapes, [3.0, 10.0]) && !painted_at(&shapes, [15.0, 10.0]));
        }
        assert_eq!(images(&doc).count(), 0);
    }
}

/// Sample the triangles and clip sets returned by clip_shapes, including the
/// nonconvex stencil path. Primitive bounds alone don't show clipping.
fn painted_at(shapes: &gpu_lines::Shapes, p: [f32; 2]) -> bool {
    fn triangle(p: [f32; 2], triangle: &[[f32; 2]]) -> bool {
        let sides = [0, 1, 2].map(|i| {
            let [ax, ay] = triangle[i];
            let [bx, by] = triangle[(i + 1) % 3];
            (bx - ax) * (p[1] - ay) - (by - ay) * (p[0] - ax)
        });
        sides.iter().all(|&s| s >= 0.0) || sides.iter().all(|&s| s <= 0.0)
    }
    shapes.runs.iter().any(|run| {
        shapes.primitives[run.start..run.start + run.len].iter().any(|primitive| {
            let style = shapes.style_of(primitive);
            let set = run.clip.or_else(|| (style.clip > 0.0).then(|| style.clip as usize - 1));
            style.is_triangle() && triangle(p, &primitive.points) && set.is_none_or(|clip| {
                shapes.clips.sets[clip].iter().all(|&shape| {
                    shapes.clips.vertices[shapes.clips.shapes[shape].clone()].chunks_exact(3).any(|t| triangle(p, t))
                })
            })
        })
    })
}

#[test]
fn editor_clips_keep_vector_geometry_and_clip_both_units() {
    let art = import(ImageSource::Svg(include_bytes!("fixtures/image_import/editor_clips.svg").to_vec())).unwrap();
    let (doc, shapes) = pdf_and_preview(&art);
    assert_eq!(images(&doc).count(), 0);
    assert_eq!(shapes.images, 0);
    let page = doc.get_and_decode_page_content(doc.get_pages()[&1]).unwrap();
    for op in ["W", "W*"] {
        assert!(page.operations.windows(2).any(|p| p[0].operator == op && p[1].operator == "n"));
    }
    for (x, y, painted) in [(6.,5.,true), (2.,5.,false), (14.,5.,false), (25.,14.,true), (29.,16.,false), (36.,16.,false)] {
        assert_eq!(painted_at(&shapes, [x * 0.75, (24.0 - y) * 0.75]), painted, "SVG point {x},{y}");
    }
}

#[test]
fn editor_metadata_is_not_painted_or_interpreted() {
    let art = import(ImageSource::Svg(include_bytes!("fixtures/image_import/editor_metadata.svg").to_vec())).unwrap();
    let (_, shapes) = pdf_and_preview(&art);
    assert!(painted_at(&shapes, [2.0, 5.0]));
    assert!(!painted_at(&shapes, [12.0, 5.0]));
}

#[test]
#[ignore = "requires a user-supplied SVG directory; no logos are checked in"]
fn local_svg_samples() {
    let dir = std::env::var_os("KINETIC_TEST_SVG_DIR").expect("set KINETIC_TEST_SVG_DIR to your sample directory");
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"))).collect();
    paths.sort();
    assert!(!paths.is_empty());
    for path in paths {
        let art = import(ImageSource::Svg(std::fs::read(&path).unwrap())).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let (_, shapes) = pdf_and_preview(&art);
        assert_eq!(shapes.images, 0);
        println!("{}: {:.3} × {:.3} pt", path.file_name().unwrap().to_string_lossy(), art.size[0], art.size[1]);
    }
}

#[test]
fn unsupported_raster_features_are_named() {
    rejects(ImageSource::Jpeg(CMYK.to_vec()), unsupported, "CMYK/YCCK");
    let jpeg = jpeg(image::ExtendedColorType::Rgb8, &[255, 0, 0, 255, 0, 0]);
    rejects(ImageSource::Jpeg(jpeg_segment(&jpeg, 0xee, b"Adobe\0\x64\0\0\0\0\0")), unsupported, "Adobe JPEG colour transform");
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_animated(1, 0).unwrap();
    encoder.write_header().unwrap().write_image_data(&[128]).unwrap();
    rejects(ImageSource::Png(bytes), unsupported, "APNG");
}

#[test]
fn unsupported_svg_features_are_named() {
    for (body, name) in [
        (r#"<defs><linearGradient id="g"/></defs>"#, "gradients"),
        (r#"<rect fill="url(#g)"/>"#, "paint servers"),
        (r#"<g opacity=".5"/>"#, "opacity"),
        (r#"<rect style="filter:url(#f)"/>"#, "filter"),
        (r#"<rect mask="url(#m)"/>"#, "mask"),
        (r#"<defs><clipPath id="c"><text>text</text></clipPath></defs>"#, "<text> inside <clipPath>"),
        (r#"<defs><clipPath id="c" clip-path="url(#d)"/></defs>"#, "referencing another clip-path"),
        (r#"<rect clip-path="url(https://example.invalid/assets.svg#c)"/>"#, "local <clipPath>"),
        (r#"<rect clip-path="url(#missing)"/>"#, "does not reference"),
        (r#"<defs><clipPath id="c"><rect width="2" height="2"/><rect clip-rule="evenodd" width="1" height="1"/></clipPath></defs><rect width="3" height="3" clip-path="url(#c)"/>"#, "requires a soft mask"),
        (r#"<defs><clipPath id="c" clip-rule="evenodd"><rect width="2" height="2"/><rect width="1" height="1"/></clipPath></defs><rect width="3" height="3" clip-path="url(#c)"/>"#, "requires a soft mask"),
        (r#"<image href="data:image/png;base64,AAAA"/>"#, "embedded SVG images"),
        (r#"<image href="file:///etc/passwd"/>"#, "external SVG references"),
        (r#"<use href="https://example.com/x.svg#mark"/>"#, "external SVG references"),
        (r#"<script/>"#, "script"),
        (r#"<metadata><script/></metadata>"#, "script"),
        (r#"<foreignObject/>"#, "foreignObject"),
        (r##"<use href="#id" xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="file:///example.svg"/>"##, "external SVG references"),
        (r#"<rect onclick="alert()"/>"#, "event handler"),
        (r#"<animate/>"#, "animate"),
        (r#"<text>hello</text>"#, "convert text to paths"),
        (r#"<style>rect{fill:red}</style>"#, "<style>"),
        (r#"<path d="M0 0L7 7" stroke="red" transform="scale(2 1)"/>"#, "non-uniform scaling"),
        (r#"<path stroke-dasharray="0.001 0.001"/>"#, "stroke-dasharray"),
    ] { rejects(svg(body), if name == "does not reference" { invalid } else { unsupported }, name); }
    rejects(ImageSource::Svg(b"<!DOCTYPE svg SYSTEM 'https://example.com/sniff.dtd'><svg/>".to_vec()), unsupported, "DTDs");
    rejects(ImageSource::Svg(b"<!-- empty DTD --> <!DOCTYPE svg []><svg/>".to_vec()), unsupported, "DTDs");
    rejects(ImageSource::Svg(b"<?xml-stylesheet href='file:///secret.css'?><svg/>".to_vec()), unsupported, "xml-stylesheet");
}

#[test]
fn sizes_are_bounded_before_work() {
    rejects(ImageSource::Jpeg(vec![0; MAX_ENCODED_BYTES + 1]), limited, "Encoded image");
    rejects(ImageSource::Svg(vec![0; MAX_SVG_BYTES + 1]), limited, "SVG exceeds 2 MiB");
    rejects(ImageSource::Rgba { width: 4097, height: 4096, pixels: Vec::new() }, limited, "pixels");
    rejects(ImageSource::Rgba { width: MAX_RASTER_SIDE + 1, height: 1, pixels: Vec::new() }, limited, "one side");
    rejects(ImageSource::Rgba { width: 2, height: 1, pixels: vec![0; 4] }, invalid, "RGBA byte count");
    let mut large_png = Vec::new();
    drop(png::Encoder::new(&mut large_png, 4097, 4096).write_header().unwrap());
    rejects(ImageSource::Png(large_png), limited, "pixels");
    let mut large_jpeg = jpeg(image::ExtendedColorType::L8, &[0, 0]);
    let sof = large_jpeg.windows(2).position(|s| s == b"\xff\xc0").unwrap();
    large_jpeg[sof + 5..sof + 9].copy_from_slice(&[0x10, 0, 0x10, 1]);
    rejects(ImageSource::Jpeg(large_jpeg), limited, "pixels");
    let mut many_scans = jpeg(image::ExtendedColorType::L8, &[0, 0]);
    let end = many_scans.len() - 2;
    many_scans.splice(end..end, b"\xff\xda\x00\x02".repeat(100));
    rejects(ImageSource::Jpeg(many_scans), limited, "100 scans");
    rejects(svg(&format!("{}{}", "<g>".repeat(MAX_SVG_DEPTH), "</g>".repeat(MAX_SVG_DEPTH))), limited, "nesting");
    rejects(svg(&"<g/>".repeat(MAX_SVG_NODES as usize)), limited, "XML nodes");
    rejects(svg(&format!(r#"<path d="M0 0{}"/>"#, "L1 1".repeat(MAX_SVG_PATH_SEGMENTS))), limited, "path segments");
    let clip = format!(r#"<defs><clipPath id="repeated" clipPathUnits="objectBoundingBox"><path d="M0 0{}Z"/></clipPath></defs>"#, "L1 1".repeat(1_000));
    let uses = r#"<rect width="1" height="1" clip-path="url(#repeated)"/>"#.repeat(9);
    rejects(svg(&(clip + &uses)), limited, "clip-path references");
    rejects(svg(r#"<rect width="1" height="1" x="1e10"/>"#), limited, "coordinates");
    rejects(ImageSource::Svg(b"<svg width='20000' height='1'><rect width='1' height='1'/></svg>".to_vec()), limited, "PDF points");
}

#[test]
fn output_pdf_size_is_bounded() {
    let (width, height) = (3100, 2800);
    let mut state = 0x1234_5678_u32;
    let pixels = (0..width * height * 4).map(|_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    }).collect();
    rejects(ImageSource::Rgba { width, height, pixels }, limited, "Image PDF exceeds 32 MiB");
}

#[test]
fn malformed_or_truncated_never_panics() {
    let png = png(1, 1, png::ColorType::Grayscale, &[255], None);
    let jpeg = jpeg(image::ExtendedColorType::L8, &[255, 0]);
    for n in 0..png.len() { assert!(import(ImageSource::Png(png[..n].to_vec())).is_err(), "PNG prefix {n}"); }
    for n in 0..jpeg.len() { assert!(import(ImageSource::Jpeg(jpeg[..n].to_vec())).is_err(), "JPEG prefix {n}"); }
    for xml in [b"garbage".as_slice(), b"<svg>", b"<svg><rect>", b"<svg><path d='M0Z'/></svg>", b"<svg>\xff</svg>"] {
        assert!(import(ImageSource::Svg(xml.to_vec())).is_err());
    }
}
