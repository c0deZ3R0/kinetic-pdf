//! Count SVG - Parse only bounded, static vector artwork into count paths.
//!
//! No CSS cascade, resources, or browser rendering. Coordinates are unitless
//! or px and paint is monochrome. Artwork is fitted by its geometric bounds,
//! not by viewport whitespace. Stroked transforms must preserve uniform width.
//! Markup-derived SVGs use a presentation flag for optional closed interiors.
//!
//! PATH: crates/markup-model/src/count/svg.rs
//! CONSUMED BY: count::CountMarker::compile

use roxmltree::{Document, Node, ParsingOptions};
use svgtypes::{Color, Length, LengthUnit, NumberListParser, PathParser, PathSegment, TransformListParser, TransformListToken};

use super::*;
use crate::Affine;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
pub(super) const MAX_NODES: u32 = 512;
const MAX_DEPTH: usize = 16;
pub(super) const MAX_COMMANDS: usize = 4096;
pub(super) const MAX_PATH_COMMANDS: usize = 2048;
const MAX_COORD: f64 = 1.0e6;
const MAX_OUTPUT_COORD: f64 = 1.0e5;
const MIN_EXTENT: f64 = 1.0e-9;
const MAX_TRANSFORMS: usize = 16;

pub(super) fn compile(svg: &str, size: f64) -> Result<CompiledCountMarker> {
    if svg.len() > MAX_SVG_BYTES {
        return Err(error("Count SVG exceeds the 64 KiB limit"));
    }
    if svg.contains('&') || svg.contains("<!DOCTYPE") {
        return Err(error("Count SVG cannot contain entity references or declarations"));
    }
    let doc = Document::parse_with_options(svg, ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES })
        .map_err(|e| error(format!("Invalid count SVG XML: {e}")))?;
    for node in doc.descendants() {
        if node.is_pi() || node.is_text() && node.text().is_some_and(|t| !t.trim().is_empty()) {
            return Err(error("Count SVG cannot contain text or XML processing instructions"));
        }
    }
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(error("Count SVG must have an <svg> root"));
    }
    let mut artwork = Artwork::default();
    artwork.walk(root, Paint::default(), Affine::IDENTITY, 0)?;
    let bounds = artwork.bounds.ok_or_else(|| error("Count SVG has no painted geometry"))?;
    let extent = bounds.width().max(bounds.height());
    if !extent.is_finite() || extent < MIN_EXTENT {
        return Err(error("Count SVG must have a positive geometric extent"));
    }
    let centre = bounds.center();
    let scale = size / extent;
    let normalize = |p: Pt| (p - centre).scaled(scale, -scale);
    for path in &mut artwork.paths {
        for command in &mut path.commands {
            *command = command.map(normalize);
            if !command.points().all(|p| bounded_point(p, MAX_OUTPUT_COORD)) {
                return Err(error("Count SVG output coordinate is out of range"));
            }
        }
        if let Some(stroke) = &mut path.stroke {
            // Preserve the imported width ratios at the default size. Size
            // edits only change the nominal path, not the tool's boldness.
            stroke.width_factor *= DEFAULT_SIZE_PT / extent;
            if !(1e-9..=MAX_OUTPUT_COORD / stroke.miter_limit).contains(&stroke.width_factor) {
                return Err(error("Count SVG output stroke width is out of range"));
            }
        }
    }
    let nominal_bounds = Rect::from_corners(normalize(bounds.min), normalize(bounds.max));
    Ok(CompiledCountMarker { paths: artwork.paths, nominal_bounds })
}

type Rgb = [u8; 3];
const BLACK: Rgb = [0; 3];

#[derive(Clone, Copy)]
enum SolidPaint { None, Current, Rgb(Rgb) }

impl SolidPaint {
    fn resolve(self, current: Rgb) -> Option<Rgb> {
        match self {
            Self::None => None,
            Self::Current => Some(current),
            Self::Rgb(rgb) => Some(rgb),
        }
    }
}

#[derive(Clone, Copy)]
struct Paint {
    fill: SolidPaint,
    stroke: SolidPaint,
    current: Rgb,
    fill_rule: CountFillRule,
    width: f64,
    cap: CountCap,
    join: CountJoin,
    miter_limit: f64,
}

impl Default for Paint {
    fn default() -> Self {
        Self { fill: SolidPaint::Rgb(BLACK), stroke: SolidPaint::None, current: BLACK, fill_rule: CountFillRule::NonZero, width: 1.0, cap: CountCap::Butt, join: CountJoin::Miter, miter_limit: 4.0 }
    }
}

impl Paint {
    /// Restricted presentation attributes; only these may also appear inline.
    fn set(&mut self, name: &str, value: &str) -> Result<bool> {
        let bad_value = || error(format!("Unsupported count SVG value for {name}"));
        match name {
            "fill" => self.fill = solid_paint(value)?,
            "stroke" => self.stroke = solid_paint(value)?,
            "color" => self.current = solid_paint(value)?.resolve(self.current).ok_or_else(bad_value)?,
            "fill-rule" => self.fill_rule = match value {
                "nonzero" => CountFillRule::NonZero,
                "evenodd" => CountFillRule::EvenOdd,
                _ => return Err(bad_value()),
            },
            "stroke-width" => self.width = nonnegative(length(value)?)?,
            "stroke-linecap" => self.cap = match value {
                "butt" => CountCap::Butt,
                "round" => CountCap::Round,
                "square" => CountCap::Square,
                _ => return Err(bad_value()),
            },
            "stroke-linejoin" => self.join = match value {
                "miter" => CountJoin::Miter,
                "round" => CountJoin::Round,
                "bevel" => CountJoin::Bevel,
                _ => return Err(bad_value()),
            },
            "stroke-miterlimit" => {
                self.miter_limit = value.parse().map_err(|_| bad_value())?;
                if !(1.0..=32.0).contains(&self.miter_limit) { return Err(bad_value()); }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn solid_paint(value: &str) -> Result<SolidPaint> {
    match value {
        "none" | "transparent" => Ok(SolidPaint::None),
        "currentColor" => Ok(SolidPaint::Current),
        _ => match value.parse::<Color>() {
            Ok(c) if c.alpha == 255 => Ok(SolidPaint::Rgb([c.red, c.green, c.blue])),
            Ok(c) if c.alpha == 0 => Ok(SolidPaint::None),
            _ => Err(error("Count SVG paint must be a solid colour or none")),
        },
    }
}

#[derive(Default)]
struct Artwork {
    paths: Vec<CountPath>,
    bounds: Option<Rect>,
    colour: Option<Rgb>,
    commands: usize,
}

impl Artwork {
    fn walk(&mut self, node: Node<'_, '_>, mut paint: Paint, parent: Affine, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(error("Count SVG is nested too deeply"));
        }
        let tag = node.tag_name();
        if !matches!(tag.namespace(), None | Some(SVG_NS)) {
            return Err(error("Count SVG cannot contain foreign elements"));
        }
        let name = tag.name();
        let geometry_attrs: &[&str] = match name {
            "svg" if depth == 0 => &["viewBox", "width", "height", "version"],
            "g" => &[],
            "path" => &["d", "data-kpdf-fill"],
            "rect" => &["x", "y", "width", "height", "rx", "ry"],
            "circle" => &["cx", "cy", "r"],
            "ellipse" => &["cx", "cy", "rx", "ry"],
            "line" => &["x1", "y1", "x2", "y2"],
            "polyline" | "polygon" => &["points"],
            _ => return Err(error(format!("Unsupported count SVG element <{name}>"))),
        };
        for attribute in node.attributes() {
            let key = attribute.name();
            if attribute.namespace().is_some() {
                return Err(error("Count SVG cannot contain namespaced attributes"));
            }
            if !geometry_attrs.contains(&key) && !matches!(key, "id" | "transform" | "style") && !paint.set(key, attribute.value().trim())? {
                return Err(error(format!("Unsupported count SVG attribute {key}")));
            }
        }
        if let Some(style) = node.attribute("style") {
            for declaration in style.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let (key, value) = declaration.split_once(':').ok_or_else(|| error("Invalid count SVG inline style"))?;
                if !paint.set(key.trim(), value.trim())? {
                    return Err(error(format!("Unsupported count SVG style property {}", key.trim())));
                }
            }
        }
        let tr = transform(node.attribute("transform"))?.then(&parent);
        check_transform(&tr)?;
        if matches!(name, "svg" | "g") {
            if name == "svg" { validate_viewport(node)?; }
            for child in node.children().filter(Node::is_element) {
                self.walk(child, paint, tr, depth + 1)?;
            }
            return Ok(());
        }
        if node.children().any(|n| n.is_element()) {
            return Err(error("Count SVG shapes cannot contain other elements"));
        }
        let mut commands = shape(node, name)?;
        self.commands += commands.len();
        if self.commands > MAX_COMMANDS {
            return Err(error("Count SVG has too many output path commands"));
        }
        for command in &mut commands {
            *command = command.map(|p| tr.apply(p));
            if !command.points().all(|p| bounded_point(p, MAX_COORD)) {
                return Err(error("Transformed count SVG coordinate is out of range"));
            }
        }
        let fill_colour = if name != "line" { paint.fill.resolve(paint.current) } else { None };
        let stroke_colour = if paint.width > 0.0 { paint.stroke.resolve(paint.current) } else { None };
        let fill = fill_colour.map(|_| paint.fill_rule);
        let stroke = if stroke_colour.is_some() {
            let x = tr.apply_vector(Pt::new(1.0, 0.0));
            let y = tr.apply_vector(Pt::new(0.0, 1.0));
            let norm = x.len().max(y.len());
            if (x.len() - y.len()).abs() > norm * 1e-9 || x.dot(y).abs() > norm * norm * 1e-9 {
                return Err(error("Stroked count SVG shapes require uniform, unskewed transforms"));
            }
            Some(CountStroke { width_factor: paint.width * norm, cap: paint.cap, join: paint.join, miter_limit: paint.miter_limit })
        } else { None };
        let fill_role = match node.attribute("data-kpdf-fill") {
            None => CountFillRole::Fallback,
            Some("optional") if fill.is_some() && stroke.is_some() && closed_subpaths(&commands) => CountFillRole::Optional,
            _ => return Err(error("Optional count SVG fill requires closed paths with fill and stroke")),
        };
        if fill.is_some() || stroke.is_some() {
            if let Some(bounds) = path_bounds(&commands) {
                for colour in [fill_colour, stroke_colour].into_iter().flatten() {
                    if self.colour.is_some_and(|old| old != colour) {
                        return Err(error("Count SVG artwork must use a single colour for all fills and strokes"));
                    }
                    self.colour = Some(colour);
                }
                self.bounds = Some(self.bounds.map_or(bounds, |r| r.union(bounds)));
                self.paths.push(CountPath { commands, fill, fill_role, stroke });
            }
        }
        Ok(())
    }
}

fn closed_subpaths(commands: &[CountCommand]) -> bool {
    let mut open = false;
    for cmd in commands {
        match cmd {
            CountCommand::MoveTo(_) if open => return false,
            CountCommand::MoveTo(_) => open = true,
            CountCommand::Close => open = false,
            _ => {}
        }
    }
    !open && matches!(commands.last(), Some(CountCommand::Close))
}

fn validate_viewport(node: Node<'_, '_>) -> Result<()> {
    if let Some(view_box) = node.attribute("viewBox") {
        let numbers = numbers(view_box, 4)?;
        if numbers.len() != 4 { return Err(error("Count SVG viewBox requires four numbers")); }
        positive(numbers[2])?;
        positive(numbers[3])?;
    }
    for attr in ["width", "height"] {
        if let Some(value) = node.attribute(attr) { positive(length(value)?)?; }
    }
    Ok(())
}

fn transform(value: Option<&str>) -> Result<Affine> {
    use TransformListToken::*;
    let mut transform = Affine::IDENTITY;
    let Some(value) = value else { return Ok(transform) };
    for (i, token) in TransformListParser::from(value).enumerate() {
        if i >= MAX_TRANSFORMS { return Err(error("Count SVG transform list is too long")); }
        let next = match token.map_err(|_| error("Invalid count SVG transform"))? {
            Matrix { a, b, c, d, e, f } => Affine([a, b, c, d, e, f]),
            Translate { tx, ty } => Affine::translate(Pt::new(tx, ty)),
            Scale { sx, sy } => Affine([sx, 0.0, 0.0, sy, 0.0, 0.0]),
            Rotate { angle } => Affine::rotate_about(Pt::default(), coordinate(angle)?.to_radians()),
            SkewX { angle } => Affine([1.0, 0.0, coordinate(angle)?.to_radians().tan(), 1.0, 0.0, 0.0]),
            SkewY { angle } => Affine([1.0, coordinate(angle)?.to_radians().tan(), 0.0, 1.0, 0.0, 0.0]),
        };
        check_transform(&next)?;
        transform = next.then(&transform);
        check_transform(&transform)?;
    }
    Ok(transform)
}

fn check_transform(tr: &Affine) -> Result<()> {
    let [a, b, c, d, _, _] = tr.0;
    let det = a * d - b * c;
    if tr.0.into_iter().all(|v| v.abs() <= MAX_COORD) && det.abs() >= 1e-18 {
        Ok(())
    } else {
        Err(error("Count SVG transform is singular or out of range"))
    }
}

fn coordinate(value: f64) -> Result<f64> {
    if value.abs() <= MAX_COORD { Ok(value) } else { Err(error("Count SVG number is out of range")) }
}

fn bounded_point(p: Pt, limit: f64) -> bool { p.x.abs() <= limit && p.y.abs() <= limit }

fn length(value: &str) -> Result<f64> {
    match value.trim().parse::<Length>() {
        Ok(l) if matches!(l.unit, LengthUnit::None | LengthUnit::Px) => coordinate(l.number),
        _ => Err(error("Count SVG lengths must be unitless or px")),
    }
}

fn nonnegative(value: f64) -> Result<f64> {
    if value >= 0.0 { Ok(value) } else { Err(error("Count SVG dimensions cannot be negative")) }
}

fn positive(value: f64) -> Result<f64> {
    if value >= MIN_EXTENT { Ok(value) } else { Err(error("Count SVG dimensions must be positive and in range")) }
}

fn numbers(value: &str, limit: usize) -> Result<Vec<f64>> {
    let mut result = Vec::new();
    for n in NumberListParser::from(value) {
        if result.len() == limit { return Err(error("Count SVG contains too many numbers")); }
        result.push(coordinate(n.map_err(|_| error("Invalid count SVG number list"))?)?);
    }
    Ok(result)
}

fn shape(node: Node<'_, '_>, name: &str) -> Result<Vec<CountCommand>> {
    let optional = |key| node.attribute(key).map(length).transpose();
    let get = |key| optional(key).map(|v| v.unwrap_or(0.0));
    let dim = |key| get(key).and_then(positive);
    let required = |key| node.attribute(key).ok_or_else(|| error(format!("Count SVG {name} requires {key}")));
    let p = Pt::new;
    Ok(match name {
        "path" => parse_path(required("d")?)?,
        "rect" => {
            let (x, y, w, h) = (get("x")?, get("y")?, dim("width")?, dim("height")?);
            let (raw_rx, raw_ry) = (optional("rx")?, optional("ry")?);
            let rx = nonnegative(raw_rx.or(raw_ry).unwrap_or(0.0))?.min(w / 2.0);
            let ry = nonnegative(raw_ry.or(raw_rx).unwrap_or(0.0))?.min(h / 2.0);
            rectangle(x, y, w, h, rx, ry)
        }
        "circle" => {
            let r = dim("r")?;
            ellipse(p(get("cx")?, get("cy")?), r, r)
        }
        "ellipse" => ellipse(p(get("cx")?, get("cy")?), dim("rx")?, dim("ry")?),
        "line" => polygon([p(get("x1")?, get("y1")?), p(get("x2")?, get("y2")?)], false),
        "polyline" | "polygon" => {
            let values = numbers(required("points")?, MAX_PATH_COMMANDS * 2 - 2)?;
            let closed = name == "polygon";
            if values.len() % 2 != 0 || values.len() < if closed { 6 } else { 4 } {
                return Err(error("Invalid count SVG point list"));
            }
            polygon(values.chunks_exact(2).map(|v| p(v[0], v[1])), closed)
        }
        _ => unreachable!("validated SVG shape tag"),
    })
}

fn rectangle(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> Vec<CountCommand> {
    let p = |u, v| Pt::new(x + u, y + v);
    if rx == 0.0 || ry == 0.0 {
        return polygon([p(0.0, 0.0), p(w, 0.0), p(w, h), p(0.0, h)], true);
    }
    let k = 1.0 - 0.552_284_749_830_793_6;
    use CountCommand::*;
    vec![MoveTo(p(rx, 0.0)), LineTo(p(w - rx, 0.0)), CubicTo(p(w - rx * k, 0.0), p(w, ry * k), p(w, ry)),
         LineTo(p(w, h - ry)), CubicTo(p(w, h - ry * k), p(w - rx * k, h), p(w - rx, h)),
         LineTo(p(rx, h)), CubicTo(p(rx * k, h), p(0.0, h - ry * k), p(0.0, h - ry)),
         LineTo(p(0.0, ry)), CubicTo(p(0.0, ry * k), p(rx * k, 0.0), p(rx, 0.0)), Close]
}

fn parse_path(data: &str) -> Result<Vec<CountCommand>> {
    use CountCommand::*;
    let (mut cur, mut start) = (Pt::default(), Pt::default());
    let (mut quad, mut cubic) = (None, None);
    let mut commands = Vec::new();
    let mut closed = false;
    for segment in PathParser::from(data) {
        let segment = segment.map_err(|_| error("Invalid count SVG path data"))?;
        if commands.len() >= MAX_PATH_COMMANDS { return Err(error("Count SVG path is too complex")); }
        if closed && !matches!(segment, PathSegment::MoveTo { .. } | PathSegment::ClosePath { .. }) {
            commands.push(MoveTo(cur));
        }
        let pt = |abs, x, y| if abs { Pt::new(x, y) } else { cur + Pt::new(x, y) };
        let (last_quad, last_cubic) = (quad.take(), cubic.take());
        closed = false;
        let command = match segment {
            PathSegment::MoveTo { abs, x, y } => { cur = pt(abs, x, y); start = cur; MoveTo(cur) }
            PathSegment::LineTo { abs, x, y } => { cur = pt(abs, x, y); LineTo(cur) }
            PathSegment::HorizontalLineTo { abs, x } => { cur.x = if abs { x } else { cur.x + x }; LineTo(cur) }
            PathSegment::VerticalLineTo { abs, y } => { cur.y = if abs { y } else { cur.y + y }; LineTo(cur) }
            PathSegment::CurveTo { abs, x1, y1, x2, y2, x, y } => {
                let (a, b, to) = (pt(abs, x1, y1), pt(abs, x2, y2), pt(abs, x, y));
                cubic = Some(b);
                cur = to;
                CubicTo(a, b, to)
            }
            PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                let (a, b, to) = (cur * 2.0 - last_cubic.unwrap_or(cur), pt(abs, x2, y2), pt(abs, x, y));
                cubic = Some(b);
                cur = to;
                CubicTo(a, b, to)
            }
            PathSegment::Quadratic { abs, x1, y1, x, y } => {
                let (a, to) = (pt(abs, x1, y1), pt(abs, x, y));
                quad = Some(a);
                let command = elevate(cur, a, to);
                cur = to;
                command
            }
            PathSegment::SmoothQuadratic { abs, x, y } => {
                let (a, to) = (cur * 2.0 - last_quad.unwrap_or(cur), pt(abs, x, y));
                quad = Some(a);
                let command = elevate(cur, a, to);
                cur = to;
                command
            }
            PathSegment::EllipticalArc { abs, rx, ry, x_axis_rotation, large_arc, sweep, x, y } => {
                let to = pt(abs, x, y);
                let from = cur;
                cur = to;
                let rx = nonnegative(coordinate(rx)?)?;
                let ry = nonnegative(coordinate(ry)?)?;
                let x_rotation = coordinate(x_axis_rotation)?.to_radians();
                if !bounded_point(to, MAX_COORD) { return Err(error("Count SVG arc coordinate is out of range")); }
                if from == to { continue; }
                // Avoid underflow in the ellipse solver's squared endpoint
                // separation. Coordinates this close are not useful artwork.
                if from.dist(to) < 1e-100 { return Err(error("Count SVG arc endpoints are too close")); }
                let arc = kurbo::SvgArc {
                    from: Point::new(from.x, from.y), to: Point::new(to.x, to.y), radii: kurbo::Vec2::new(rx, ry),
                    x_rotation, large_arc, sweep,
                };
                if let Some(arc) = kurbo::Arc::from_svg_arc(&arc) {
                    // Check the resolved radii before expanding a segment; SVG
                    // can scale tiny or disproportionate radii up dramatically.
                    if !bounded_point(Pt::new(arc.radii.x, arc.radii.y), MAX_COORD)
                        || !bounded_point(Pt::new(arc.center.x, arc.center.y), MAX_COORD) {
                        return Err(error("Count SVG arc expansion is out of range"));
                    }
                    let tolerance = arc.radii.x.max(arc.radii.y) * 1e-6;
                    let previous_len = commands.len();
                    arc.to_cubic_beziers(tolerance, |a, b, end| {
                        commands.push(CubicTo(Pt::new(a.x, a.y), Pt::new(b.x, b.y), Pt::new(end.x, end.y)));
                    });
                    if previous_len < commands.len() {
                        if let Some(CubicTo(_, _, end)) = commands.last_mut() { *end = to; }
                        continue;
                    }
                    return Err(error("Invalid count SVG arc expansion"));
                }
                if rx != 0.0 && ry != 0.0 { return Err(error("Invalid count SVG arc")); }
                LineTo(to)
            }
            PathSegment::ClosePath { .. } => { cur = start; closed = true; Close }
        };
        if !command.points().all(|p| bounded_point(p, MAX_COORD)) {
            return Err(error("Count SVG path coordinate is out of range"));
        }
        commands.push(command);
    }
    if commands.is_empty() || commands.len() > MAX_PATH_COMMANDS {
        return Err(error("Count SVG path is empty or too complex"));
    }
    Ok(commands)
}

fn elevate(from: Pt, control: Pt, to: Pt) -> CountCommand {
    CountCommand::CubicTo(from + (control - from) * (2.0 / 3.0), to + (control - to) * (2.0 / 3.0), to)
}
