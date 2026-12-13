//! Count markers - Shared, bounded compilation of explicit count artwork.
//!
//! Artwork (built-in, imported SVG or derived from markups) is centred at the
//! count point, y-up and page-aligned. Nominal size excludes stroke. Missing
//! artwork selects legacy drawing.
//!
//! PATH: crates/markup-model/src/count.rs
//! CONSUMED BY: markup styles/store, viewer, tool presets, MCP, PDF appearances

use std::fmt;

use kurbo::{CubicBez, ParamCurveExtrema, Point};
use serde::{Deserialize, Serialize};

use crate::{Pt, Rect};

mod from_markup;
mod mesh;
mod svg;

pub use mesh::{CountMesh, CountMeshBatch, CountPaint};

pub const DEFAULT_SIZE_PT: f64 = 10.0;
pub const MIN_SIZE_PT: f64 = 0.1;
pub const MAX_SIZE_PT: f64 = 1000.0;
pub const MAX_SVG_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountMarker {
    pub size_pt: f64,
    pub symbol: CountSymbol,
}

impl Default for CountMarker {
    fn default() -> Self {
        Self { size_pt: DEFAULT_SIZE_PT, symbol: CountSymbol::Plus }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CountSymbol {
    Plus,
    X,
    Circle,
    Square,
    Triangle,
    Diamond,
    Svg { svg: String },
}

impl CountSymbol {
    /// Whether this is a closed built-in. Inspect compiled paths for SVGs.
    pub fn nominally_closed(&self) -> bool {
        matches!(self, Self::Circle | Self::Square | Self::Triangle | Self::Diamond)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Plus => "plus",
            Self::X => "x",
            Self::Circle => "circle",
            Self::Square => "square",
            Self::Triangle => "triangle",
            Self::Diamond => "diamond",
            Self::Svg { .. } => "svg",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledCountMarker {
    pub paths: Vec<CountPath>,
    pub nominal_bounds: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CountPath {
    pub commands: Vec<CountCommand>,
    pub fill: Option<CountFillRule>,
    /// How to paint the interior, when `fill` supplies a fill rule.
    pub fill_role: CountFillRole,
    pub stroke: Option<CountStroke>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CountCommand {
    MoveTo(Pt),
    LineTo(Pt),
    CubicTo(Pt, Pt, Pt),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountFillRule { NonZero, EvenOdd }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountFillRole {
    /// Paint only when the tool has an explicit fill colour.
    Optional,
    /// Paint with the stroke colour and opacity if no fill colour is set.
    Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CountStroke {
    /// Multiply the tool's base stroke width in PDF points by this factor.
    pub width_factor: f64,
    pub cap: CountCap,
    pub join: CountJoin,
    pub miter_limit: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountCap { Butt, Round, Square }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountJoin { Miter, Round, Bevel }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountMarkerError(String);

impl fmt::Display for CountMarkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

impl std::error::Error for CountMarkerError {}

type Result<T> = std::result::Result<T, CountMarkerError>;

fn error(message: impl Into<String>) -> CountMarkerError { CountMarkerError(message.into()) }

impl CountMarker {
    pub fn validate(&self) -> Result<()> { self.compile().map(|_| ()) }

    pub fn validate_for_width(&self, base_stroke_pt: f64) -> Result<()> {
        self.compile_for_width(base_stroke_pt).map(|_| ())
    }

    /// Authoring requires visible ink. Keep PDF loading separate so existing
    /// transparent marks can still round-trip without changing their artwork.
    pub fn validate_style(&self, style: &crate::Style) -> Result<()> {
        if !(0.0..=1000.0).contains(&style.width) {
            return Err(error("Count marker stroke width must be 0–1000 PDF points"));
        }
        let mesh = self.compile()?.tessellate(style.width)
            .ok_or_else(|| error("Count marker exceeds the render complexity limit at this stroke width"))?;
        let visible = mesh.batches.iter().any(|batch| match batch.paint {
            CountPaint::Stroke => style.opacity > 0.0,
            CountPaint::Fill(_) if style.fill.is_some() => style.fill_opacity > 0.0,
            CountPaint::Fill(CountFillRole::Fallback) => style.opacity > 0.0,
            CountPaint::Fill(CountFillRole::Optional) => false,
        });
        if !visible { return Err(error("A count symbol needs a visible stroke or fill. Increase stroke width or opacity, or choose a visible fill.")); }
        Ok(())
    }

    /// Compile and verify that the chosen width fits the shared render budget.
    pub fn compile_for_width(&self, base_stroke_pt: f64) -> Result<CompiledCountMarker> {
        if !(0.0..=1000.0).contains(&base_stroke_pt) {
            return Err(error("Count marker stroke width must be 0–1000 PDF points"));
        }
        let compiled = self.compile()?;
        let already_checked = base_stroke_pt == 1.0 && matches!(self.symbol, CountSymbol::Svg { .. });
        if !already_checked && compiled.tessellate(base_stroke_pt).is_none() {
            return Err(error("Count marker exceeds the render complexity limit at this stroke width"));
        }
        Ok(compiled)
    }

    pub fn compile(&self) -> Result<CompiledCountMarker> {
        if !(MIN_SIZE_PT..=MAX_SIZE_PT).contains(&self.size_pt) {
            return Err(error(format!("Count marker size must be {MIN_SIZE_PT}–{MAX_SIZE_PT} PDF points")));
        }
        let h = self.size_pt / 2.0;
        let p = Pt::new;
        let commands = match &self.symbol {
            CountSymbol::Plus => vec![CountCommand::MoveTo(p(-h, 0.0)), CountCommand::LineTo(p(h, 0.0)), CountCommand::MoveTo(p(0.0, -h)), CountCommand::LineTo(p(0.0, h))],
            CountSymbol::X => vec![CountCommand::MoveTo(p(-h, -h)), CountCommand::LineTo(p(h, h)), CountCommand::MoveTo(p(-h, h)), CountCommand::LineTo(p(h, -h))],
            CountSymbol::Circle => ellipse(p(0.0, 0.0), h, h),
            CountSymbol::Square => polygon([p(-h, -h), p(h, -h), p(h, h), p(-h, h)], true),
            CountSymbol::Triangle => {
                let v = h * 3.0_f64.sqrt() / 2.0;
                polygon([p(-h, -v), p(h, -v), p(0.0, v)], true)
            }
            CountSymbol::Diamond => polygon([p(-h, 0.0), p(0.0, h), p(h, 0.0), p(0.0, -h)], true),
            CountSymbol::Svg { svg } => {
                let compiled = svg::compile(svg, self.size_pt)?;
                if !compiled.tessellate(1.0).is_some_and(|mesh| !mesh.indices.is_empty()) {
                    return Err(error("Count SVG has no visible artwork or exceeds the render complexity limit"));
                }
                return Ok(compiled);
            }
        };
        let nominal_bounds = path_bounds(&commands).expect("builtin has geometry");
        let stroke = CountStroke { width_factor: 1.0, cap: CountCap::Round, join: CountJoin::Round, miter_limit: 4.0 };
        let fill = self.symbol.nominally_closed().then_some(CountFillRule::NonZero);
        Ok(CompiledCountMarker { paths: vec![CountPath { commands, fill, fill_role: CountFillRole::Optional, stroke: Some(stroke) }], nominal_bounds })
    }
}

impl CompiledCountMarker {
    /// Whether an explicit fill colour can change this artwork.
    pub fn has_fill(&self) -> bool { self.paths.iter().any(|path| path.fill.is_some()) }

    /// Conservative painted bounds, including square caps and any miter joins.
    pub fn bounds(&self, base_stroke_pt: f64) -> Rect {
        let pad = if base_stroke_pt.is_finite() && base_stroke_pt > 0.0 {
            self.paths.iter().filter_map(|path| path.stroke).map(|stroke| {
                let cap = if stroke.cap == CountCap::Square { std::f64::consts::SQRT_2 } else { 1.0 };
                let join = if stroke.join == CountJoin::Miter { stroke.miter_limit } else { 1.0 };
                base_stroke_pt * (stroke.width_factor * 0.5 * cap.max(join))
            }).fold(0.0, f64::max)
        } else { 0.0 };
        self.nominal_bounds.expand(pad)
    }

    pub fn bounds_at(&self, centre: Pt, base_stroke_pt: f64) -> Rect {
        let bounds = self.bounds(base_stroke_pt);
        Rect { min: bounds.min + centre, max: bounds.max + centre }
    }
}

impl CountCommand {
    fn map(self, map: impl Fn(Pt) -> Pt) -> Self {
        match self {
            Self::MoveTo(p) => Self::MoveTo(map(p)),
            Self::LineTo(p) => Self::LineTo(map(p)),
            Self::CubicTo(a, b, p) => Self::CubicTo(map(a), map(b), map(p)),
            Self::Close => Self::Close,
        }
    }

    fn points(self) -> impl Iterator<Item = Pt> {
        match self {
            Self::MoveTo(p) | Self::LineTo(p) => [Some(p), None, None],
            Self::CubicTo(a, b, p) => [Some(a), Some(b), Some(p)],
            Self::Close => [None, None, None],
        }.into_iter().flatten()
    }
}

fn polygon(points: impl IntoIterator<Item = Pt>, closed: bool) -> Vec<CountCommand> {
    let mut points = points.into_iter();
    let Some(first) = points.next() else { return Vec::new() };
    std::iter::once(CountCommand::MoveTo(first)).chain(points.map(CountCommand::LineTo))
        .chain(closed.then_some(CountCommand::Close)).collect()
}

fn ellipse(c: Pt, rx: f64, ry: f64) -> Vec<CountCommand> {
    let p = |x: f64, y: f64| c + Pt::new(x * rx, y * ry);
    let k = 0.552_284_749_830_793_6;
    use CountCommand::*;
    vec![MoveTo(p(1.0, 0.0)), CubicTo(p(1.0, k), p(k, 1.0), p(0.0, 1.0)),
         CubicTo(p(-k, 1.0), p(-1.0, k), p(-1.0, 0.0)), CubicTo(p(-1.0, -k), p(-k, -1.0), p(0.0, -1.0)),
         CubicTo(p(k, -1.0), p(1.0, -k), p(1.0, 0.0)), Close]
}

fn path_bounds(commands: &[CountCommand]) -> Option<Rect> {
    let (mut from, mut start) = (Pt::default(), Pt::default());
    let mut bounds: Option<Rect> = None;
    let point = |p: Pt| Point::new(p.x, p.y);
    for &command in commands {
        let seg = match command {
            CountCommand::MoveTo(p) => { from = p; start = p; continue; }
            CountCommand::LineTo(p) => {
                let r = Rect::from_corners(from, p);
                from = p;
                r
            }
            CountCommand::CubicTo(a, b, p) => {
                let r = CubicBez::new(point(from), point(a), point(b), point(p)).bounding_box();
                from = p;
                Rect::from_corners(Pt::new(r.x0, r.y0), Pt::new(r.x1, r.y1))
            }
            CountCommand::Close => {
                // The closing edge cannot enlarge bounds. A move-close alone
                // has no nominal geometry.
                from = start;
                continue;
            }
        };
        bounds = Some(bounds.map_or(seg, |r| r.union(seg)));
    }
    bounds
}
