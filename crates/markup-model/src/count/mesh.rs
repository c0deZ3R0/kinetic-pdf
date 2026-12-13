//! Count meshes - Bounded tessellation and a shared renderability check.
//!
//! Vertices are local PDF points, y up. An exhausted budget discards the
//! entire symbol; never draw incomplete artwork. Paint batches separate
//! interior colours from outlines without changing their relative order.
//!
//! PATH: crates/markup-model/src/count/mesh.rs
//! CONSUMED BY: count SVG validation, viewer and PDF appearances

use std::ops::Range;

use lyon_tessellation::{
    geometry_builder::{BuffersBuilder, VertexBuffers}, math::{point, Point}, path::{iterator::PathIterator, Path},
    FillOptions, FillRule, FillTessellator, FillVertex, LineCap, LineJoin, StrokeOptions, StrokeTessellator, StrokeVertex,
};

use super::{CompiledCountMarker, CountCap, CountCommand, CountFillRole, CountFillRule, CountJoin, Pt};

// u16 indices give lyon a hard vertex cap across all of a symbol's parts.
// Limit flattened input too: a fill sweep allocates before emitting vertices.
const MAX_FLAT_EVENTS: usize = 16_384;
const MAX_PATH_EVENTS: usize = 4_096;

#[derive(Clone, Debug, PartialEq)]
pub struct CountMesh {
    pub vertices: Vec<Pt>,
    pub indices: Vec<u16>,
    /// Nonempty batches in paint order. No vertex index is shared across
    /// batches, so a renderer can colour each batch independently.
    pub batches: Vec<CountMeshBatch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountMeshBatch {
    pub paint: CountPaint,
    /// Range in `CountMesh::indices`, not in its vertex array.
    pub indices: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountPaint { Fill(CountFillRole), Stroke }

fn batch(batches: &mut Vec<CountMeshBatch>, paint: CountPaint, start: usize, end: usize) {
    if start < end { batches.push(CountMeshBatch { paint, indices: start..end }); }
}

impl CompiledCountMarker {
    /// Triangulate the same fill rules and strokes as the vector appearance.
    /// `None` means one of the rendering limits was exceeded.
    pub fn tessellate(&self, base_stroke_pt: f64) -> Option<CountMesh> {
        let mut buffers: VertexBuffers<Point, u16> = VertexBuffers::new();
        let mut batches = Vec::new();
        let mut fill = FillTessellator::new();
        let mut stroke = StrokeTessellator::new();
        let xy = |p: Pt| point(p.x as f32, p.y as f32);
        let tolerance = (self.nominal_bounds.width().max(self.nominal_bounds.height()) as f32 * 0.0001).clamp(0.001, 0.1);
        let mut events = 0;
        for part in &self.paths {
            let mut builder = Path::builder();
            let mut open = false;
            for &cmd in &part.commands {
                if cmd.points().any(|p| !p.is_finite()) { return None; }
                match cmd {
                    CountCommand::MoveTo(p) => {
                        if open { builder.end(false); }
                        builder.begin(xy(p));
                        open = true;
                    }
                    CountCommand::LineTo(p) if open => { builder.line_to(xy(p)); }
                    CountCommand::CubicTo(a, b, p) if open => { builder.cubic_bezier_to(xy(a), xy(b), xy(p)); }
                    CountCommand::Close if open => { builder.end(true); open = false; }
                    _ => {}
                }
            }
            if open { builder.end(false); }
            let curves = builder.build();
            let mut flat = Path::builder();
            for (i, event) in curves.iter().flattened(tolerance).enumerate() {
                events += 1;
                if i >= MAX_PATH_EVENTS || events > MAX_FLAT_EVENTS { return None; }
                flat.path_event(event);
            }
            let path = flat.build();
            if let Some(rule) = part.fill {
                let rule = match rule { CountFillRule::NonZero => FillRule::NonZero, CountFillRule::EvenOdd => FillRule::EvenOdd };
                let options = FillOptions::tolerance(tolerance).with_fill_rule(rule);
                let start = buffers.indices.len();
                fill.tessellate_path(&path, &options, &mut BuffersBuilder::new(&mut buffers, |v: FillVertex<'_>| v.position())).ok()?;
                batch(&mut batches, CountPaint::Fill(part.fill_role), start, buffers.indices.len());
            }
            if let Some(pen) = &part.stroke {
                let width = (base_stroke_pt * pen.width_factor) as f32;
                if width <= 0.0 { continue; }
                // Prevent extreme offsets and cap/join subdivision.
                if !width.is_finite() || width > 1.0e6 { return None; }
                let cap = match pen.cap { CountCap::Butt => LineCap::Butt, CountCap::Round => LineCap::Round, CountCap::Square => LineCap::Square };
                let join = match pen.join { CountJoin::Miter => LineJoin::Miter, CountJoin::Round => LineJoin::Round, CountJoin::Bevel => LineJoin::Bevel };
                let options = StrokeOptions::tolerance(tolerance.max(width * 0.0001)).with_line_width(width).with_line_cap(cap).with_line_join(join)
                    .with_miter_limit((pen.miter_limit as f32).max(1.0));
                let start = buffers.indices.len();
                stroke.tessellate_path(&path, &options, &mut BuffersBuilder::new(&mut buffers, |v: StrokeVertex<'_, '_>| v.position())).ok()?;
                batch(&mut batches, CountPaint::Stroke, start, buffers.indices.len());
            }
        }
        Some(CountMesh {
            vertices: buffers.vertices.into_iter().map(|p| Pt::new(f64::from(p.x), f64::from(p.y))).collect(),
            indices: buffers.indices,
            batches,
        })
    }
}
