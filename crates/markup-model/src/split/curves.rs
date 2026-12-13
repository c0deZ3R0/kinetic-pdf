//! Split quadratic boundaries without storing a tessellation as editable geometry.
//! PATH: crates/markup-model/src/split/curves.rs
//! CONSUMED BY: the open-cutter dispatcher in split.rs.

use super::{cut_polygon, geom, on_unit, same_pos, transverse, Geometry, MarkupKind, Path, Pt, Rect, GRID, PARAM_EPS};

#[derive(Clone, Copy)]
struct Edge { a: Pt, c: Option<Pt>, b: Pt }

impl Edge {
    fn point(self, t: f64) -> Pt {
        if t == 0.0 { self.a } else if t == 1.0 { self.b } else {
            self.c.map_or_else(|| self.a + (self.b - self.a) * t, |c| geom::quadratic_point(self.a, c, self.b, t))
        }
    }

    fn tangent(self, t: f64) -> Pt {
        self.c.map_or(self.b - self.a, |c| (c - self.a) * (1.0 - t) + (self.b - c) * t)
    }

    // Restrict the quadratic to [lo, hi] using its endpoint derivative.
    fn section(self, lo: f64, hi: f64) -> Edge {
        if lo == 0.0 && hi == 1.0 { return self; }
        let a = self.point(lo);
        Edge { a, b: self.point(hi), c: self.c.map(|_| a + self.tangent(lo) * (hi - lo)) }
    }

    fn intersections(self, cutter: &Path, mut emit: impl FnMut(f64, f64)) {
        let bounds = self.c.map_or_else(|| Rect::from_corners(self.a, self.b), |c| geom::quadratic_bounds(self.a, c, self.b));
        for j in 0..cutter.edge_count() {
            let (p, q) = cutter.edge(j);
            if !bounds.intersects(&Rect::from_corners(p, q)) { continue; }
            let d = q - p;
            // Signed distances (up to a common scale) to the cutter's supporting line.
            let (x, z) = ((self.a - p).cross(d), (self.b - p).cross(d));
            let (a, b) = self.c.map_or((0.0, z - x), |c| {
                let y = (c - p).cross(d);
                ((z - y) - (y - x), 2.0 * (y - x))
            });
            for t in roots(a, b, x).into_iter().flatten().filter(|&t| on_unit(t)) {
                let t = if t <= PARAM_EPS { 0.0 } else if t >= 1.0 - PARAM_EPS { 1.0 } else { t };
                let u = (self.point(t) - p).dot(d) / d.dot(d);
                if on_unit(u) { emit(t, cutter.pos(j, u)); }
            }
        }
    }
}

fn roots(a: f64, b: f64, c: f64) -> [Option<f64>; 2] {
    let scale = a.abs().max(b.abs()).max(c.abs());
    if !scale.is_finite() || scale == 0.0 { return [None, None]; }
    let (a, b, c) = (a / scale, b / scale, c / scale);
    if a.abs() <= 8.0 * f64::EPSILON { return [(b != 0.0).then(|| -c / b), None]; }
    let disc = b.mul_add(b, -4.0 * a * c);
    let roundoff = 8.0 * f64::EPSILON * (b * b + (4.0 * a * c).abs());
    if disc < -roundoff { return [None, None]; }
    if disc <= roundoff { return [Some(-0.5 * b / a), None]; }
    let q = -0.5 * (b + disc.sqrt().copysign(b));
    [Some(q / a), Some(c / q)]
}

fn edges(pts: &[Pt], controls: &[Option<Pt>], closed: bool) -> Result<Vec<Edge>, ()> {
    let count = if closed { pts.len() } else { pts.len().saturating_sub(1) };
    if controls.len() != count || count == 0 { return Err(()); }
    Ok((0..count).map(|i| Edge { a: pts[i], c: controls[i], b: pts[(i + 1) % pts.len()] }).collect())
}

fn sort_unique(v: &mut Vec<f64>) {
    v.sort_unstable_by(f64::total_cmp);
    v.dedup_by(|a, b| same_pos(*a, *b));
}

fn end_ray(edge: Edge, end: bool) -> Pt {
    let d = if end { edge.tangent(1.0) * -1.0 } else { edge.tangent(0.0) };
    if d.len() != 0.0 { d } else if end { edge.a - edge.b } else { edge.b - edge.a }
}

pub(super) fn path(kind: MarkupKind, pts: &[Pt], controls: &[Option<Pt>], cutter: &Path) -> Result<Vec<Geometry>, ()> {
    let edges = edges(pts, controls, false)?;
    let mut cuts = Vec::new();
    for (i, &edge) in edges.iter().enumerate() {
        edge.intersections(cutter, |t, u| {
            let rays = if t == 0.0 || t == 1.0 {
                let k = i + usize::from(t == 1.0);
                if k == 0 || k == edges.len() { return; }
                [end_ray(edges[k - 1], true), end_ray(edges[k], false)]
            } else {
                let d = edge.tangent(t);
                if d.len() == 0.0 { return; }
                [d * -1.0, d]
            };
            if transverse(Some(rays), cutter.rays(u)) { cuts.push(i as f64 + t); }
        });
    }
    if cuts.is_empty() { return Ok(Vec::new()); }
    cuts.extend([0.0, edges.len() as f64]);
    sort_unique(&mut cuts);
    Ok(cuts.windows(2).map(|w| {
        let (mut anchors, mut controls) = (Vec::new(), Vec::new());
        for i in w[0] as usize..w[1].ceil() as usize {
            let e = edges[i].section((w[0] - i as f64).max(0.0), (w[1] - i as f64).min(1.0));
            if anchors.is_empty() { anchors.push(e.a); }
            anchors.push(e.b);
            controls.push(e.c);
        }
        if controls.iter().any(Option::is_some) { Geometry::CurvedPath { anchors, controls } }
        else if kind == MarkupKind::Pen { Geometry::Ink { strokes: vec![anchors] } }
        else if anchors.len() == 2 && kind != MarkupKind::Polylength { Geometry::Line { a: anchors[0], b: anchors[1] } }
        else { Geometry::Polyline { pts: anchors } }
    }).collect())
}

// The existing polygon slicer determines connectivity, not curve controls. Node
// each curve at its analytic contacts *before* sampling. Keep the sampled chain
// as provenance: accept an output only if every chain can be restored exactly
// once, in either traversal direction (including holes that become notches).
struct Arc { samples: Vec<Pt>, control: Pt, used: bool }

fn proxy(pts: &[Pt], slots: &[Option<Pt>], cutter: &Path, arcs: &mut Vec<Arc>) -> Result<Vec<Pt>, ()> {
    let mut ring = Vec::new();
    for edge in edges(pts, slots, true)? {
        let mut nodes = vec![0.0, 1.0];
        // An off-centre control can vary the speed along a straight edge.
        // The overlay removes collinear samples, so track only the endpoints
        // of each section, but still split the control at the true parameter.
        // A control beyond an endpoint doubles back and is not a simple chord.
        let straight = edge.c.is_some_and(|c| {
            let (u, v) = (c - edge.a, edge.b - c);
            u.dot(v) >= 0.0 && u.cross(v).abs() <= 8.0 * f64::EPSILON * u.len() * v.len()
        });
        if edge.c.is_some() { edge.intersections(cutter, |t, _| nodes.push(t)); }
        sort_unique(&mut nodes);
        for w in nodes.windows(2) {
            let e = edge.section(w[0], w[1]);
            if let Some(c) = e.c {
                let mut samples = vec![e.a];
                if straight {
                    samples.push(e.b);
                } else {
                    geom::flatten_quadratic(e.a, c, e.b, geom::PATH_FLATNESS, &mut samples);
                    // Even a shallow bow between two roots must not look like an overlap.
                    if samples.len() == 2 { samples.insert(1, e.point(0.5)); }
                }
                ring.extend_from_slice(&samples[..samples.len()-1]);
                arcs.push(Arc { samples, control: c, used: false });
            } else { ring.push(e.a); }
        }
    }
    Ok(ring)
}

type Ring = (Vec<Pt>, Vec<Option<Pt>>);

fn restore(ring: &[Pt], arcs: &mut [Arc]) -> Result<Ring, ()> {
    let near = |a: Pt, b: Pt| a.dist(b) <= 3.0 / GRID;
    let n = ring.len();
    // Start outside the interior of a sampled chain, so a chain across the
    // overlay's arbitrary first vertex is consumed in one go.
    let start = ring.iter().position(|&p| arcs.iter().any(|a| near(p, a.samples[0]) || near(p, *a.samples.last().unwrap()))).unwrap_or(0);
    let (mut pts, mut controls) = (Vec::new(), Vec::new());
    let mut offset = 0;
    let mut previous_end = None;
    while offset < n {
        let at = |i| ring[(start + offset + i) % n];
        let mut point = at(0);
        let mut control = None;
        let mut step = 1;
        let mut next_end = None;
        for arc in arcs.iter_mut().filter(|a| !a.used) {
            let last = arc.samples.len() - 1;
            if offset + last > n { continue; }
            let forward = near(point, arc.samples[0]);
            if !forward && !near(point, arc.samples[last]) { continue; }
            let sample = |k| arc.samples[if forward { k } else { last - k }];
            if !(1..=last).all(|k| near(at(k), sample(k))) { continue; }
            point = sample(0);
            next_end = Some(sample(last));
            control = Some(arc.control);
            arc.used = true;
            step = last;
            break;
        }
        if let Some(end) = previous_end {
            if control.is_some() && !near(point, end) { return Err(()); }
            point = end;
        }
        pts.push(point);
        controls.push(control);
        previous_end = next_end;
        offset += step;
    }
    if let Some(end) = previous_end { pts[0] = end; }
    Ok((pts, controls))
}

/// Reject a reconstruction if the measurement model wouldn't accept its rings.
/// Its sampling can differ slightly from the explicitly noded overlay input.
fn checked_region(pts: Vec<Pt>, slots: Vec<Option<Pt>>, holes: Vec<Vec<Pt>>, hole_slots: Vec<Vec<Option<Pt>>>) -> Result<Geometry, ()> {
    let geometry = Geometry::polygon_with_controls(pts, slots, holes, hole_slots);
    let (outline, holes) = geometry.flattened_polygon().ok_or(())?;
    super::valid_rings(&outline, &holes).map_err(|_| ())?;
    Ok(geometry)
}

pub(super) fn region(pts: &[Pt], controls: &[Option<Pt>], holes: &[Vec<Pt>], hole_controls: &[Vec<Option<Pt>>], cutter: &Path) -> Result<Vec<Geometry>, ()> {
    if hole_controls.len() != holes.len() { return Err(()); }
    let mut arcs = Vec::new();
    let outer = proxy(pts, controls, cutter, &mut arcs)?;
    let holes: Vec<_> = holes.iter().zip(hole_controls).map(|(h, c)| proxy(h, c, cutter, &mut arcs)).collect::<Result<_, _>>()?;
    let polygons = cut_polygon(&outer, &holes, cutter)?;
    if polygons.is_empty() { return Ok(Vec::new()); }
    let mut pieces = Vec::new();
    for polygon in polygons {
        let Geometry::Polygon { pts, holes } = polygon else { return Err(()) };
        let (pts, slots) = restore(&pts, &mut arcs)?;
        let (holes, hole_slots): (Vec<_>, Vec<_>) = holes.iter().map(|h| restore(h, &mut arcs)).collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        pieces.push(checked_region(pts, slots, holes, hole_slots)?);
    }
    if arcs.iter().all(|arc| arc.used) { Ok(pieces) } else { Err(()) }
}
