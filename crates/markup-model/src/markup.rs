//! A markup as data: its kind, geometry in PDF points, style, and the facts
//! an estimator attaches to it.
//!
//! Style and metadata are plain serialisable data kept apart from any tool
//! logic. Structural groups carry a name and orientation separate from each
//! member's own descriptive metadata and geometry.
//!
//! PATH: crates/markup-model/src/markup.rs
//! CONSUMED BY: markup-model, the app's session and tools, and pdf-io

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::geom::{self, Pt, Rect};
use crate::id::{LayerId, MarkupGroupId, MarkupId, PageIndex};
use crate::text::{callout_start, Frame};
use crate::viewport::ScaleRef;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Markup {
    /// Written to /NM.
    pub id: MarkupId,
    pub page: PageIndex,
    pub kind: MarkupKind,
    /// In user space.
    pub geometry: Geometry,
    pub style: Style,
    pub meta: MarkupMeta,
    /// The layer it is on. See `layers`.
    #[serde(default)]
    pub layer: LayerId,
    /// Structural membership, scoped to this page. Not the legacy group label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<MarkupGroupId>,
    /// The group's display name; empty means unnamed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group_name: String,
    /// The orientation of the group's axes, in radians in PDF user space.
    #[serde(default, skip_serializing_if = "zero_angle")]
    pub group_angle: f64,
    pub scale_ref: ScaleRef,
    pub extras: Extras,
}

fn zero_angle(angle: &f64) -> bool {
    *angle == 0.0
}

impl Markup {
    /// A new markup with default style, metadata and extras.
    pub fn new(page: PageIndex, kind: MarkupKind, geometry: Geometry) -> Markup {
        Markup {
            id: MarkupId::new(),
            page,
            kind,
            geometry,
            style: Style::default(),
            meta: MarkupMeta::default(),
            layer: LayerId::DEFAULT,
            group_id: None,
            group_name: String::new(),
            group_angle: 0.0,
            scale_ref: ScaleRef::Page,
            extras: Extras::default(),
        }
    }

    /// Bounds for placing the markup on a page, including a text callout's
    /// shaft but not stroke or arrowhead padding. Invalid coordinates or a
    /// callout without a usable text frame give `None`.
    pub fn placement_bounds(&self) -> Option<Rect> {
        if !self.geometry.is_finite() {
            return None;
        }
        let bounds = self.geometry.bounds()?;
        if !bounds.min.is_finite() || !bounds.max.is_finite() {
            return None;
        }
        let Some(text) = self.extras.text.as_ref().filter(|_| self.kind == MarkupKind::Text) else { return Some(bounds) };
        if text.callout_control.is_some_and(|p| !p.is_finite()) {
            return None;
        }
        let Some(tip) = text.callout else { return Some(bounds) };
        if !tip.is_finite() {
            return None;
        }
        let Geometry::Polygon { pts, .. } = &self.geometry else { return None };
        let frame = Frame::of(pts)?;
        let (x, y) = frame.to_box(tip);
        if ![frame.width, frame.height, x, y].into_iter().all(f64::is_finite) {
            return None;
        }
        let (x, y) = callout_start(frame.width, frame.height, (x, y));
        let start = frame.to_user(x, y);
        if !start.is_finite() {
            return None;
        }
        let leader = text.callout_control.map_or_else(|| Rect::from_corners(start, tip), |c| geom::quadratic_bounds(start, c, tip));
        (leader.min.is_finite() && leader.max.is_finite()).then(|| bounds.union(leader))
    }

    /// Every place on the page it's at: geometry points and any callout's tip
    /// and curve control, to take it somewhere else whole.
    pub fn for_each_place_mut(&mut self, mut f: impl FnMut(&mut Pt)) {
        self.geometry.for_each_point_mut(&mut f);
        self.for_each_callout_point_mut(f);
    }

    pub(crate) fn for_each_callout_point_mut(&mut self, f: impl FnMut(&mut Pt)) {
        if let Some(text) = self.extras.text.as_mut() {
            text.callout.iter_mut().chain(text.callout_control.iter_mut()).for_each(f);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarkupKind {
    Length,
    Polylength,
    Area,
    Perimeter,
    Count,
    Angle,
    Radius,
    Diameter,
    Volume,
    Text,
    Cloud,
    Highlight,
    Pen,
    Box,
    Ellipse,
    /// A closed drawing, with straight or curved edges, without a quantity.
    Polygon,
    /// A plain line drawn on the page, with nothing measured.
    Line,
    Arrow,
    /// A piece of a page lifted out and placed as a markup: its drawing, in
    /// vector form, is in `Extras::clip`, and its geometry is its four
    /// corners, the drawing's bottom left first and on round anticlockwise.
    Clip,
}

impl MarkupKind {
    /// Whether it's a measurement, with quantities, rather than a plain
    /// drawing or note.
    /// What this kind is called, for a list or a heading.
    pub fn label(self) -> &'static str {
        match self {
            MarkupKind::Length => "Length",
            MarkupKind::Polylength => "Polylength",
            MarkupKind::Area => "Area",
            MarkupKind::Perimeter => "Perimeter",
            MarkupKind::Count => "Count",
            MarkupKind::Angle => "Angle",
            MarkupKind::Radius => "Radius",
            MarkupKind::Diameter => "Diameter",
            MarkupKind::Volume => "Volume",
            MarkupKind::Text => "Text",
            MarkupKind::Cloud => "Cloud",
            MarkupKind::Highlight => "Highlight",
            MarkupKind::Pen => "Pen",
            MarkupKind::Box => "Rectangle",
            MarkupKind::Ellipse => "Ellipse",
            MarkupKind::Polygon => "Polygon",
            MarkupKind::Line => "Line",
            MarkupKind::Arrow => "Arrow",
            MarkupKind::Clip => "Clip",
        }
    }

    pub fn is_measurement(self) -> bool {
        use MarkupKind::*;
        matches!(self, Length | Polylength | Area | Perimeter | Count | Angle | Radius | Diameter | Volume)
    }

    /// Whether its quantities need a scale. Counts and angles don't.
    pub fn needs_scale(self) -> bool {
        self.is_measurement() && !matches!(self, MarkupKind::Count | MarkupKind::Angle)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Geometry {
    Line { a: Pt, b: Pt },
    Polyline { pts: Vec<Pt> },
    /// A closed ring, not repeating its first point, with cutouts.
    Polygon { pts: Vec<Pt>, holes: Vec<Vec<Pt>> },
    /// A count's marks.
    Points { pts: Vec<Pt> },
    Ellipse { rect: Rect },
    Ink { strokes: Vec<Vec<Pt>> },
    /// Open path with one control slot per pair of adjacent anchors.
    /// `None` draws a straight segment; `Some` is a quadratic Bézier control.
    /// Use this variant only when at least one slot is `Some`.
    CurvedPath { anchors: Vec<Pt>, controls: Vec<Option<Pt>> },
    /// Closed rings with no repeated closing anchor. Each anchor has one
    /// outgoing control slot, including the edge from last to first. Keep
    /// slots even for straight rings; use this variant only if any ring curves.
    CurvedPolygon { pts: Vec<Pt>, controls: Vec<Option<Pt>>, holes: Vec<Vec<Pt>>, hole_controls: Vec<Vec<Option<Pt>>> },
}

/// One flattened ring or path. Missing slots are treated as straight for
/// display; measurement validates the slot layout separately.
fn flatten_path(pts: &[Pt], controls: &[Option<Pt>], closed: bool) -> Vec<Pt> {
    let mut out = Vec::with_capacity(pts.len());
    out.extend(pts.first().copied());
    let count = if closed && pts.len() > 1 { pts.len() } else { pts.len().saturating_sub(1) };
    for i in 0..count {
        let end = pts[(i + 1) % pts.len()];
        if let Some(&Some(control)) = controls.get(i) {
            let before = out.len();
            geom::flatten_quadratic(pts[i], control, end, geom::PATH_FLATNESS, &mut out);
            if closed && pts.len() == 2 && out.len() == before + 1 {
                // A shallow D or lens still needs a sample off its chord
                // for the flattened ring to enclose any material.
                out.insert(before, geom::quadratic_point(pts[i], control, end, 0.5));
            }
        } else {
            out.push(end);
        }
    }
    if closed {
        strip_closing_point(&mut out);
    }
    out
}

fn strip_closing_point(pts: &mut Vec<Pt>) {
    while pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
}

impl Geometry {
    /// The points of a line or open polyline, sampling any quadratic segments
    /// in PDF user space. The flatness target is 0.01 point, with bounded
    /// subdivision. Other shapes return an empty path.
    pub fn flattened_path(&self) -> Vec<Pt> {
        match self {
            Geometry::Line { a, b } => vec![*a, *b],
            Geometry::Polyline { pts } => pts.clone(),
            Geometry::CurvedPath { anchors, controls } => flatten_path(anchors, controls, false),
            _ => Vec::new(),
        }
    }

    /// The open path's halfway point by flattened length in PDF user space.
    /// An empty or non-finite path gives `None`; a zero-length path gives its first point.
    pub fn path_label_anchor(&self) -> Option<Pt> {
        fn halfway(pts: &[Pt]) -> Option<Pt> {
            let first = *pts.first()?;
            let mut remaining = geom::path_length(pts, 1.0, 1.0) * 0.5;
            if !remaining.is_finite() || !first.is_finite() {
                return None;
            }
            if remaining == 0.0 {
                return Some(first);
            }
            for pair in pts.windows(2) {
                let distance = pair[0].dist(pair[1]);
                if distance > 0.0 && remaining <= distance {
                    return Some(pair[0] + (pair[1] - pair[0]) * (remaining / distance));
                }
                remaining -= distance;
            }
            pts.last().copied()
        }
        match self {
            Geometry::Line { a, b } => halfway(&[*a, *b]),
            Geometry::Polyline { pts } => halfway(pts),
            Geometry::CurvedPath { .. } if self.is_finite() => halfway(&self.flattened_path()),
            _ => None,
        }
    }

    /// Builds a closed polygon without repeated closing anchors, padding
    /// missing slots with `None` and discarding extra slots. All-straight
    /// polygons keep the legacy variant.
    pub fn polygon_with_controls(mut pts: Vec<Pt>, mut controls: Vec<Option<Pt>>, mut holes: Vec<Vec<Pt>>, mut hole_controls: Vec<Vec<Option<Pt>>>) -> Geometry {
        strip_closing_point(&mut pts);
        controls.resize(pts.len(), None);
        hole_controls.resize_with(holes.len(), Vec::new);
        for (hole, slots) in holes.iter_mut().zip(&mut hole_controls) {
            strip_closing_point(hole);
            slots.resize(hole.len(), None);
        }
        if controls.iter().chain(hole_controls.iter().flatten()).any(Option::is_some) {
            Geometry::CurvedPolygon { pts, controls, holes, hole_controls }
        } else {
            Geometry::Polygon { pts, holes }
        }
    }

    /// Vertex lists for the outline and cutouts, without repeated closure points.
    /// Curves use the same flatness target as [`Self::flattened_path`].
    pub fn flattened_polygon(&self) -> Option<(Vec<Pt>, Vec<Vec<Pt>>)> {
        match self {
            Geometry::Polygon { pts, holes } => {
                let (mut pts, mut holes) = (pts.clone(), holes.clone());
                strip_closing_point(&mut pts);
                holes.iter_mut().for_each(strip_closing_point);
                Some((pts, holes))
            }
            Geometry::CurvedPolygon { pts, controls, holes, hole_controls } => {
                let outline = flatten_path(pts, controls, true);
                let cutouts = holes.iter().enumerate().map(|(i, hole)| {
                    flatten_path(hole, hole_controls.get(i).map_or(&[], Vec::as_slice), true)
                }).collect();
                Some((outline, cutouts))
            }
            _ => None,
        }
    }

    pub(crate) fn curve_controls(&self, ring: usize) -> &[Option<Pt>] {
        match self {
            Geometry::CurvedPath { controls, .. } | Geometry::CurvedPolygon { controls, .. } if ring == 0 => controls,
            Geometry::CurvedPolygon { hole_controls, .. } => hole_controls.get(ring - 1).map_or(&[], Vec::as_slice),
            _ => &[],
        }
    }

    pub(crate) fn has_valid_polygon_controls(&self) -> bool {
        let Geometry::CurvedPolygon { pts, controls, holes, hole_controls } = self else { return false };
        controls.len() == pts.len()
            && hole_controls.len() == holes.len()
            && holes.iter().zip(hole_controls).all(|(hole, slots)| hole.len() == slots.len())
            && controls.iter().chain(hole_controls.iter().flatten()).any(Option::is_some)
    }

    /// Where scale resolution looks: the first point placed.
    pub fn first_point(&self) -> Option<Pt> {
        match self {
            Geometry::Line { a, .. } => Some(*a),
            Geometry::Polyline { pts } | Geometry::Polygon { pts, .. } | Geometry::CurvedPolygon { pts, .. } | Geometry::Points { pts } => pts.first().copied(),
            Geometry::CurvedPath { anchors, .. } => anchors.first().copied(),
            Geometry::Ellipse { rect } => Some(rect.center()),
            Geometry::Ink { strokes } => strokes.iter().flatten().next().copied(),
        }
    }

    /// The box around the shape, including curve extrema, cutouts, and an
    /// ellipse's whole box. Strokes and labels aren't counted.
    pub fn bounds(&self) -> Option<Rect> {
        match self {
            Geometry::Line { a, b } => Some(Rect::from_corners(*a, *b)),
            Geometry::Polyline { pts } | Geometry::Points { pts } => Rect::around(pts),
            Geometry::CurvedPath { anchors, controls } => {
                let mut bounds = Rect::around(anchors)?;
                for (pair, control) in anchors.windows(2).zip(controls) {
                    if let Some(control) = control {
                        bounds = bounds.union(geom::quadratic_bounds(pair[0], *control, pair[1]));
                    }
                }
                Some(bounds)
            }
            Geometry::Polygon { pts, holes } => Rect::around(pts.iter().chain(holes.iter().flatten())),
            Geometry::CurvedPolygon { pts, holes, .. } => {
                let mut bounds = Rect::around(pts.iter().chain(holes.iter().flatten()))?;
                for (r, ring) in std::iter::once(pts).chain(holes).enumerate() {
                    if ring.len() < 2 {
                        continue;
                    }
                    for (i, control) in self.curve_controls(r).iter().take(ring.len()).enumerate() {
                        if let Some(c) = control {
                            bounds = bounds.union(geom::quadratic_bounds(ring[i], *c, ring[(i + 1) % ring.len()]));
                        }
                    }
                }
                Some(bounds)
            }
            Geometry::Ellipse { rect } => Some(*rect),
            Geometry::Ink { strokes } => Rect::around(strokes.iter().flatten()),
        }
    }

    /// Vertex lists in handle order. Curved shapes expose anchors only, not
    /// quadratic controls or sampled points.
    pub fn rings(&self) -> Vec<&[Pt]> {
        match self {
            Geometry::Line { a, b } => vec![std::slice::from_ref(a), std::slice::from_ref(b)],
            Geometry::Polyline { pts } | Geometry::Points { pts } => vec![pts],
            Geometry::CurvedPath { anchors, .. } => vec![anchors],
            Geometry::Polygon { pts, holes } | Geometry::CurvedPolygon { pts, holes, .. } => {
                std::iter::once(pts.as_slice()).chain(holes.iter().map(Vec::as_slice)).collect()
            }
            Geometry::Ellipse { rect } => vec![std::slice::from_ref(&rect.min), std::slice::from_ref(&rect.max)],
            Geometry::Ink { strokes } => strokes.iter().map(Vec::as_slice).collect(),
        }
    }

    pub fn is_finite(&self) -> bool {
        self.rings().iter().all(|r| r.iter().all(|p| p.is_finite()))
            && match self {
                Geometry::CurvedPath { controls, .. } => controls.iter().flatten().all(|p| p.is_finite()),
                Geometry::CurvedPolygon { controls, hole_controls, .. } => {
                    controls.iter().chain(hole_controls.iter().flatten()).flatten().all(|p| p.is_finite())
                }
                _ => true,
            }
    }

    /// Moves every point by `d`.
    pub fn translate(&mut self, d: Pt) {
        self.for_each_point_mut(|p| *p = *p + d);
    }

    /// Changes every point with `f`, in `rings` order, followed by any curve
    /// controls. An ellipse's box is squared up afterwards, so a map that
    /// turns it by quarter turns keeps it a box.
    pub fn for_each_point_mut(&mut self, mut f: impl FnMut(&mut Pt)) {
        match self {
            Geometry::Line { a, b } => {
                f(a);
                f(b);
            }
            Geometry::Polyline { pts } | Geometry::Points { pts } => pts.iter_mut().for_each(f),
            Geometry::CurvedPath { anchors, controls } => anchors.iter_mut().chain(controls.iter_mut().flatten()).for_each(f),
            Geometry::Polygon { pts, holes } => pts.iter_mut().chain(holes.iter_mut().flatten()).for_each(f),
            Geometry::CurvedPolygon { pts, controls, holes, hole_controls } => {
                let anchors = pts.iter_mut().chain(holes.iter_mut().flatten());
                let controls = controls.iter_mut().chain(hole_controls.iter_mut().flatten()).flatten();
                anchors.chain(controls).for_each(f);
            }
            Geometry::Ellipse { rect } => {
                f(&mut rect.min);
                f(&mut rect.max);
                *rect = Rect::from_corners(rect.min, rect.max);
            }
            Geometry::Ink { strokes } => strokes.iter_mut().flatten().for_each(f),
        }
    }

    fn curved_ring_mut(&mut self, ring: usize) -> Option<(&mut Vec<Pt>, &mut Vec<Option<Pt>>)> {
        let Geometry::CurvedPolygon { pts, controls, holes, hole_controls } = self else { return None };
        if ring == 0 { Some((pts, controls)) } else { Some((holes.get_mut(ring - 1)?, hole_controls.get_mut(ring - 1)?)) }
    }

    /// Puts `point` into ring `ring` at `index`, moving what follows along:
    /// how a point is added on an edge. On a curve, splits the controls at
    /// t = 0.5 and places the new anchor at `point`. Says whether it could.
    pub fn insert_vertex(&mut self, ring: usize, index: usize, point: Pt) -> bool {
        if let Geometry::CurvedPath { anchors, controls } = self {
            if ring != 0 || index > anchors.len() || anchors.len() < 2 || controls.len() != anchors.len() - 1 {
                return false;
            }
            match index {
                0 => controls.insert(0, None),
                i if i == anchors.len() => controls.push(None),
                i => {
                    if let Some(control) = controls[i - 1] {
                        let (left, _, right) = geom::quadratic_halves(anchors[i - 1], control, anchors[i]);
                        controls[i - 1] = Some(left);
                        controls.insert(i, Some(right));
                    } else {
                        controls.insert(i, None);
                    }
                }
            }
            anchors.insert(index, point);
            return true;
        }
        if let Some((pts, controls)) = self.curved_ring_mut(ring) {
            let n = pts.len();
            if index > n || n < 2 || controls.len() != n {
                return false;
            }
            let next = index % n;
            let prev = if next == 0 { n - 1 } else { next - 1 };
            let right = controls[prev].map(|control| {
                let (left, _, right) = geom::quadratic_halves(pts[prev], control, pts[next]);
                controls[prev] = Some(left);
                right
            });
            pts.insert(index, point);
            controls.insert(index, right);
            return true;
        }
        let pts = match self {
            Geometry::Polyline { pts } | Geometry::Points { pts } if ring == 0 => pts,
            Geometry::Polygon { pts, .. } if ring == 0 => pts,
            Geometry::Polygon { holes, .. } => match holes.get_mut(ring.wrapping_sub(1)) {
                Some(hole) => hole,
                None => return false,
            },
            Geometry::Ink { strokes } => match strokes.get_mut(ring) {
                Some(stroke) => stroke,
                None => return false,
            },
            // A line has two ends and no room for a third point; adding one
            // makes it a run, which is a different kind of measurement.
            _ => return false,
        };
        if index > pts.len() {
            return false;
        }
        pts.insert(index, point);
        true
    }

    /// Takes a point out of a ring, if the shape still has enough points
    /// afterwards: two for a run, three for a straight ring, one for count
    /// marks. A curved ring can keep two if they still enclose area. The new
    /// connection is straight; curves not incident to the removed anchor stay.
    pub fn remove_vertex(&mut self, ring: usize, index: usize) -> bool {
        if let Geometry::CurvedPath { anchors, controls } = self {
            if ring != 0 || index >= anchors.len() || anchors.len() <= 2 || controls.len() != anchors.len() - 1 {
                return false;
            }
            if index == 0 || index == controls.len() {
                controls.remove(index.min(controls.len() - 1));
            } else {
                controls.remove(index);
                controls[index - 1] = None;
            }
            anchors.remove(index);
            if controls.iter().all(Option::is_none) {
                *self = Geometry::Polyline { pts: std::mem::take(anchors) };
            }
            return true;
        }
        if let Some((pts, slots)) = self.curved_ring_mut(ring) {
            if index >= pts.len() || pts.len() <= 2 || slots.len() != pts.len() {
                return false;
            }
            if pts.len() == 3 {
                let (next, prev) = ((index + 1) % 3, (index + 2) % 3);
                let d = flatten_path(&[pts[next], pts[prev]], &[slots[next], None], true);
                if !geom::is_simple(&d) {
                    return false;
                }
            }
            pts.remove(index);
            slots.remove(index);
            let prev = if index == 0 { slots.len() - 1 } else { index - 1 };
            slots[prev] = None;
            if let Geometry::CurvedPolygon { pts, controls, holes, hole_controls } = self {
                if !controls.iter().chain(hole_controls.iter().flatten()).any(Option::is_some) {
                    *self = Geometry::Polygon { pts: std::mem::take(pts), holes: std::mem::take(holes) };
                }
            }
            return true;
        }
        let least = match (&self, ring) {
            (Geometry::Polygon { .. }, _) => 3,
            (Geometry::Points { .. }, _) => 1,
            _ => 2,
        };
        let pts = match self {
            Geometry::Polyline { pts } | Geometry::Points { pts } if ring == 0 => pts,
            Geometry::Polygon { pts, .. } if ring == 0 => pts,
            Geometry::Polygon { holes, .. } => match holes.get_mut(ring.wrapping_sub(1)) {
                Some(hole) => hole,
                None => return false,
            },
            Geometry::Ink { strokes } => match strokes.get_mut(ring) {
                Some(stroke) => stroke,
                None => return false,
            },
            _ => return false,
        };
        if index >= pts.len() || pts.len() <= least {
            return false;
        }
        pts.remove(index);
        true
    }

    /// Moves every point by `d`, which is how a whole measurement is moved.
    pub fn moved_by(&self, d: Pt) -> Geometry {
        let mut moved = self.clone();
        moved.translate(d);
        moved
    }

    /// A mutable handle to one vertex, addressed as `Hit` addresses it: ring
    /// 0 the outline, cutouts from 1 (or an ink stroke's number).
    pub fn vertex_mut(&mut self, ring: usize, index: usize) -> Option<&mut Pt> {
        match self {
            Geometry::Line { a, b } => match (ring, index) {
                (0, 0) => Some(a),
                (0, 1) => Some(b),
                _ => None,
            },
            Geometry::Polyline { pts } | Geometry::Points { pts } | Geometry::CurvedPath { anchors: pts, .. } => {
                (ring == 0).then(|| pts.get_mut(index)).flatten()
            }
            Geometry::Polygon { pts, holes } | Geometry::CurvedPolygon { pts, holes, .. } => match ring {
                0 => pts.get_mut(index),
                r => holes.get_mut(r - 1)?.get_mut(index),
            },
            Geometry::Ellipse { .. } => None,
            Geometry::Ink { strokes } => strokes.get_mut(ring)?.get_mut(index),
        }
    }

    pub fn vertex(&self, ring: usize, index: usize) -> Option<Pt> {
        match self {
            Geometry::Line { a, b } => match (ring, index) {
                (0, 0) => Some(*a),
                (0, 1) => Some(*b),
                _ => None,
            },
            Geometry::Polyline { pts } | Geometry::Points { pts } | Geometry::CurvedPath { anchors: pts, .. } => {
                (ring == 0).then(|| pts.get(index).copied()).flatten()
            }
            Geometry::Polygon { pts, holes } | Geometry::CurvedPolygon { pts, holes, .. } => match ring {
                0 => pts.get(index).copied(),
                r => holes.get(r - 1)?.get(index).copied(),
            },
            Geometry::Ellipse { .. } => None,
            Geometry::Ink { strokes } => strokes.get(ring)?.get(index).copied(),
        }
    }
}

/// A colour as 0..1 RGB, the form /C and /IC use.
pub type Rgb = [f32; 3];

/// How the inside of a shape is filled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FillPattern {
    /// The colour, flat.
    #[default]
    Solid,
    /// Parallel lines at 45 degrees: the usual take-off hatch.
    Diagonal,
    /// Diagonal lines both ways.
    Cross,
    Horizontal,
    Vertical,
    /// A grid of small dots.
    Dots,
}

impl FillPattern {
    pub const ALL: [FillPattern; 6] =
        [FillPattern::Solid, FillPattern::Diagonal, FillPattern::Cross, FillPattern::Horizontal, FillPattern::Vertical, FillPattern::Dots];

    pub fn label(self) -> &'static str {
        match self {
            FillPattern::Solid => "Solid",
            FillPattern::Diagonal => "Diagonal",
            FillPattern::Cross => "Cross",
            FillPattern::Horizontal => "Horizontal",
            FillPattern::Vertical => "Vertical",
            FillPattern::Dots => "Dots",
        }
    }

    /// Whether anything is drawn inside beyond the flat colour.
    pub fn is_ruled(self) -> bool {
        self != FillPattern::Solid
    }
}

/// What a stroke width is measured in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidthUnit {
    /// Points on the page: thicker as you zoom in, as printed.
    #[default]
    Points,
    /// Pixels on screen, the same at any zoom. Written to the file as points
    /// at 100% zoom.
    ScreenPixels,
}

/// Gradient in the geometry's unit bounds (bottom left origin). Colour and alpha
/// interpolate independently, including through fully transparent stops.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    pub radial: bool,
    pub angle: f32,
    pub centre: [f32; 2],
    pub stops: Vec<ColourStop>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColourStop {
    pub at: f32,
    pub colour: Rgb,
    pub opacity: f32,
}

impl Gradient {
    pub fn valid(&self) -> bool {
        let unit = |t: &f32| (0.0..=1.0).contains(t);
        self.angle.is_finite() && self.centre.iter().all(unit) && (2..=8).contains(&self.stops.len())
            && self.stops[0].at == 0.0 && self.stops.last().unwrap().at == 1.0
            && self.stops.windows(2).all(|pair| pair[0].at < pair[1].at)
            && self.stops.iter().all(|s| unit(&s.opacity) && s.colour.iter().all(unit))
    }

    /// Linear endpoints or the centre and outer radius of a radial shading.
    pub fn axis(&self) -> ([f32; 2], [f32; 2]) {
        if self.radial {
            let [x, y] = self.centre;
            return (self.centre, [x + x.max(1.0 - x).hypot(y.max(1.0 - y)), y]);
        }
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let half = (sin.abs() + cos.abs()) * 0.5;
        ([0.5 - cos * half, 0.5 - sin * half], [0.5 + cos * half, 0.5 + sin * half])
    }

    pub fn sample(&self, t: f32) -> ColourStop {
        let t = t.clamp(0.0, 1.0);
        let i = self.stops.partition_point(|s| s.at < t).clamp(1, self.stops.len() - 1);
        let (a, b) = (self.stops[i - 1], self.stops[i]);
        let f = (t - a.at) / (b.at - a.at);
        let mix = |x: f32, y: f32| x + f * (y - x);
        ColourStop { at: t, colour: std::array::from_fn(|i| mix(a.colour[i], b.colour[i])), opacity: mix(a.opacity, b.opacity) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Style {
    /// Explicit count artwork. Absent means the historical count appearance.
    #[serde(default)]
    pub count_marker: Option<crate::count::CountMarker>,
    pub stroke: Rgb,
    pub fill: Option<Rgb>,
    #[serde(default)]
    pub gradient: Option<Gradient>,
    /// 0..1, the line's own, as /CA.
    pub opacity: f32,
    /// 0..1, the inside's own, as /ca. Kept apart from the line's so a
    /// shape can be outlined solidly and filled faintly, which is how a
    /// measured area is usually wanted.
    #[serde(default = "one")]
    pub fill_opacity: f32,
    /// How the inside is ruled, over the fill.
    #[serde(default)]
    pub pattern: FillPattern,
    /// The ruling's own colour. `None` follows the line's, so a pattern set
    /// up before it had one keeps looking as it did.
    #[serde(default)]
    pub pattern_colour: Option<Rgb>,
    /// 0..1, the ruling's own.
    #[serde(default = "one")]
    pub pattern_opacity: f32,
    /// How far apart the ruling is, in points on the page: the cell the
    /// tiling pattern repeats.
    #[serde(default = "six")]
    pub pattern_size: f64,
    pub width: f64,
    pub width_unit: WidthUnit,
    /// Dash and gap lengths in PDF points. Empty for a solid line.
    pub dash: Vec<f64>,
    /// The label's font size in points.
    pub label_size: f64,
    /// The label's own colour. `None` follows the line's.
    #[serde(default)]
    pub label_colour: Option<Rgb>,
    #[serde(default)]
    pub label_font: LabelFont,
}

/// The face a quantity is written in. Only faces a PDF viewer has without the
/// file carrying one, and that the app has on screen, so what is drawn here is
/// what the file shows: anything else would need a font embedded in both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LabelFont {
    #[default]
    Sans,
    Mono,
}

impl LabelFont {
    pub const ALL: [LabelFont; 2] = [LabelFont::Sans, LabelFont::Mono];

    pub fn label(self) -> &'static str {
        match self {
            LabelFont::Sans => "Sans",
            LabelFont::Mono => "Mono",
        }
    }

    /// The PDF base font, one of the fourteen every viewer has.
    pub fn base_font(self) -> &'static str {
        match self {
            LabelFont::Sans => "Helvetica",
            LabelFont::Mono => "Courier",
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Style {
            count_marker: None,
            stroke: [0.86, 0.15, 0.15],
            fill: None,
            opacity: 1.0,
            fill_opacity: 1.0,
            gradient: None,
            pattern: FillPattern::default(),
            pattern_colour: None,
            pattern_opacity: 1.0,
            pattern_size: 6.0,
            width: 1.0,
            width_unit: WidthUnit::Points,
            dash: Vec::new(),
            label_size: 10.0,
            label_colour: None,
            label_font: LabelFont::default(),
        }
    }
}

/// A value in a markup's custom columns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MetaValue {
    Text(String),
    Number(f64),
    Bool(bool),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MarkupMeta {
    /// What the measurement is called, shown ahead of the description.
    pub name: String,
    pub label: String,
    /// /Subj.
    pub subject: String,
    /// /T.
    pub author: String,
    /// Milliseconds since 1970 UTC; /CreationDate.
    pub created_ms: Option<i64>,
    /// Milliseconds since 1970 UTC; /M.
    pub modified_ms: Option<i64>,
    pub status: Option<String>,
    /// A bill-of-quantities item code, `A-120`.
    pub item_code: Option<String>,
    /// Custom columns, by name.
    pub custom: BTreeMap<String, MetaValue>,
}

/// How steep the surface a measurement lies on is: `rise` over `run`, in any
/// one unit. Plan lengths and areas are divided by its cosine.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slope {
    pub rise: f64,
    pub run: f64,
}

impl Slope {
    pub fn from_degrees(degrees: f64) -> Slope {
        let radians = degrees.to_radians();
        Slope { rise: radians.sin(), run: radians.cos() }
    }

    pub fn degrees(self) -> f64 {
        self.rise.atan2(self.run).to_degrees()
    }

    /// What a plan length or area is multiplied by: 1/cos θ. `None` for a
    /// vertical or undefined slope, which has no finite factor.
    pub fn factor(self) -> Option<f64> {
        let factor = self.rise.hypot(self.run) / self.run.abs();
        (factor.is_finite() && self.run != 0.0).then_some(factor)
    }
}

/// A PDF value kept as it was, for keys read from a file that nothing here
/// models. Mirrors PDF's object types without depending on a PDF library.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RawValue {
    Null,
    Bool(bool),
    Integer(i64),
    Real(f64),
    Name(Vec<u8>),
    String(Vec<u8>),
    Array(Vec<RawValue>),
    Dictionary(BTreeMap<Vec<u8>, RawValue>),
    /// Object number and generation: only meaningful in the file it came
    /// from.
    Reference(u32, u16),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Extras {
    /// For volumes: metres below (or above) the area.
    pub depth_m: Option<f64>,
    pub slope: Option<Slope>,
    /// Legacy group metadata (/KPDF /Group); not a structural identity.
    pub group: Option<String>,
    /// Its place among the markups of its layer, larger in front. See
    /// `layers` and `zorder`; a real from older presets reads scaled.
    #[serde(default)]
    pub z: crate::zorder::ZOrder,
    /// The /NM a markup from another program came with, written back
    /// unchanged.
    pub foreign_nm: Option<String>,
    /// Read from a PDF without an /NM, so it cannot be refreshed by name.
    #[serde(skip)]
    pub missing_pdf_name: bool,
    /// Set on load when the geometry no longer matches the hash this app
    /// wrote: something else edited the markup.
    pub changed_externally: bool,
    /// Annotation keys read from the file that nothing here models, and
    /// unknown /KPDF keys from newer versions, preserved for writing back.
    pub raw: BTreeMap<Vec<u8>, RawValue>,
    /// Unknown keys found inside /KPDF, kept apart from the annotation's own.
    pub raw_kpdf: BTreeMap<Vec<u8>, RawValue>,
    /// What a clip draws. Not kept with tool presets: it is the drawing
    /// itself, not how anything looks.
    #[serde(skip)]
    pub clip: Option<ClipArt>,
    /// Resolved only on a publication snapshot; the editable source keeps its references.
    #[serde(skip)]
    pub embedded_frames: Option<Arc<crate::frames::Artwork>>,
    /// What a text box says, and how it's set.
    #[serde(default)]
    pub text: Option<crate::text::TextBox>,
}

/// The drawing a clip carries: a one-page PDF of it, `size` points across and
/// up, with the origin at its bottom left. Shared rather than copied, since a
/// markup is cloned for every undo step and a clip can run to megabytes.
///
/// `crop` is the part of the drawing that shows, `[left, bottom, right, top]`
/// in the drawing's own points: the whole of it unless it has been cropped.
/// A clip's four corners are the corners of that part, so everything that
/// picks, moves, turns or resizes a clip works on what is seen, and the rest
/// of the drawing is still carried, to be shown again.
#[derive(Clone)]
pub struct ClipArt {
    pub pdf: Arc<Vec<u8>>,
    pub size: [f64; 2],
    /// A fingerprint of the PDF, so what's drawn of it is kept once however
    /// many markups carry it, cropped or not.
    pub id: u64,
    pub crop: [f64; 4],
}

impl ClipArt {
    pub fn new(pdf: Vec<u8>, size: [f64; 2]) -> ClipArt {
        let id = twox_hash::XxHash3_64::oneshot(&pdf);
        ClipArt { pdf: Arc::new(pdf), size, id, crop: [0.0, 0.0, size[0], size[1]] }
    }

    /// The same drawing showing only `crop`, kept within the drawing and the
    /// right way round. One that would show nothing leaves it as it was.
    pub fn with_crop(mut self, crop: [f64; 4]) -> ClipArt {
        let [width, height] = self.size;
        let [left, right] = [crop[0].min(crop[2]).clamp(0.0, width), crop[0].max(crop[2]).clamp(0.0, width)];
        let [bottom, top] = [crop[1].min(crop[3]).clamp(0.0, height), crop[1].max(crop[3]).clamp(0.0, height)];
        if crop.iter().all(|side| side.is_finite()) && right > left && top > bottom {
            self.crop = [left, bottom, right, top];
        }
        self
    }

    /// How much of the drawing shows, across and up, in its own points.
    pub fn crop_size(&self) -> [f64; 2] {
        [self.crop[2] - self.crop[0], self.crop[3] - self.crop[1]]
    }

    pub fn is_cropped(&self) -> bool {
        self.crop != [0.0, 0.0, self.size[0], self.size[1]]
    }

    /// `other` taking this one's place in the same corners: cropped about its
    /// middle to the shape this one shows, so it fills them unstretched.
    pub fn replaced_by(&self, other: ClipArt) -> ClipArt {
        let [shown_width, shown_height] = self.crop_size();
        let [width, height] = other.size;
        if !(shown_width > 0.0 && shown_height > 0.0 && width > 0.0 && height > 0.0) {
            return other;
        }
        let fit = (width / shown_width).min(height / shown_height);
        let (w, h) = (shown_width * fit, shown_height * fit);
        let (left, bottom) = ((width - w) / 2.0, (height - h) / 2.0);
        other.with_crop([left, bottom, left + w, bottom + h])
    }

    /// The corners of what shows, placed with its bottom left at `origin` and
    /// the drawing's right and up running along `across` and `up`, unit
    /// vectors in user space: the bottom left first and on round
    /// anticlockwise, as a clip's geometry holds them.
    pub fn corners(&self, origin: Pt, across: Pt, up: Pt, scale: f64) -> Vec<Pt> {
        let [width, height] = self.crop_size().map(|side| side * scale);
        let right = origin + across * width;
        vec![origin, right, right + up * height, origin + up * height]
    }

    /// The matrix placing the whole drawing on its page so that what shows
    /// of it lands in a clip's `corners`, as PDF writes one: `[a b c d e f]`,
    /// taking the drawing's (x, y) to (a x + c y + e, b x + d y + f) in user
    /// space.
    pub fn placement(&self, corners: &[Pt]) -> Option<[f64; 6]> {
        let [origin, right, _, top] = corners else { return None };
        let [width, height] = self.crop_size();
        if !(width > 0.0 && height > 0.0) {
            return None;
        }
        let across = (*right - *origin) * (1.0 / width);
        let up = (*top - *origin) * (1.0 / height);
        let start = *origin - across * self.crop[0] - up * self.crop[1];
        Some([across.x, across.y, up.x, up.y, start.x, start.y])
    }

    /// The corners that `crop` of this drawing would have, the drawing
    /// staying where `corners` put it: nothing moves or stretches, more or
    /// less of it shows.
    pub fn corners_cropped_to(&self, corners: &[Pt], crop: [f64; 4]) -> Option<Vec<Pt>> {
        let [a, b, c, d, e, f] = self.placement(corners)?;
        let at = |x: f64, y: f64| Pt::new(a * x + c * y + e, b * x + d * y + f);
        let [left, bottom, right, top] = crop;
        Some(vec![at(left, bottom), at(right, bottom), at(right, top), at(left, top)])
    }
}

/// A clip's drawing and `corners` with one edge of what shows taken to the
/// page point `to`: `edge` 0 the drawing's left, 1 its bottom, 2 its right,
/// 3 its top, however the clip is turned. Inward hides, outward shows again,
/// as far as the drawing goes; the drawing and the other three edges stay
/// where they are. Never less than `least` page points showing. `None` if
/// the corners aren't a clip's four.
pub fn clip_cropped(art: &ClipArt, corners: &[Pt], edge: usize, to: Pt, least: f64) -> Option<(ClipArt, Vec<Pt>)> {
    let [a, b, c, d, e, f] = art.placement(corners)?;
    let det = a * d - b * c;
    if edge > 3 || !(det.abs() > 0.0) || !(to.x.is_finite() && to.y.is_finite()) {
        return None;
    }
    // The pointer in the drawing's own points.
    let (dx, dy) = (to.x - e, to.y - f);
    let (x, y) = ((d * dx - c * dy) / det, (a * dy - b * dx) / det);
    // `least` there: the drawing may be scaled differently each way.
    let (least_x, least_y) = (least / a.hypot(b), least / c.hypot(d));
    let [mut left, mut bottom, mut right, mut top] = art.crop;
    match edge {
        0 => left = x.clamp(0.0, (right - least_x).max(0.0)),
        1 => bottom = y.clamp(0.0, (top - least_y).max(0.0)),
        2 => right = x.clamp((left + least_x).min(art.size[0]), art.size[0]),
        _ => top = y.clamp((bottom + least_y).min(art.size[1]), art.size[1]),
    }
    let crop = [left, bottom, right, top];
    if !(right > left && top > bottom) {
        return None;
    }
    let cropped = art.corners_cropped_to(corners, crop)?;
    Some((ClipArt { crop, ..art.clone() }, cropped))
}

/// A clip's `corners` with corner `corner` taken to `to` and the one across
/// from it kept where it is: bigger or smaller, but the same shape and the
/// same way up, however the pointer strays. Never smaller than `least` points
/// along either side. `None` if the corners aren't a clip's four.
pub fn clip_resized(corners: &[Pt], corner: usize, to: Pt, least: f64) -> Option<Vec<Pt>> {
    let [origin, right, _, top] = corners else { return None };
    let (across, up) = (*right - *origin, *top - *origin);
    let (width, height) = (across.len(), up.len());
    if !(width > 0.0 && height > 0.0) || corner > 3 {
        return None;
    }
    let (across, up) = (across * (1.0 / width), up * (1.0 / height));
    // Each corner as a place on the drawing, 0 or 1 along and up it.
    let unit = |k: usize| match k {
        0 => (0.0, 0.0),
        1 => (1.0, 0.0),
        2 => (1.0, 1.0),
        _ => (0.0, 1.0),
    };
    let opposite = (corner + 2) % 4;
    let fixed = corners[opposite];
    let reach = to - fixed;
    let scale = (reach.dot(across).abs() / width).max(reach.dot(up).abs() / height).max(least / width.min(height));
    let (from_x, from_y) = unit(opposite);
    Some(
        (0..4)
            .map(|k| {
                let (x, y) = unit(k);
                fixed + across * (width * scale * (x - from_x)) + up * (height * scale * (y - from_y))
            })
            .collect(),
    )
}

impl PartialEq for ClipArt {
    fn eq(&self, other: &ClipArt) -> bool {
        self.id == other.id && self.size == other.size && self.crop == other.crop && self.pdf.len() == other.pdf.len()
    }
}

impl std::fmt::Debug for ClipArt {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "ClipArt({} x {} pt, {} bytes)", self.size[0], self.size[1], self.pdf.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slopes_as_factors_on_plan_measurements() {
        let s = Slope { rise: 3.0, run: 4.0 };
        assert!((s.factor().unwrap() - 1.25).abs() < 1e-12);
        assert!((Slope::from_degrees(60.0).factor().unwrap() - 2.0).abs() < 1e-12);
        assert!((Slope::from_degrees(30.0).degrees() - 30.0).abs() < 1e-12);
        assert_eq!(Slope { rise: 1.0, run: 0.0 }.factor(), None, "vertical");
        assert_eq!(Slope { rise: 0.0, run: 1.0 }.factor(), Some(1.0), "flat");
    }

    #[test]
    fn geometry_bounds_include_cutouts_and_translate_moves_everything() {
        let mut g = Geometry::Polygon {
            pts: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)],
            holes: vec![vec![Pt::new(-1.0, 2.0), Pt::new(3.0, 2.0), Pt::new(3.0, 11.0)]],
        };
        assert_eq!(g.bounds(), Some(Rect::from_corners(Pt::new(-1.0, 0.0), Pt::new(10.0, 11.0))));
        g.translate(Pt::new(1.0, 1.0));
        assert_eq!(g.vertex(1, 0), Some(Pt::new(0.0, 3.0)));
        *g.vertex_mut(0, 2).unwrap() = Pt::new(20.0, 20.0);
        assert_eq!(g.first_point(), Some(Pt::new(1.0, 1.0)));
        assert_eq!(g.bounds().unwrap().max, Pt::new(20.0, 20.0));
    }

    #[test]
    fn points_are_added_on_an_edge_and_taken_out_again() {
        let mut area = Geometry::Polygon {
            pts: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)],
            holes: vec![vec![Pt::new(2.0, 2.0), Pt::new(4.0, 2.0), Pt::new(4.0, 4.0)]],
        };
        assert!(area.insert_vertex(0, 1, Pt::new(5.0, -1.0)));
        assert_eq!(area.vertex(0, 1), Some(Pt::new(5.0, -1.0)));
        assert!(area.insert_vertex(1, 3, Pt::new(2.0, 4.0)), "into a cutout");
        assert!(!area.insert_vertex(2, 0, Pt::new(0.0, 0.0)), "no third ring");

        assert!(area.remove_vertex(0, 1));
        assert_eq!(area.vertex(0, 1), Some(Pt::new(10.0, 0.0)));
        // An area keeps three points, a cutout too.
        assert!(!area.remove_vertex(0, 0) && !area.remove_vertex(0, 1) || area.rings()[0].len() == 3);
        let mut three = Geometry::Polygon { pts: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)], holes: vec![] };
        assert!(!three.remove_vertex(0, 0), "an area can't go below three points");
    }

    #[test]
    fn a_run_keeps_two_points_and_a_line_takes_none() {
        let mut run = Geometry::Polyline { pts: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(20.0, 0.0)] };
        assert!(run.remove_vertex(0, 1));
        assert!(!run.remove_vertex(0, 0), "a run can't go below two");
        let mut line = Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(10.0, 0.0) };
        assert!(!line.insert_vertex(0, 1, Pt::new(5.0, 5.0)) && !line.remove_vertex(0, 0));
    }

    #[test]
    fn moving_a_shape_moves_its_cutouts_with_it() {
        let area = Geometry::Polygon {
            pts: vec![Pt::new(0.0, 0.0), Pt::new(10.0, 0.0), Pt::new(10.0, 10.0)],
            holes: vec![vec![Pt::new(2.0, 2.0), Pt::new(4.0, 2.0), Pt::new(4.0, 4.0)]],
        };
        let moved = area.moved_by(Pt::new(100.0, -5.0));
        assert_eq!(moved.vertex(0, 0), Some(Pt::new(100.0, -5.0)));
        assert_eq!(moved.vertex(1, 0), Some(Pt::new(102.0, -3.0)));
        assert_eq!(moved.bounds().unwrap().width(), area.bounds().unwrap().width(), "the same shape, elsewhere");
    }

    #[test]
    fn a_clip_is_placed_by_its_corners_and_resized_keeping_its_shape() {
        let art = ClipArt::new(b"drawing".to_vec(), [100.0, 50.0]);
        // Placed on a page turned a quarter: the drawing's right runs up the
        // page, its top to the left.
        let corners = art.corners(Pt::new(300.0, 100.0), Pt::new(0.0, 1.0), Pt::new(-1.0, 0.0), 1.0);
        assert_eq!(corners, vec![Pt::new(300.0, 100.0), Pt::new(300.0, 200.0), Pt::new(250.0, 200.0), Pt::new(250.0, 100.0)]);
        let [a, b, c, d, e, f] = art.placement(&corners).unwrap();
        let at = |x: f64, y: f64| Pt::new(a * x + c * y + e, b * x + d * y + f);
        assert_eq!(at(100.0, 50.0), corners[2], "the drawing's top right lands on its corner");

        // The top right dragged out to double the size, the bottom left staying.
        let bigger = clip_resized(&corners, 2, Pt::new(200.0, 300.0), 1.0).unwrap();
        assert_eq!(bigger[0], corners[0]);
        assert_eq!(bigger[2], Pt::new(200.0, 300.0), "twice as big, the same shape");
        // Off the diagonal, the side pulled furthest sets the size.
        let pulled = clip_resized(&corners, 2, Pt::new(250.0, 400.0), 1.0).unwrap();
        assert_eq!(pulled[2], Pt::new(150.0, 400.0));
        // Dragged right across to the other side, it shrinks to the least
        // rather than turning inside out.
        let least = clip_resized(&corners, 2, Pt::new(300.0, 100.0), 5.0).unwrap();
        assert!((least[1].dist(least[0]) - 10.0).abs() < 1e-9 && (least[3].dist(least[0]) - 5.0).abs() < 1e-9);
        assert_eq!(least[2].x < least[0].x, corners[2].x < corners[0].x, "still the same way round");
    }

    #[test]
    fn cropping_a_turned_clip_moves_one_edge_and_shows_it_again() {
        let art = ClipArt::new(b"drawing".to_vec(), [100.0, 50.0]);
        // Twice the size, on a page turned a quarter.
        let corners = art.corners(Pt::new(300.0, 100.0), Pt::new(0.0, 1.0), Pt::new(-1.0, 0.0), 2.0);
        let whole = art.placement(&corners).unwrap();
        let near = |a: Pt, b: Pt| a.dist(b) < 1e-9;

        // The drawing's left edge taken a quarter of the way in: 25 of its
        // points, 50 on the page, along the way its right runs.
        let (cropped, shown) = clip_cropped(&art, &corners, 0, Pt::new(260.0, 150.0), 1.0).unwrap();
        assert_eq!(cropped.crop, [25.0, 0.0, 100.0, 50.0]);
        assert!(near(shown[0], Pt::new(300.0, 150.0)) && near(shown[3], Pt::new(200.0, 150.0)), "{shown:?}");
        assert!(near(shown[1], corners[1]) && near(shown[2], corners[2]), "the other side stays");
        let placed = cropped.placement(&shown).unwrap();
        assert!(placed.iter().zip(whole).all(|(a, b)| (a - b).abs() < 1e-9), "the drawing itself hasn't moved or stretched");
        assert_ne!(cropped, art, "a crop is a change");
        assert_eq!(cropped.id, art.id, "of the same drawing");

        // Back out past the drawing's edge shows all of it again, and no more.
        let (back, shown) = clip_cropped(&cropped, &shown, 0, Pt::new(260.0, -500.0), 1.0).unwrap();
        assert!(!back.is_cropped() && shown.iter().zip(&corners).all(|(a, b)| near(*a, *b)));

        // The top can't cross the bottom: at least `least` page points show.
        let (thin, shown) = clip_cropped(&art, &corners, 3, Pt::new(900.0, 100.0), 4.0).unwrap();
        assert!((thin.crop[3] - 2.0).abs() < 1e-9 && (shown[3].dist(shown[0]) - 4.0).abs() < 1e-9);

        // Another drawing put in its place fills the same corners unstretched.
        let swapped = cropped.replaced_by(ClipArt::new(b"other".to_vec(), [300.0, 300.0]));
        assert_eq!(swapped.crop, [0.0, 50.0, 300.0, 250.0]);
        assert!(swapped.placement(&shown).is_some());
    }

    #[test]
    fn counts_and_angles_need_no_scale() {
        assert!(!MarkupKind::Count.needs_scale());
        assert!(!MarkupKind::Angle.needs_scale());
        assert!(MarkupKind::Area.needs_scale());
        assert!(!MarkupKind::Pen.is_measurement());
    }
}

/// Serde's default for an opacity read from a file written before it existed.
fn one() -> f32 {
    1.0
}

/// Serde's default for a pattern cell read from a file written before it was
/// a setting: the size it was fixed at.
fn six() -> f64 {
    6.0
}
