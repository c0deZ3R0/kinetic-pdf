//! Continuous scratchpad across the input bands of a single-column document.
//!
//! Cache the bounds of artwork that can cross a sheet edge, not rendered pages.
//! Paint only the parts outside the owner's band behind the paper stack. A
//! crossing mark keeps its original sheet coordinates, selection and history.
//!
//! PATH: src/app/scratchpad.rs
//! CONSUMED BY: pages and sheet overview, including pointer routing.

use super::*;

#[derive(Default)]
pub(super) struct Canvas {
    pub bottom: f32,
    revision: Option<(u64, u64, u64)>,
    bounds: Vec<(usize, PdfBox)>,
    visible: Vec<(usize, Rect, Rect)>,
}

impl Canvas {
    pub fn invalidate(&mut self) {
        self.revision = None;
    }

    fn index(&mut self, doc: &Doc) {
        let key = (doc.generation, doc.session.revision(), doc.arrange.revision());
        if self.revision == Some(key) {
            return;
        }
        self.bounds.clear();
        self.revision = Some(key);
        if doc.session.measures().is_empty() && doc.session.markups().is_empty() {
            return;
        }
        let mut by_page = HashMap::<usize, Rect>::new();
        let mut include = |page: usize, area: Rect| {
            // Incoming page geometry invalidates this index, even if the
            // page contains no new annotations. Never poll by rescanning.
            let Some(g) = doc.geometry.get(page).copied().flatten() else { return };
            let b = g.bounds;
            if area.min.x >= b.left && area.max.x <= b.right && area.min.y >= b.bottom && area.max.y <= b.top {
                return;
            }
            by_page.entry(page).and_modify(|r| *r = r.union(area)).or_insert(area);
        };
        for (m, _) in doc.session.measures().iter() {
            let Some(b) = m.geometry.bounds() else { continue };
            let mut r = Rect::from_min_max(pos2(b.min.x as f32, b.min.y as f32), pos2(b.max.x as f32, b.max.y as f32));
            if let Some(t) = &m.extras.text {
                for p in [t.callout, t.callout_control].into_iter().flatten() {
                    r.extend_with(pos2(p.x as f32, p.y as f32));
                }
            }
            include(m.page as usize, r.expand(m.style.width as f32));
        }
        for entry in doc.session.markups() {
            let b = entry.markup.bounds;
            include(entry.markup.page, Rect::from_min_max(pos2(b.left, b.bottom), pos2(b.right, b.top)));
        }
        if by_page.is_empty() {
            return;
        }
        for (sheet, s) in doc.arrange.sheets().iter().enumerate() {
            if let Some(r) = by_page.get(&s.page()) {
                self.bounds.push((sheet, PdfBox { left: r.min.x, right: r.max.x, bottom: r.min.y, top: r.max.y }));
            }
        }
    }

    /// The prepass never requests a thumbnail, tile or PDF render for the owner.
    pub fn prepare(&mut self, doc: &Doc, layout: &PageLayout, origin: Pos2, width: f32, view: Rect, paired: bool) {
        self.visible.clear();
        if paired {
            return;
        }
        self.index(doc);
        for &(sheet, bounds) in &self.bounds {
            let (Some(g), Some(size)) = (doc.sheet_geometry(sheet), arrange::sheet_size(doc, sheet)) else { continue };
            let rect =
                Rect::from_min_size(origin + vec2(layout.x(width, sheet), layout.tops[sheet]), size * layout.scales[sheet]);
            let band = layout::workspace(rect, view, sheet, layout.tops.len(), false);
            let ink = to_screen(rect, &g, &bounds).expand(12.).intersect(view);
            if !ink.is_positive() {
                continue;
            }
            let mut above = view;
            above.max.y = band.top();
            let mut below = view;
            below.min.y = band.bottom();
            for clip in [above, below] {
                if ink.intersect(clip).is_positive() {
                    self.visible.push((sheet, rect, clip.intersect(view)));
                }
            }
        }
    }

    pub fn regions(&self) -> impl Iterator<Item = (usize, Rect, Rect)> + '_ {
        self.visible.iter().copied()
    }

    pub fn hit(&self, doc: &Doc, pos: Pos2, selection: Option<&reshape::Selection>) -> Option<(usize, picked::SelectHit)> {
        self.visible.iter().rev().find_map(|&(sheet, rect, clip)| {
            if !clip.contains(pos) {
                return None;
            }
            let g = doc.sheet_geometry(sheet)?;
            let point = to_pdf(rect, &g, pos);
            let scale = arrange::sheet_size(doc, sheet)?.x / rect.width();
            picked::select_hit(doc, doc.sheet_page(sheet)?, rect, point, scale, selection).map(|hit| (sheet, hit))
        })
    }
}

/// Overview and off-band artwork use the same native layers and live captures.
pub(super) struct Layers<'a> {
    pub fonts: &'a mut text::Fonts,
    pub gpu: Option<&'a gpu::Gpu>,
    pub drawings: &'a mut gpu::ClipDrawings,
    pub now: f64,
    pub view: Rect,
    pub settling: bool,
}

impl Layers<'_> {
    pub fn paint(&mut self, painter: &egui::Painter, doc: &Doc, sheet: usize, rect: Rect, painting: &measure::Painting) {
        let (Some(page), Some(g)) = (doc.sheet_page(sheet), doc.sheet_geometry(sheet)) else { return };
        let live = doc.session.frame_art.as_deref();
        let mut drawings_done = false;
        for (pass, items) in measure::stack_runs(doc, page) {
            if pass != measure::Pass::Clips && !std::mem::replace(&mut drawings_done, true) {
                markups::paint_markups(painter, doc, page, rect, &g, &[]);
            }
            match pass {
                measure::Pass::Clips => clip::paint_clips(
                    painter,
                    self.gpu,
                    self.drawings,
                    rect,
                    &g,
                    self.view,
                    None,
                    &[],
                    self.now,
                    &items,
                    None,
                    live,
                ),
                measure::Pass::Shapes => measure::paint_measurements(painter, doc, page, rect, &g, painting, &items),
                measure::Pass::Text => {
                    text::paint_text_boxes(
                        painter,
                        self.fonts,
                        rect,
                        &g,
                        (sheet, doc.arrange.sheets().len()),
                        None,
                        &[],
                        None,
                        &items,
                        self.settling,
                    );
                    self.fonts.paint_embeds(painter, rect, &g, &items, live, self.gpu, self.drawings, self.now);
                }
            }
        }
        if !drawings_done {
            markups::paint_markups(painter, doc, page, rect, &g, &[]);
        }
    }
}
