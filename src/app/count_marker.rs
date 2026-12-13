//! Count marker painter for tools and pages.
//!
//! Caches bounded meshes in local PDF points and maps their vertices through
//! the caller's sheet transform. Applies optional fill and stroke colours to
//! ordered batches of visible centres. Draft tools cache their compiled paths.
//!
//! PATH: src/app/count_marker.rs
//! CONSUMED BY: measurement painter and tool/placement previews.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use eframe::egui::{self, Color32, Pos2, Rect, Shape};
use markup_model::count::{CompiledCountMarker, CountFillRole, CountMarker, CountMesh, CountPaint, CountSymbol, MAX_SVG_BYTES};
use markup_model::Pt;

thread_local! {
    static MESHES: RefCell<VecDeque<(CompiledCountMarker, f64, Option<Rc<CountMesh>>)>> = const { RefCell::new(VecDeque::new()) };
    // Document markups already cache their compiled paths in the store. Draft
    // tools have no store entry; cache misses (including invalid SVG) here.
    static TOOL_PATHS: RefCell<VecDeque<(CountMarker, Option<Rc<CompiledCountMarker>>)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn tool_paths(marker: &CountMarker) -> Option<Rc<CompiledCountMarker>> {
    if matches!(&marker.symbol, CountSymbol::Svg { svg } if svg.len() > MAX_SVG_BYTES) { return None; }
    TOOL_PATHS.with_borrow_mut(|cache| {
        if let Some(i) = cache.iter().position(|(key, _)| key == marker) {
            let entry = cache.remove(i).unwrap();
            let paths = entry.1.clone();
            cache.push_front(entry);
            return paths;
        }
        let paths = marker.compile().ok().map(Rc::new);
        cache.push_front((marker.clone(), paths.clone()));
        // More than a full visible tool list, so scrolling doesn't turn the
        // paint loop into an SVG parse loop.
        cache.truncate(128);
        paths
    })
}

fn local_mesh(marker: &CompiledCountMarker, width: f64) -> Option<Rc<CountMesh>> {
    MESHES.with_borrow_mut(|cache| {
        if let Some(i) = cache.iter().position(|(key, w, _)| *w == width && key == marker) {
            let entry = cache.remove(i).unwrap();
            let mesh = entry.2.clone();
            cache.push_front(entry);
            return mesh;
        }
        let mesh = marker.tessellate(width).map(Rc::new);
        cache.push_front((marker.clone(), width, mesh.clone()));
        cache.truncate(12);
        mesh
    })
}

/// Where the mark paints, in displayed coordinates, including stroke.
pub(super) fn screen_bounds(marker: &CompiledCountMarker, centre: Pt, width: f64, at: &impl Fn(Pt) -> Pos2) -> Rect {
    let b = marker.bounds_at(centre, width);
    Rect::from_two_pos(at(b.min), at(b.max))
}

/// False means this artwork exceeded the tessellation budget. Nothing was
/// painted in that case, so callers can show the legacy symbol instead.
pub(super) fn paint(painter: &egui::Painter, centres: &[Pt], marker: &CompiledCountMarker, width: f64, stroke: Color32, fill: Option<Color32>, at: &impl Fn(Pt) -> Pos2) -> bool {
    let b = marker.bounds(width);
    let mut visible = centres.iter().copied().filter(|&centre| {
        painter.clip_rect().intersects(Rect::from_two_pos(at(b.min + centre), at(b.max + centre)))
    }).peekable();
    if visible.peek().is_none() { return true; }
    let Some(mesh) = local_mesh(marker, width) else { return false };
    let mut colours = vec![Color32::TRANSPARENT; mesh.vertices.len()];
    let mut indices = Vec::with_capacity(mesh.indices.len());
    // Each batch owns its vertices. Keep the PDF's path-by-path paint order
    // even when some optional fills are skipped.
    for batch in &mesh.batches {
        let colour = match batch.paint {
            CountPaint::Stroke => stroke,
            CountPaint::Fill(CountFillRole::Fallback) => fill.unwrap_or(stroke),
            CountPaint::Fill(CountFillRole::Optional) => match fill { Some(colour) => colour, None => continue },
        };
        if colour.a() == 0 { continue; }
        for &i in &mesh.indices[batch.indices.clone()] {
            colours[usize::from(i)] = colour;
            indices.push(u32::from(i));
        }
    }
    if indices.is_empty() { return true; }
    // Preserve order without allocating two buffers and a shape per centre.
    let batch_size = (65_535 / mesh.vertices.len()).min(196_605 / indices.len()).max(1);
    while visible.peek().is_some() {
        let mut art = egui::Mesh::default();
        let reserve = batch_size.min(visible.size_hint().1.unwrap_or(1)).min(64);
        art.vertices.reserve(mesh.vertices.len() * reserve);
        art.indices.reserve(indices.len() * reserve);
        for centre in visible.by_ref().take(batch_size) {
            let base = art.vertices.len() as u32;
            for (&p, &colour) in mesh.vertices.iter().zip(&colours) {
                art.colored_vertex(at(centre + p), colour);
            }
            art.indices.extend(indices.iter().map(|&index| base + index));
        }
        painter.add(Shape::mesh(art));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{PageGeometry, PdfBox};
    use egui::{pos2, vec2};

    fn painted_colours(marker: CountMarker, width: f64, fill: Option<Color32>) -> Vec<Color32> {
        let compiled = marker.compile().unwrap();
        let mut output = egui::Context::default().run_ui(Default::default(), |ctx| {
            assert!(paint(&ctx.debug_painter(), &[Pt::new(100.0, 100.0)], &compiled, width, Color32::RED, fill, &|p| pos2(p.x as f32, p.y as f32)));
        });
        output.textures_delta.clear();
        output.shapes.into_iter().flat_map(|s| match s.shape {
            Shape::Mesh(mesh) => mesh.indices.iter().map(|&i| mesh.vertices[i as usize].color).collect(),
            _ => Vec::new(),
        }).collect()
    }

    #[test]
    fn dense_counts_batch_visible_centres_with_valid_indices() {
        let marker = CountMarker::default().compile().unwrap();
        let indices = marker.tessellate(1.0).unwrap().indices.len();
        let mut centres = vec![Pt::new(100.0, 100.0); 2000];
        centres.push(Pt::new(-1000.0, -1000.0));
        let mut output = egui::Context::default().run_ui(Default::default(), |ctx| {
            let painter = ctx.debug_painter().with_clip_rect(Rect::from_min_max(Pos2::ZERO, pos2(200.0, 200.0)));
            assert!(paint(&painter, &centres, &marker, 1.0, Color32::RED, None, &|p| pos2(p.x as f32, p.y as f32)));
        });
        output.textures_delta.clear();
        let meshes: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Mesh(mesh) => Some(mesh), _ => None,
        }).collect();
        assert!(meshes.len() < 100, "{} meshes for 2000 visible centres", meshes.len());
        assert!(meshes.iter().all(|m| m.is_valid() && m.vertices.len() <= 65_535));
        assert_eq!(meshes.iter().map(|m| m.indices.len()).sum::<usize>(), 2000 * indices);
    }

    #[test]
    fn closed_count_symbol_can_be_fill_only_and_svg_keeps_its_default_fill() {
        let square = CountMarker { symbol: CountSymbol::Square, ..CountMarker::default() };
        assert!(painted_colours(square.clone(), 0.0, None).is_empty());
        let fill = Color32::BLUE.gamma_multiply(0.25);
        let colours = painted_colours(square, 0.0, Some(fill));
        assert!(!colours.is_empty() && colours.iter().all(|&c| c == fill));

        let svg = CountMarker { symbol: CountSymbol::Svg { svg: r#"<svg viewBox="0 0 10 10"><rect width="10" height="10" stroke="black"/></svg>"#.to_owned() }, ..CountMarker::default() };
        let colours = painted_colours(svg.clone(), 0.0, None);
        assert!(!colours.is_empty() && colours.iter().all(|&c| c == Color32::RED));
        let colours = painted_colours(svg, 1.0, Some(fill));
        let first_stroke = colours.iter().position(|&c| c == Color32::RED).unwrap();
        assert!(first_stroke > 0 && colours[..first_stroke].iter().all(|&c| c == fill));
        assert!(colours[first_stroke..].iter().all(|&c| c == Color32::RED));
    }

    #[test]
    fn count_symbol_rotates_with_the_cropped_sheet_and_keeps_pdf_size() {
        let marker = CountMarker {
            size_pt: 20.0,
            symbol: CountSymbol::Svg { svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10"><rect width="20" height="10"/></svg>"#.to_owned() },
        }.compile().unwrap();
        let centre = Pt::new(95.0, 90.0);
        for rotation in 0..4 {
            let g = PageGeometry { rotation, bounds: PdfBox { left: 25.0, bottom: 35.0, right: 185.0, top: 235.0 } };
            let turned = rotation % 2 != 0;
            let size = if turned { vec2(200.0, 160.0) } else { vec2(160.0, 200.0) } * 2.0;
            let at = |p: Pt| {
                let (x, y) = g.to_view(p.x as f32, p.y as f32);
                pos2(10.0 + x * size.x, 20.0 + y * size.y)
            };
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(Default::default(), |ctx| {
                assert!(paint(&ctx.debug_painter(), &[centre], &marker, 3.0, Color32::RED, None, &at));
            });
            output.textures_delta.clear();
            let bounds = output.shapes.into_iter().find_map(|s| match s.shape {
                Shape::Mesh(mesh) => Some(mesh.calc_bounds()),
                _ => None,
            }).expect("drawn symbol mesh");
            let expected = if turned { vec2(20.0, 40.0) } else { vec2(40.0, 20.0) };
            assert!((bounds.size() - expected).length() < 0.001, "{bounds:?}");
            assert!(bounds.center().distance(at(centre)) < 0.001);
        }
    }
}
