//! Smart guides for Ctrl-dragging a selection in displayed page coordinates.
//!
//! PATH: src/app/align/guides.rs
//! CONSUMED BY: app/drag.rs before the ordinary merged selection move.

use super::*;

const REACH: f32 = 8.0;
const INK: Color32 = Color32::from_rgb(219, 48, 144);

/// Built only on the first Ctrl frame. Dropping the drag drops its snapshot.
pub(in crate::app) struct Guides {
    paper: Rect,
    clip: Rect,
    geometry: PageGeometry,
    relative: Rect,
    targets: Vec<Rect>,
}

pub(in crate::app) fn snap_move(app: &mut App, painter: &egui::Painter, sheet: usize, from: (f32, f32), pos: Pos2) -> Option<Pos2> {
    let paper = *app.page_rects.get(&sheet)?;
    let geometry = app.doc.as_ref()?.sheet_geometry(sheet)?;
    let clip = paper.intersect(painter.clip_rect());
    let Drag::MovePicked { guides, .. } = app.drag.as_ref()? else { return None };
    if guides.as_ref().is_none_or(|g| g.paper != paper || g.clip != clip || g.geometry != geometry) {
        let snapshot = collect(app, sheet, from, paper, clip, geometry)?;
        let Drag::MovePicked { guides, .. } = app.drag.as_mut()? else { return None };
        *guides = Some(Box::new(snapshot));
    }
    let Drag::MovePicked { guides: Some(g), .. } = app.drag.as_ref()? else { return None };
    let raw = g.relative.translate(pos.to_vec2());
    let (offset, lines) = solve(raw, &g.targets, paper);
    let painter = painter.with_clip_rect(clip);
    for line in lines { line.paint(&painter); }
    Some(pos + offset)
}

fn collect(app: &App, sheet: usize, from: (f32, f32), paper: Rect, clip: Rect, geometry: PageGeometry) -> Option<Guides> {
    let doc = app.doc.as_ref()?;
    let page = doc.sheet_page(sheet)?;
    let screen = |p: Pt| {
        let (x, y) = geometry.to_view(p.x as f32, p.y as f32);
        paper.min + vec2(x * paper.width(), y * paper.height())
    };
    let rect = |b: Bounds| Rect::from_two_pos(screen(b.min), screen(b.max));
    let mut measures = HashSet::new();
    let mut drawings = HashSet::new();
    for row in app.picked_rows() {
        match row {
            RowId::Measure(id) => { measures.insert(id); }
            RowId::Drawing(uid) => { drawings.insert(uid); }
            RowId::Note(_) => {}
        }
    }
    let mut moving = Rect::NOTHING;
    let mut targets = Vec::new();
    let mut groups = HashMap::new();
    let session = &doc.session;
    for (m, _) in session.measures().iter() {
        if m.page as usize != page || !session.layers().is_visible(m.layer) { continue; }
        let Some(b) = markup_bounds(session, m).map(rect).filter(|r| r.is_finite()) else { continue };
        if measures.contains(&m.id) {
            moving = moving.union(b);
        } else if let Some(id) = m.group_id {
            let group = groups.entry(id).or_insert(Rect::NOTHING);
            *group = group.union(b);
        } else {
            targets.push(b);
        }
    }
    targets.extend(groups.into_values());
    for e in session.markups().iter().filter(|e| e.markup.page == page) {
        let b = drawing_bounds(&e.markup).map(rect).unwrap_or_else(|| to_screen(paper, &geometry, &e.markup.bounds));
        if !b.is_finite() { continue; }
        if drawings.contains(&e.uid) && e.markup.key.is_none() { moving = moving.union(b); }
        else { targets.push(b); }
    }
    if !moving.is_finite() { return None; }
    targets.retain(|r| clip.intersects(*r));
    // Store the grab point relative to the unsnapped bounds. The previous
    // applied snap must never leak into the next pointer calculation.
    let relative = moving.translate(-app.screen_point(sheet, from)?.to_vec2());
    Some(Guides { paper, clip, geometry, relative, targets })
}

#[derive(Clone, Copy)]
struct Guide { axis: usize, at: f32, start: f32, end: f32, gap: bool }

impl Guide {
    fn paint(self, painter: &egui::Painter) {
        let point = |v| if self.axis == 0 { pos2(self.at, v) } else { pos2(v, self.at) };
        let stroke = Stroke::new(1.25, INK);
        let (a, b) = (point(self.start), point(self.end));
        painter.line_segment([a, b], stroke);
        for p in [a, b] {
            if self.gap {
                let mut tick = Vec2::ZERO;
                tick[self.axis] = 4.0;
                painter.line_segment([p - tick, p + tick], stroke);
            } else {
                for slope in [-1., 1.] {
                    let d = vec2(3., 3. * slope);
                    painter.line_segment([p - d, p + d], stroke);
                }
            }
        }
    }
}

fn anchors(r: Rect, axis: usize) -> [f32; 3] { [r.min[axis], r.center()[axis], r.max[axis]] }

/// Compare the two nearest neighbours on either side in the same row/column.
/// This covers inserting between two objects and continuing a regular run
/// without enumerating all pairs on a dense page.
fn gaps(r: Rect, targets: &[Rect], axis: usize, mut offer: impl FnMut(f32, [Rect; 3])) {
    let cross = 1 - axis;
    let mut near = [[None::<Rect>; 2]; 2];
    for &t in targets {
        if r.max[cross] < t.min[cross] || r.min[cross] > t.max[cross] { continue; }
        let before = t.max[axis] <= r.min[axis];
        if !before && t.min[axis] < r.max[axis] { continue; }
        let distance = |b: Rect| if before { r.min[axis] - b.max[axis] } else { b.min[axis] - r.max[axis] };
        let pair = &mut near[usize::from(!before)];
        if pair[0].is_none_or(|b| distance(t) < distance(b)) {
            pair[1] = pair[0];
            pair[0] = Some(t);
        } else if pair[1].is_none_or(|b| distance(t) < distance(b)) { pair[1] = Some(t); }
    }
    let [[left, prev], [right, next]] = near;
    let gap = |a: Rect, b: Rect| b.min[axis] - a.max[axis];
    if let (Some(a), Some(b)) = (left, right) { offer((gap(r, b) - gap(a, r)) / 2., [a, r, b]); }
    if let (Some(a), Some(b)) = (prev, left) {
        if gap(a, b) > 0. { offer(gap(a, b) - gap(b, r), [a, b, r]); }
    }
    if let (Some(a), Some(b)) = (right, next) {
        if gap(a, b) > 0. { offer(gap(r, a) - gap(a, b), [r, a, b]); }
    }
}

fn solve(raw: Rect, targets: &[Rect], paper: Rect) -> (Vec2, Vec<Guide>) {
    let mut offset = Vec2::ZERO;
    let references = || targets.iter().copied().chain([paper]);
    for axis in 0..2 {
        let mut best = REACH + 1.;
        let mut offer = |d: f32| {
            if d.abs() <= REACH && (d.abs(), d) < (best.abs(), best) { best = d; }
        };
        for target in references() {
            for a in anchors(raw, axis) {
                for b in anchors(target, axis) { offer(b - a); }
            }
        }
        gaps(raw, targets, axis, |d, _| offer(d));
        if best.abs() <= REACH { offset[axis] = best; }
    }
    // Draw all coincident extents at the final location, not at the cursor.
    let r = raw.translate(offset);
    let mut guides = Vec::new();
    for axis in 0..2 {
        let cross = 1 - axis;
        for at in anchors(r, axis) {
            let mut span = r;
            let mut matched = false;
            for t in references() {
                if anchors(t, axis).iter().any(|v| (v - at).abs() < 0.01) {
                    span = span.union(t);
                    matched = true;
                }
            }
            if matched && !guides.iter().any(|g: &Guide| g.axis == axis && !g.gap && g.at == at) {
                guides.push(Guide { axis, at, start: span.min[cross], end: span.max[cross], gap: false });
            }
        }
        gaps(r, targets, axis, |d, row| {
            if d.abs() >= 0.01 { return; }
            for pair in row.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let at = (a.min[cross].max(b.min[cross]) + a.max[cross].min(b.max[cross])) * 0.5;
                guides.push(Guide { axis: cross, at, start: a.max[axis], end: b.min[axis], gap: true });
            }
        });
    }
    (offset, guides)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAPER: Rect = Rect::from_min_max(pos2(0., 0.), pos2(800., 900.));
    fn tile(x: f32, y: f32) -> Rect { Rect::from_min_size(pos2(x, y), vec2(40., 40.)) }

    #[test]
    #[ignore = "manual release benchmark for dense Ctrl drags"]
    fn dense_guide_timing() {
        let targets: Vec<_> = (0..10_000).map(|i| tile((i % 100) as f32 * 7., (i / 100) as f32 * 8.)).collect();
        let mut times = Vec::new();
        for i in 0..500 {
            let now = std::time::Instant::now();
            std::hint::black_box(solve(tile(i as f32, i as f32 * 1.3), &targets, PAPER));
            times.push(now.elapsed());
        }
        times.sort();
        eprintln!("10k cached guide targets: median {:?}, p95 {:?}", times[250], times[475]);
    }

    #[test]
    fn independent_edges_centres_and_threshold() {
        let targets = [tile(100., 240.), tile(60., 100.)];
        let (delta, lines) = solve(tile(143., 128.), &targets, PAPER);
        assert_eq!(delta, vec2(-3., -8.));
        assert!(lines.iter().any(|g| g.axis == 0 && g.at == 140.));
        assert!(lines.iter().any(|g| g.axis == 1 && g.at == 120.));
        assert_eq!(solve(tile(149., 129.), &targets, PAPER).0, Vec2::ZERO);
        assert_eq!(solve(tile(385., 428.), &[], PAPER).0, vec2(-5., 2.));
    }

    #[test]
    fn equal_spacing_between_and_beyond_neighbours_on_both_axes() {
        for (raw, targets, expected) in [
            (tile(174., 90.), [tile(100., 90.), tile(240., 90.)], vec2(-4., 0.)),
            (tile(90., 234.), [tile(90., 100.), tile(90., 170.)], vec2(0., 6.)),
            (tile(104., 90.), [tile(170., 90.), tile(240., 90.)], vec2(-4., 0.)),
        ] {
            let (delta, guides) = solve(raw, &targets, PAPER);
            assert_eq!(delta, expected);
            assert_eq!(guides.iter().filter(|g| g.gap && g.end - g.start == 30.).count(), 2);
        }
    }
}
