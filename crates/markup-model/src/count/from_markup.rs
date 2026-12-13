//! Count artwork from markup geometry - Combine same-page paths without
//! modifying sources. The generated SVG goes through the same bounded parser
//! and renderability checks as an imported symbol.
//!
//! PATH: crates/markup-model/src/count/from_markup.rs
//! CONSUMED BY: count-tool creation from the app's markup context menu

use std::fmt::Write as _;

use super::*;
use crate::{geom, Frame, Geometry, Markup, MarkupKind as Kind};

const MAX_SOURCE_COORD: f64 = 1.0e12;

impl CountMarker {
    /// Cheap kind/geometry eligibility test. Conversion checks all values,
    /// complexity and sheet membership. No SVG is built by this predicate.
    pub fn supports_markup(markup: &Markup) -> bool {
        use Geometry::*;
        match (&markup.kind, &markup.geometry) {
            (Kind::Length | Kind::Polylength | Kind::Line | Kind::Arrow, Line { .. } | Polyline { .. } | CurvedPath { .. }) => true,
            (Kind::Area | Kind::Perimeter | Kind::Volume, Polygon { .. } | CurvedPolygon { .. }) => true,
            (Kind::Box, Polygon { pts, holes }) => pts.len() == 4 && holes.is_empty(),
            (Kind::Ellipse, Polygon { pts, holes }) => pts.len() == 4 && holes.is_empty(),
            (Kind::Ellipse | Kind::Radius | Kind::Diameter, Ellipse { .. }) => true,
            (Kind::Radius | Kind::Diameter, Line { .. }) => true,
            (Kind::Pen, Ink { .. }) => true,
            _ => false,
        }
    }

    /// Create a 10pt symbol from same-page sources in the supplied paint
    /// order. Quantities, labels, colours, patterns and dashes are not copied.
    /// Stroke widths become ratios to the first positive source width: use a
    /// base width of 1pt for the resulting tool, then adjust it as desired.
    pub fn from_markups(markups: &[Markup]) -> Result<Self> {
        let first = markups.first().ok_or_else(|| error("Select at least one markup to create a count symbol"))?;
        if markups.len() > svg::MAX_NODES as usize - 2 {
            return Err(error("Too many source markups for one count symbol"));
        }
        let reference_width = markups.iter().map(|m| m.style.width).find(|w| w.is_finite() && *w > 0.0).unwrap_or(1.0);
        let mut parts = Parts::default();
        for markup in markups {
            if markup.page != first.page { return Err(error("Count symbol sources must be on the same sheet")); }
            if !Self::supports_markup(markup) {
                return Err(error(format!("{} markups cannot be used in a count symbol", markup.kind.label())));
            }
            let width = markup.style.width;
            if !width.is_finite() || width < 0.0 { return Err(error("A count symbol source has an invalid stroke width")); }
            // A hairline has no nominal width to preserve and uses the base
            // width. Clamp extremes so the symbol remains legible at 10pt.
            let width_factor = if width == 0.0 { 1.0 } else { (width / reference_width).clamp(0.02, 20.0) };
            parts.add_markup(markup, width_factor)?;
        }
        parts.marker()
    }
}

#[derive(Default)]
struct Parts {
    items: Vec<Part>,
    commands: usize,
}

struct Part {
    commands: Vec<CountCommand>,
    interior: bool,
    width_factor: f64,
}

fn point_ok(p: Pt) -> bool { p.x.abs() <= MAX_SOURCE_COORD && p.y.abs() <= MAX_SOURCE_COORD }

fn bad_points() -> CountMarkerError { error("A count symbol source has invalid or out-of-range coordinates") }

fn bad_shape() -> CountMarkerError { error("A count symbol source has incomplete or degenerate geometry") }

fn too_complex() -> CountMarkerError { error("The source markup geometry is too complex for one count symbol") }

impl Parts {
    fn push(&mut self, part: Part) -> Result<()> {
        if part.commands.len() > svg::MAX_PATH_COMMANDS || self.items.len() >= svg::MAX_NODES as usize - 2 {
            return Err(too_complex());
        }
        self.commands += part.commands.len();
        if self.commands > svg::MAX_COMMANDS { return Err(too_complex()); }
        if !part.commands.iter().flat_map(|cmd| cmd.points()).all(point_ok) { return Err(bad_points()); }
        self.items.push(part);
        Ok(())
    }

    fn add_markup(&mut self, markup: &Markup, width_factor: f64) -> Result<()> {
        use Geometry::*;
        let part = |commands, interior| Part { commands, interior, width_factor };
        let geometry = &markup.geometry;
        let commands = match geometry {
            Line { a, b } => {
                if !point_ok(*a) || !point_ok(*b) { return Err(bad_points()); }
                if a == b { return Err(bad_shape()); }
                if matches!(markup.kind, Kind::Radius | Kind::Diameter) {
                    let (center, radius) = if markup.kind == Kind::Radius { (*a, a.dist(*b)) } else { (a.midpoint(*b), a.dist(*b) / 2.0) };
                    self.push(part(ellipse(center, radius, radius), true))?;
                }
                polygon([*a, *b], false)
            }
            Polyline { pts } => append_path(Vec::new(), pts, &[], false)?,
            CurvedPath { anchors, controls } => {
                if controls.len() != anchors.len().saturating_sub(1) { return Err(bad_shape()); }
                append_path(Vec::new(), anchors, controls, false)?
            }
            Ellipse { rect } => {
                if !point_ok(rect.min) || !point_ok(rect.max) { return Err(bad_points()); }
                if rect.width() <= 0.0 || rect.height() <= 0.0 { return Err(bad_shape()); }
                return self.push(part(ellipse(rect.center(), rect.width() / 2.0, rect.height() / 2.0), true));
            }
            Polygon { pts, .. } if markup.kind == Kind::Ellipse => {
                if !pts.iter().copied().all(point_ok) { return Err(bad_points()); }
                let frame = Frame::of(pts).ok_or_else(bad_shape)?;
                let hx = frame.width / 2.0;
                let hy = frame.height / 2.0;
                let oval = ellipse(Pt::new(hx, hy), hx, hy).into_iter().map(|cmd| cmd.map(|p| frame.to_user(p.x, p.y))).collect();
                return self.push(part(oval, true));
            }
            Polygon { pts, holes } => {
                let mut commands = append_path(Vec::new(), pts, &[], true)?;
                for hole in holes { commands = append_path(commands, hole, &[], true)?; }
                return self.push(part(commands, true));
            }
            CurvedPolygon { pts, controls, holes, hole_controls } => {
                if !geometry.has_valid_polygon_controls() { return Err(bad_shape()); }
                let mut commands = append_path(Vec::new(), pts, controls, true)?;
                for (hole, controls) in holes.iter().zip(hole_controls) {
                    commands = append_path(commands, hole, controls, true)?;
                }
                return self.push(part(commands, true));
            }
            Ink { strokes } => {
                if strokes.is_empty() { return Err(bad_shape()); }
                let mut commands = Vec::new();
                for stroke in strokes {
                    if let [dot] = stroke.as_slice() {
                        // The round cap at the zero-length segment preserves
                        // a pen tap when other geometry sets the nominal size.
                        if commands.len() + 2 > svg::MAX_PATH_COMMANDS { return Err(too_complex()); }
                        commands.extend([CountCommand::MoveTo(*dot), CountCommand::LineTo(*dot)]);
                    } else {
                        commands = append_path(commands, stroke, &[], false)?;
                    }
                }
                return self.push(part(commands, false));
            }
            Points { .. } => return Err(error("Count marks cannot be used in a count symbol")),
        };
        let mut commands = commands;
        if markup.kind == Kind::Arrow {
            let (from, tip) = arrow_tip(geometry).ok_or_else(bad_shape)?;
            let width = markup.style.width.clamp(0.0, MAX_SOURCE_COORD);
            let [left, right] = geom::arrow_head(from, tip, width);
            commands.extend(polygon([left, tip, right], false));
        }
        self.push(part(commands, false))
    }

    fn marker(self) -> Result<CountMarker> {
        let bounds = self.items.iter().filter_map(|part| path_bounds(&part.commands)).reduce(|a, b| a.union(b)).ok_or_else(bad_shape)?;
        let extent = bounds.width().max(bounds.height());
        if !extent.is_finite() || extent < 1e-9 { return Err(bad_shape()); }
        let centre = bounds.center();
        let unit = DEFAULT_SIZE_PT / extent;
        let half = DEFAULT_SIZE_PT / 2.0;
        let normalize = |p: Pt| (p - centre).scaled(unit, -unit) + Pt::new(half, half);
        let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">"#);
        for part in self.items {
            let fill = if part.interior { r#"fill="black" fill-rule="evenodd" data-kpdf-fill="optional""# } else { r#"fill="none""# };
            write!(&mut svg, r#"<path {fill} stroke="black" stroke-width="{:.8}" stroke-linecap="round" stroke-linejoin="round" d=""#, part.width_factor).unwrap();
            for command in part.commands {
                let bounded = command.map(normalize);
                write_command(&mut svg, bounded);
                if svg.len() > MAX_SVG_BYTES { return Err(too_complex()); }
            }
            svg.push_str(r#""/>"#);
        }
        svg.push_str("</svg>");
        let marker = CountMarker { size_pt: DEFAULT_SIZE_PT, symbol: CountSymbol::Svg { svg } };
        marker.validate()?;
        Ok(marker)
    }
}

fn append_path(mut commands: Vec<CountCommand>, mut points: &[Pt], controls: &[Option<Pt>], closed: bool) -> Result<Vec<CountCommand>> {
    use CountCommand::*;
    // Normalized straight polygons don't repeat the first anchor, but some
    // older drawing imports do. Curve control slots, by contrast, are exact.
    if closed && controls.is_empty() && points.len() > 1 && points.first() == points.last() {
        points = &points[..points.len() - 1];
    }
    if points.len() < if closed && !controls.iter().any(Option::is_some) { 3 } else { 2 } {
        return Err(bad_shape());
    }
    if points.len().saturating_add(commands.len()).saturating_add(2) > svg::MAX_PATH_COMMANDS {
        return Err(too_complex());
    }
    if !points.iter().chain(controls.iter().flatten()).copied().all(point_ok) { return Err(bad_points()); }
    commands.push(MoveTo(points[0]));
    for (i, pair) in points.windows(2).enumerate() {
        commands.push(segment(pair[0], controls.get(i).copied().flatten(), pair[1]));
    }
    if closed {
        if let Some(Some(control)) = controls.last() {
            commands.push(segment(*points.last().unwrap(), Some(*control), points[0]));
        }
        commands.push(Close);
    }
    Ok(commands)
}

fn segment(from: Pt, control: Option<Pt>, to: Pt) -> CountCommand {
    if let Some(c) = control {
        CountCommand::CubicTo(from + (c - from) * (2.0 / 3.0), to + (c - to) * (2.0 / 3.0), to)
    } else { CountCommand::LineTo(to) }
}

fn arrow_tip(geometry: &Geometry) -> Option<(Pt, Pt)> {
    let (anchors, controls): (&[Pt], &[Option<Pt>]) = match geometry {
        Geometry::Line { a, b } => return Some((*a, *b)),
        Geometry::Polyline { pts } => (pts, &[]),
        Geometry::CurvedPath { anchors, controls } => (anchors, controls),
        _ => return None,
    };
    anchors.windows(2).enumerate().rev().find_map(|(i, pair)| {
        let (a, tip) = (pair[0], pair[1]);
        let from = controls.get(i).copied().flatten().filter(|&c| c != tip).unwrap_or(a);
        (from != tip).then_some((from, tip))
    })
}

fn write_command(svg: &mut String, command: CountCommand) {
    match command {
        CountCommand::MoveTo(p) => write!(svg, "M{:.8} {:.8}", p.x, p.y).unwrap(),
        CountCommand::LineTo(p) => write!(svg, "L{:.8} {:.8}", p.x, p.y).unwrap(),
        CountCommand::CubicTo(a, b, p) => write!(svg, "C{:.8} {:.8} {:.8} {:.8} {:.8} {:.8}", a.x, a.y, b.x, b.y, p.x, p.y).unwrap(),
        CountCommand::Close => svg.push('Z'),
    }
}
