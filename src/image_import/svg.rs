//! Restricted, vector-only SVG import. Validate XML before simplification
//! so unsupported content does not disappear from the saved PDF or preview.
//! Strip non-rendering metadata and normalize clip groups before conversion.
//!
//! PATH: src/image_import/svg.rs
//! CONSUMED BY: image_import

mod xml;

use markup_model::ClipArt;
use roxmltree::{Document, Error, ParsingOptions};
use svg2pdf::{usvg, ConversionOptions, PageOptions};

use super::{clip, invalid, unsupported, ImportError, DEFAULT_DPI};

pub const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SVG_DEPTH: usize = 24;
pub const MAX_SVG_NODES: u32 = 8_192;
pub const MAX_SVG_PATH_SEGMENTS: usize = 32_768;
pub const MAX_SVG_SIDE_PT: f32 = 14_400.0;
const MAX_COORD: f32 = 1_000_000.0;
const NS: &str = "http://www.w3.org/2000/svg";

fn after_xml_prolog(bytes: &[u8]) -> Option<&[u8]> {
    let mut data = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    loop {
        data = data.trim_ascii_start();
        let (prefix, end): (&[u8], &[u8]) = if data.starts_with(b"<!--") { (b"<!--", b"-->") }
            else if data.starts_with(b"<?") { (b"<?", b"?>") }
            else { break };
        let index = data[prefix.len()..].windows(end.len()).position(|window| window == end)?;
        data = &data[prefix.len() + index + end.len()..];
    }
    Some(data)
}

fn doctype(bytes: &[u8]) -> Option<&[u8]> {
    bytes.strip_prefix(b"<!DOCTYPE").filter(|r| r.first().is_some_and(u8::is_ascii_whitespace))
}

pub(super) fn sniff(bytes: &[u8]) -> bool {
    let Some(data) = after_xml_prolog(&bytes[..bytes.len().min(16_384)]) else { return false; };
    let name = if let Some(rest) = doctype(data) {
        rest.trim_ascii_start()
    } else {
        let Some(rest) = data.strip_prefix(b"<") else { return false; };
        rest
    };
    let Some(end) = name.iter().position(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>')) else { return false; };
    let qualified = &name[..end];
    qualified == b"svg" || qualified.iter().position(|&b| b == b':').is_some_and(|colon| {
        colon != 0 && qualified[..colon].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) && &qualified[colon + 1..] == b"svg"
    })
}

pub(super) fn import(bytes: &[u8]) -> Result<ClipArt, ImportError> {
    if bytes.len() > MAX_SVG_BYTES { return Err(ImportError::Limit("SVG exceeds 2 MiB")); }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("SVG must be UTF-8 XML"))?;
    // roxmltree's no-DTD option still accepts an empty declaration.
    if after_xml_prolog(bytes).and_then(doctype).is_some() { return Err(unsupported("SVG document type declarations (DTDs)")); }
    let doc = Document::parse_with_options(text, ParsingOptions { allow_dtd: false, nodes_limit: MAX_SVG_NODES }).map_err(|e| match e {
        Error::DtdDetected => unsupported("SVG document type declarations (DTDs)"),
        Error::NodesLimitReached => ImportError::Limit("SVG exceeds 8,192 XML nodes"),
        _ => invalid(format!("SVG XML: {e}")),
    })?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" || !matches!(root.tag_name().namespace(), None | Some(NS)) {
        return Err(invalid("SVG requires an <svg> root element"));
    }
    let svg = xml::normalize(&doc)?;
    let options = usvg::Options {
        dpi: DEFAULT_DPI as f32,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &options).map_err(|e| invalid(format!("SVG: {e}")))?;
    let factor = 72.0 / DEFAULT_DPI as f32;
    let size = [tree.size().width() * factor, tree.size().height() * factor];
    if !size.iter().all(|n| (0.01..=MAX_SVG_SIDE_PT).contains(n)) {
        return Err(ImportError::Limit("SVG sides must be between 0.01 and 14,400 PDF points"));
    }
    let mut drawn_segments = 0;
    check_tree(tree.root(), &mut drawn_segments)?;
    if drawn_segments == 0 { return Err(invalid("SVG has no visible paths")); }
    let pdf = svg2pdf::to_pdf(&tree, ConversionOptions { embed_text: false, ..Default::default() }, PageOptions { dpi: DEFAULT_DPI as f32 })
        .map_err(|e| ImportError::Pdf(e.to_string()))?;
    clip(pdf, size.map(f64::from))
}

fn check_element(node: roxmltree::Node<'_, '_>, is_root: bool, in_clip: bool, segments: &mut usize) -> Result<(), ImportError> {
    let tag = node.tag_name();
    let name = tag.name();
    if in_clip && !matches!(name, "clipPath" | "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline") {
        return Err(unsupported(format!("SVG <{name}> inside <clipPath>; use paths or basic shapes")));
    }
    match name {
        "svg" if is_root => {}
        "g" | "defs" | "clipPath" | "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline" => {}
        "text" | "tspan" | "textPath" => return Err(unsupported("SVG text; convert text to paths first")),
        "linearGradient" | "radialGradient" | "pattern" => return Err(unsupported("SVG gradients and patterns")),
        "image" => return Err(unsupported("SVG images")),
        _ => return Err(unsupported(format!("SVG element <{name}>"))),
    }
    if node.children().any(|child| child.is_text() && child.text().is_some_and(|text| !text.trim().is_empty())) {
        return Err(unsupported("SVG text outside <title> or <desc>; convert text to paths first"));
    }
    if !matches!(name, "svg" | "g" | "defs" | "clipPath") && node.children().any(|child| xml::render_element(child, tag.namespace())) {
        return Err(unsupported(format!("child elements of SVG <{name}>")));
    }
    for attr in node.attributes() {
        let key = attr.name();
        let value = attr.value().trim();
        if !xml::render_attribute(&attr) { continue; }
        match key {
            "clipPathUnits" if name == "clipPath" && matches!(value, "userSpaceOnUse" | "objectBoundingBox") => {}
            "id" | "class" => {}
            "version" if is_root => {}
            "d" if name == "path" => {
                for segment in svgtypes::PathParser::from(value) {
                    segment.map_err(|e| invalid(format!("SVG path: {e}")))?;
                    add_segments(segments, 1)?;
                }
            }
            "points" if matches!(name, "polygon" | "polyline") => {
                let mut count = 0;
                for value in svgtypes::NumberListParser::from(value) {
                    let n = value.map_err(|e| invalid(format!("SVG points: {e}")))?;
                    if !(n.abs() <= f64::from(MAX_COORD)) { return Err(coordinate_limit()); }
                    if count % 2 == 0 { add_segments(segments, 1)?; }
                    count += 1;
                }
                if count % 2 != 0 { return Err(invalid("SVG points need x/y pairs")); }
            }
            "width" | "height" if is_root || name == "rect" => check_length(key, value)?,
            "x" | "y" | "rx" | "ry" if name == "rect" => check_length(key, value)?,
            "cx" | "cy" if matches!(name, "circle" | "ellipse") => check_length(key, value)?,
            "r" if name == "circle" => check_length(key, value)?,
            "rx" | "ry" if name == "ellipse" => check_length(key, value)?,
            "x1" | "y1" | "x2" | "y2" if name == "line" => check_length(key, value)?,
            "viewBox" if is_root => {
                let viewbox: svgtypes::ViewBox = value.parse().map_err(|e| invalid(format!("SVG viewBox: {e}")))?;
                if ![viewbox.x, viewbox.y, viewbox.w, viewbox.h].iter().all(|v| v.abs() <= f64::from(MAX_COORD)) { return Err(coordinate_limit()); }
            }
            "preserveAspectRatio" if is_root => { value.parse::<svgtypes::AspectRatio>().map_err(|e| invalid(format!("SVG preserveAspectRatio: {e}")))?; }
            "transform" => {
                let t: svgtypes::Transform = value.parse().map_err(|e| invalid(format!("SVG transform: {e}")))?;
                if ![t.a, t.b, t.c, t.d, t.e, t.f].iter().all(|v| v.abs() <= f64::from(MAX_COORD)) { return Err(coordinate_limit()); }
            }
            "style" => {
                for declaration in value.split(';').map(str::trim).filter(|d| !d.is_empty()) {
                    let (property, value) = declaration.split_once(':').ok_or_else(|| invalid("SVG inline style declaration"))?;
                    check_style(property.trim(), value.trim())?;
                }
            }
            _ => check_style(key, value)?,
        }
    }
    Ok(())
}

fn check_length(key: &str, value: &str) -> Result<(), ImportError> {
    let len: svgtypes::Length = value.parse().map_err(|e| invalid(format!("SVG {key}: {e}")))?;
    if !(len.number.abs() <= f64::from(MAX_COORD)) { return Err(coordinate_limit()); }
    if matches!(len.unit, svgtypes::LengthUnit::Em | svgtypes::LengthUnit::Ex) {
        return Err(unsupported(format!("font-relative units in SVG {key}")));
    }
    Ok(())
}

fn check_style(key: &str, value: &str) -> Result<(), ImportError> {
    let valid = match key {
        "fill" | "stroke" | "color" => {
            if value.starts_with("url(") { return Err(unsupported("SVG paint servers (gradient, pattern or external URL)")); }
            matches!(value, "inherit" | "currentColor") || (value == "none" && key != "color") || value.parse::<svgtypes::Color>().is_ok()
        }
        "fill-rule" | "clip-rule" => matches!(value, "inherit" | "nonzero" | "evenodd"),
        // Checked separately against the sanitized document's own ids.
        "clip-path" => true,
        "fill-opacity" | "stroke-opacity" | "stroke-miterlimit" => value == "inherit" || value.parse::<svgtypes::Number>().is_ok(),
        "opacity" => {
            // Anything but exactly 1 can need an isolated transparency group
            // (even one object when it has overlapping fill and stroke).
            if !value.parse::<svgtypes::Number>().is_ok_and(|n| n.0 == 1.0) {
                return Err(unsupported("SVG opacity on a group or object; use fill-opacity or stroke-opacity instead"));
            }
            true
        }
        "stroke-width" => { if value != "inherit" { check_length(key, value)?; } true }
        "stroke-linecap" => matches!(value, "inherit" | "butt" | "round" | "square"),
        "stroke-linejoin" => matches!(value, "inherit" | "miter" | "round" | "bevel"),
        "visibility" => matches!(value, "inherit" | "visible" | "hidden" | "collapse"),
        "display" => matches!(value, "inherit" | "inline" | "none"),
        key if key.starts_with("on") => return Err(unsupported(format!("SVG event handler {key}"))),
        _ => return Err(unsupported(format!("SVG attribute or style property {key}"))),
    };
    if !valid { return Err(unsupported(format!("value of SVG {key}"))); }
    Ok(())
}

fn check_tree(group: &usvg::Group, segments: &mut usize) -> Result<(), ImportError> {
    if let Some(clip) = group.clip_path() {
        let t = group.abs_transform().pre_concat(clip.transform());
        let mut rules = [0; 2];
        check_clip_tree(clip.root(), t, segments, &mut rules)?;
        // svg2pdf writes W* only for one even-odd shape. Mixed rules and
        // multiple even-odd shapes become a soft mask, not a PDF clip path.
        if rules[1] > 0 && rules.iter().sum::<usize>() > 1 {
            return Err(unsupported("SVG clipPath with mixed clip-rule values or multiple even-odd shapes (requires a soft mask)"));
        }
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(group) => check_tree(group, segments)?,
            usvg::Node::Path(path) if path.is_visible() => {
                let bounds = path.abs_stroke_bounding_box();
                let local = path.data().bounds();
                let t = path.abs_transform();
                if ![bounds.left(), bounds.right(), bounds.top(), bounds.bottom(), local.left(), local.right(), local.top(), local.bottom(), t.sx, t.sy, t.kx, t.ky, t.tx, t.ty]
                    .iter().all(|n| n.abs() <= MAX_COORD) { return Err(coordinate_limit()); }
                if path.stroke().is_some() {
                    let a = t.sx.hypot(t.ky);
                    let b = t.kx.hypot(t.sy);
                    if (a - b).abs() > a.max(b) * 1e-4 || (t.sx * t.kx + t.ky * t.sy).abs() > a * b * 1e-4 {
                        return Err(unsupported("SVG strokes with non-uniform scaling or skew"));
                    }
                }
                add_segments(segments, path.data().segments().count())?;
            }
            usvg::Node::Path(_) => {}
            _ => return Err(unsupported("non-path SVG content")),
        }
    }
    Ok(())
}

fn check_clip_tree(group: &usvg::Group, to_page: usvg::Transform, segments: &mut usize, rules: &mut [usize; 2]) -> Result<(), ImportError> {
    if group.clip_path().is_some() { return Err(unsupported("SVG clipPath referencing another clip-path")); }
    for node in group.children() {
        match node {
            usvg::Node::Group(group) => check_clip_tree(group, to_page, segments, rules)?,
            usvg::Node::Path(path) => {
                if let Some(fill) = path.fill() { rules[usize::from(fill.rule() == usvg::FillRule::EvenOdd)] += 1; }
                let bounds = path.data().bounds();
                let t = to_page.pre_concat(path.abs_transform());
                let mut points = [
                    usvg::tiny_skia_path::Point::from_xy(bounds.left(), bounds.top()),
                    usvg::tiny_skia_path::Point::from_xy(bounds.right(), bounds.top()),
                    usvg::tiny_skia_path::Point::from_xy(bounds.right(), bounds.bottom()),
                    usvg::tiny_skia_path::Point::from_xy(bounds.left(), bounds.bottom()),
                ];
                t.map_points(&mut points);
                if !points.iter().all(|p| p.x.abs() <= MAX_COORD && p.y.abs() <= MAX_COORD) { return Err(coordinate_limit()); }
                add_segments(segments, path.data().segments().count())?;
            }
            _ => return Err(unsupported("SVG clipPath containing anything other than shapes")),
        }
    }
    Ok(())
}

fn add_segments(total: &mut usize, count: usize) -> Result<(), ImportError> {
    *total += count;
    if *total > MAX_SVG_PATH_SEGMENTS { return Err(ImportError::Limit("SVG exceeds 32,768 path segments")); }
    Ok(())
}

fn coordinate_limit() -> ImportError { ImportError::Limit("SVG coordinates or transforms exceed the supported range") }
