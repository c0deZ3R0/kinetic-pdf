//! SVG XML preflight and normalization for a file-free converter. Keep only
//! validated drawing nodes; flatten groups within clip paths for usvg.
//!
//! PATH: src/image_import/svg/xml.rs
//! CONSUMED BY: image_import::svg

use std::{collections::HashMap, fmt::Write as _};

use roxmltree::{Attribute, Document, Node};
use svg2pdf::usvg::Transform;

use super::{check_element, coordinate_limit, invalid, unsupported, ImportError, MAX_COORD, MAX_SVG_DEPTH, MAX_SVG_PATH_SEGMENTS, NS};

const XLINK: &str = "http://www.w3.org/1999/xlink";
const XHTML: &str = "http://www.w3.org/1999/xhtml";

pub(super) fn render_element(node: Node<'_, '_>, namespace: Option<&str>) -> bool {
    node.is_element() && node.tag_name().namespace() == namespace && !matches!(node.tag_name().name(), "metadata" | "title" | "desc")
}

pub(super) fn render_attribute(attr: &Attribute<'_, '_>) -> bool {
    let name = attr.name();
    attr.namespace().is_none() && name != "role" && !name.starts_with("aria-") && !name.starts_with("data-")
}

pub(super) fn normalize(doc: &Document<'_>) -> Result<String, ImportError> {
    // Check potentially active content even in subtrees that won't be passed
    // to usvg. Foreign metadata links such as rdf:resource are inert data.
    for node in doc.descendants() {
        if let Some(pi) = node.pi() { return Err(unsupported(format!("SVG processing instruction <?{}?>", pi.target))); }
        if !node.is_element() { continue; }
        if node.ancestors().filter(|parent| parent.is_element()).take(MAX_SVG_DEPTH + 1).count() > MAX_SVG_DEPTH {
            return Err(ImportError::Limit("SVG exceeds 24 levels of nesting"));
        }
        let name = node.tag_name().name();
        if matches!(node.tag_name().namespace(), None | Some(NS | XHTML)) && matches!(name, "script" | "style" | "foreignObject") {
            return Err(unsupported(format!("SVG element <{name}>")));
        }
        for attr in node.attributes() {
            if !matches!(attr.namespace(), None | Some(NS | XLINK)) { continue; }
            let name = attr.name();
            if name.starts_with("on") { return Err(unsupported(format!("SVG event handler {name}"))); }
            if name == "href" {
                let value = attr.value().trim();
                if node.tag_name().name() == "image" && value.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("data:")) {
                    return Err(unsupported("embedded SVG images (data URIs)"));
                }
                if !value.starts_with('#') { return Err(unsupported("external SVG references (href)")); }
            }
        }
    }

    let root = doc.root_element();
    let namespace = root.tag_name().namespace();
    let mut ids = HashMap::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if let Some(id) = node.attribute("id") {
            if ids.insert(id, node.tag_name().name()).is_some() { return Err(invalid("SVG contains duplicate drawing ids")); }
        }
        pending.extend(node.children().filter(|child| render_element(*child, namespace)));
    }
    let mut output = String::new();
    let mut budget = ClipBudget::default();
    write_node(root, &ids, true, None, &mut budget, &mut output)?;
    budget.check()?;
    Ok(output)
}

type Ids<'a> = HashMap<&'a str, &'a str>;

#[derive(Default)]
struct ClipBudget {
    segments: usize,
    expanded: usize,
    cost: HashMap<String, usize>,
    uses: HashMap<String, usize>,
}

impl ClipBudget {
    // usvg can rebuild an objectBoundingBox clip at every reference. Bound
    // that work before simplification, not only the PDF paths we inspect later.
    fn check(&self) -> Result<(), ImportError> {
        let total = self.uses.iter().fold(0_usize, |total, (id, count)| {
            total.saturating_add(count.saturating_mul(self.cost.get(id).copied().unwrap_or(0)))
        });
        if total > MAX_SVG_PATH_SEGMENTS { return Err(ImportError::Limit("SVG clip-path references exceed the path segment budget")); }
        Ok(())
    }
}

fn check_reference(value: &str, ids: &Ids<'_>, in_clip: bool, budget: &mut ClipBudget) -> Result<(), ImportError> {
    if value == "none" { return Ok(()); }
    if in_clip { return Err(unsupported("SVG clipPath referencing another clip-path")); }
    let svgtypes::FuncIRI(id) = svgtypes::FuncIRI::from_str(value).map_err(|_| unsupported("SVG clip-path must reference a local <clipPath> with url(#id)"))?;
    if ids.get(id) != Some(&"clipPath") { return Err(invalid(format!("SVG clip-path does not reference a <clipPath>: #{id}"))); }
    if let Some(count) = budget.uses.get_mut(id) { *count += 1; }
    else { budget.uses.insert(id.into(), 1); }
    Ok(())
}

fn declarations(style: &str) -> impl DoubleEndedIterator<Item = (&str, &str)> {
    // The source validator rejects malformed declarations before this is used.
    style.split(';').filter_map(|part| part.split_once(':')).map(|(key, value)| (key.trim(), value.trim()))
}

fn attr(out: &mut String, name: &str, value: &str) {
    let _ = write!(out, " {name}=\"");
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"), '<' => out.push_str("&lt;"), '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"), '\n' => out.push_str("&#10;"), '\t' => out.push_str("&#9;"),
            _ => out.push(c),
        }
    }
    out.push('"');
}

#[derive(Clone, Copy, Default)]
struct ClipStyle {
    transform: Transform,
    even_odd: bool,
    hidden: bool,
    display_none: bool,
}

impl ClipStyle {
    fn at(mut self, node: Node<'_, '_>) -> Result<Self, ImportError> {
        if let Some(transform) = node.attribute("transform") {
            let t: svgtypes::Transform = transform.parse().map_err(|e| invalid(format!("SVG clipPath transform: {e}")))?;
            self.transform = self.transform.pre_concat(Transform::from_row(t.a as f32, t.b as f32, t.c as f32, t.d as f32, t.e as f32, t.f as f32));
            let t = self.transform;
            if ![t.sx, t.sy, t.kx, t.ky, t.tx, t.ty].iter().all(|v| v.abs() <= MAX_COORD) { return Err(coordinate_limit()); }
            if !t.is_valid() { return Err(invalid("SVG clipPath transform is degenerate")); }
        }
        let property = |name| declarations(node.attribute("style").unwrap_or("")).rfind(|(key, _)| *key == name).map(|(_, v)| v).or_else(|| node.attribute(name).map(str::trim));
        match property("clip-rule") {
            Some("evenodd") => self.even_odd = true,
            Some("nonzero") => self.even_odd = false,
            _ => {}
        }
        match property("visibility") {
            Some("hidden" | "collapse") => self.hidden = true,
            Some("visible") => self.hidden = false,
            _ => {}
        }
        self.display_none |= property("display") == Some("none");
        Ok(self)
    }
}

fn write_node(node: Node<'_, '_>, ids: &Ids<'_>, is_root: bool, inherited_clip: Option<ClipStyle>, budget: &mut ClipBudget, out: &mut String) -> Result<(), ImportError> {
    let tag = node.tag_name();
    let name = tag.name();
    let starts_clip = name == "clipPath";
    if starts_clip && inherited_clip.is_some() { return Err(unsupported("nested SVG <clipPath> definitions")); }
    let in_clip = starts_clip || inherited_clip.is_some();
    let (before, expanded) = (budget.segments, budget.expanded);
    check_element(node, is_root, in_clip, &mut budget.segments)?;
    if in_clip && !starts_clip && name != "g" {
        let segment_count = budget.segments - before;
        // A basic shape has at most ten segments; one input arc can make
        // several cubic segments when normalized by usvg.
        budget.expanded += (segment_count * 4).max(10);
    }
    if let Some(value) = node.attribute("clip-path") { check_reference(value.trim(), ids, in_clip, budget)?; }
    for (key, value) in declarations(node.attribute("style").unwrap_or("")) {
        if key == "clip-path" { check_reference(value, ids, in_clip, budget)?; }
    }

    let clip = in_clip.then(|| inherited_clip.unwrap_or_default().at(node)).transpose()?;
    // usvg only accepts shapes directly inside clipPath. Move each group's
    // transform and inherited clip-rule/visibility to its leaf shapes.
    let flatten = in_clip && name == "g";
    if !flatten {
        let _ = write!(out, "<{name}");
        if is_root { attr(out, "xmlns", NS); }
        for a in node.attributes().filter(render_attribute) {
            if in_clip && matches!(a.name(), "transform" | "style" | "clip-rule" | "visibility" | "display") { continue; }
            attr(out, a.name(), a.value());
        }
        if let Some(clip) = clip.filter(|_| !starts_clip) {
            let Transform { sx, ky, kx, sy, tx, ty } = clip.transform;
            attr(out, "transform", &format!("matrix({sx} {ky} {kx} {sy} {tx} {ty})"));
            attr(out, "clip-rule", if clip.even_odd { "evenodd" } else { "nonzero" });
            if clip.hidden { attr(out, "visibility", "hidden"); }
            if clip.display_none { attr(out, "display", "none"); }
        }
        out.push('>');
    }
    for child in node.children().filter(|child| render_element(*child, tag.namespace())) {
        write_node(child, ids, false, clip, budget, out)?;
    }
    if let Some(id) = node.attribute("id").filter(|_| starts_clip) { budget.cost.insert(id.into(), budget.expanded - expanded); }
    if !flatten { let _ = write!(out, "</{name}>"); }
    Ok(())
}
