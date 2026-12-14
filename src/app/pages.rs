//! The page viewer: what's in view, asking for pages and zoomed-in squares,
//! keeping source-page textures within budget, drawing markup overlays, and routing
//! page gestures including alignment, open split paths and a selected clip's crop draft.
//!
//! PATH: src/app/pages.rs
//! CONSUMED BY: app viewport. Signature-box input uses this frame's page rect
//! and PageGeometry exclusively; it never reaches annotation tools or session edits.

use super::gpu::{self, annotations_drawn};
use super::picked::SelectHit;
use super::*;

/// Scroll physics uses last frame's bounds. A zoom or middle-drag can move
/// beyond the old bottom while staying inside the newly enlarged canvas.
fn with_zoom_scroll<R>(ui: &mut Ui, anchored: bool, show: impl FnOnce(&mut Ui) -> R) -> R {
    if !anchored { return show(ui); }
    let previous = ui.spacing().scroll.kinetic;
    let kinetic = &mut ui.spacing_mut().scroll.kinetic;
    kinetic.rubber_band = false;
    kinetic.decay_time = 0.0; // Drop any remaining pan velocity when zoom takes over.
    let output = show(ui);
    ui.spacing_mut().scroll.kinetic = previous;
    output
}

/// Memory allowed for page images kept beyond the ones in view (and the page
/// either side, which are always kept so they don't flicker).
pub(super) const TEXTURE_BUDGET: usize = 512 * 1024 * 1024;
/// The most pixels a whole-page image is rendered at, about 32 MB of RGBA.
/// Zoomed in past this, the part of the page in view is rendered on its own at
/// full sharpness (`Detail`), so the whole-page image is only the backdrop for
/// the edges while scrolling -- and a smaller one renders much sooner.
pub(super) const MAX_PAGE_PIXELS: f32 = 8_000_000.0;
/// Device pixels rendered beyond each edge of the view when zoomed in past a
/// whole-page image, so scrolling a little doesn't need a new render.
pub(super) const DETAIL_MARGIN: u32 = 384;

/// Most memory for squares of pages drawn zoomed in (see `raster::TILE`), kept
/// for zooming back in or scrolling back: about 380 squares. See `budgets`.
pub(super) const TILE_BUDGET: usize = 384 * 1024 * 1024;

/// Most memory for earlier whole-page images kept for zooming back to their
/// size. See `budgets`.
pub(super) const SPARE_BUDGET: usize = 256 * 1024 * 1024;

/// Most memory for pages' thumbnails: about 130 sheets of a drawing set, at
/// three quarters of a megabyte each. Zoomed out they are what the pages are
/// drawn from, in place of shapes costing twenty times as much.
pub(super) const THUMBNAIL_BUDGET: usize = 96 * 1024 * 1024;

/// How much bigger than its thumbnail a page can be drawn before the thumbnail
/// starts fading into the paper behind it, and how much bigger before it has
/// faded as far as it goes. Four times is soft but still the page; sixty times,
/// as zooming a sheet right in would be, is a smear that on a dense drawing
/// reads as the screen going dark.
pub(super) const MOST_THUMBNAIL_STRETCH: f32 = 6.0;
const THUMBNAIL_FADED_AT: f32 = 20.0;

/// How much of the thumbnail is left once it has faded as far as it goes: still
/// plainly the page, just softer, rather than the screen going either dark or
/// white.
const FAINTEST_THUMBNAIL: f32 = 0.45;

/// Seconds before a page with no thumbnail kept is asked about again. What is
/// drawn is kept as it's drawn, and written in the background, so a page asked
/// about a moment too early would otherwise stay blank however often it came
/// back into view.
pub(super) const THUMBNAIL_RETRY: f64 = 2.0;

/// The memory allowed for squares and for spare page images, from the
/// physical memory free when the app started: the most above on a machine
/// with plenty, less on one without.
///
/// A texture costs the process about two and a half times its pixels, since
/// the graphics driver keeps copies of its own: opening a drawing set and
/// letting the app draw 176 MB of squares ahead of a zoom took the process
/// from 250 MB to 740 MB. So the full budgets can cost 1.6 GB, and here they
/// come to about a third of what was free.
pub(super) fn budgets(free: u64) -> (usize, usize) {
    const MB: u64 = 1024 * 1024;
    let tiles = (free / 12).clamp(64 * MB, TILE_BUDGET as u64) as usize;
    let spares = (free / 18).clamp(32 * MB, SPARE_BUDGET as u64) as usize;
    (tiles, spares)
}

/// Seconds the pointer rests before the spot under it is drawn ahead of a
/// zoom in; see `draw_pages`.
pub(super) const PREDICT_REST: f64 = 0.5;
/// Drawings asked for ahead of a zoom at once, about one per helper.
pub(super) const PREDICT_JOBS: usize = 3;
/// Squares on a side in each region drawn ahead of a zoom: 2048 pixels.
pub(super) const PREDICT_BLOCK: u32 = 4;
/// Seconds after which an unanswered request ahead of a zoom counts as lost,
/// as when no helpers are running to answer it.
pub(super) const PREDICT_TIMEOUT: f64 = 20.0;

/// Screens a second. Faster than this is a fling or a scroll bar drag, not
/// reading, so pages flying past aren't loaded until the view slows. Steady
/// wheel scrolling stays under it (about five screens a second at most), so
/// pages still load as they pass.
pub(super) const FAST_SCROLL: f32 = 8.0;
/// Pages loaded ahead of the view once everything in it is drawn.
pub(super) const LOOK_AHEAD: usize = 3;

/// Seconds a zoom has to stay put before slow pages are drawn again at the new
/// size. Each redraw of one takes a second or more, so redrawing at every
/// step of a zoom would only queue them up; the old image stretches meanwhile.
pub(super) const ZOOM_SETTLE: f64 = 0.3;

/// A spot on the sheet as drawn -- across and down, 0 to 1 -- as a spot on its
/// page before the turn, likewise 0 to 1 across and down.
///
/// Squares are drawn the way the file holds the page, so everything that asks
/// "which part of the page is this bit of screen?" goes through here.
pub(super) fn sheet_to_page(fx: f32, fy: f32, turns: u8) -> (f32, f32) {
    match turns % 4 {
        1 => (fy, 1.0 - fx),
        2 => (1.0 - fx, 1.0 - fy),
        3 => (1.0 - fy, fx),
        _ => (fx, fy),
    }
}

/// The inverse: a spot on the page as a spot on the sheet as drawn.
pub(super) fn page_to_sheet(u: f32, v: f32, turns: u8) -> (f32, f32) {
    match turns % 4 {
        1 => (1.0 - v, u),
        2 => (1.0 - u, 1.0 - v),
        3 => (v, 1.0 - u),
        _ => (u, v),
    }
}

/// Where a square sits on screen, for the sheet drawn at `page` and turned
/// through `turns`. The square is a piece of the page as the file holds it, so
/// its corners are carried round to where the turn puts them.
pub(super) fn tile_screen_rect(page: Rect, full: [u32; 2], column: u32, row: u32, turns: u8) -> Rect {
    let [fw, fh] = full.map(|v| v as f32);
    let [x, y, w, h] = crate::raster::tile_rect(full, column, row).map(|v| v as f32);
    let a = page_to_sheet(x / fw, y / fh, turns);
    let b = page_to_sheet((x + w) / fw, (y + h) / fh, turns);
    Rect::from_min_max(
        page.min + vec2(a.0.min(b.0) * page.width(), a.1.min(b.1) * page.height()),
        page.min + vec2(a.0.max(b.0) * page.width(), a.1.max(b.1) * page.height()),
    )
}

/// The part of the page, in its own pixels, that `visible` covers of the sheet
/// drawn at `page` and turned through `turns`: x, y, width, height.
pub(super) fn visible_page_pixels(page: Rect, visible: Rect, full: [u32; 2], turns: u8) -> [u32; 4] {
    let frac = |x: f32, y: f32| {
        let (u, v) = sheet_to_page((x - page.min.x) / page.width(), (y - page.min.y) / page.height(), turns);
        (u * full[0] as f32, v * full[1] as f32)
    };
    let (a, b) = (frac(visible.min.x, visible.min.y), frac(visible.max.x, visible.max.y));
    let clamp = |v: f32, limit: u32| v.max(0.0).min(limit as f32);
    let (x0, x1) = (clamp(a.0.min(b.0).floor(), full[0]), clamp(a.0.max(b.0).ceil(), full[0]));
    let (y0, y1) = (clamp(a.1.min(b.1).floor(), full[1]), clamp(a.1.max(b.1).ceil(), full[1]));
    [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]
}

/// The size the sharpest squares kept for `page` were drawn for, if it has any.
/// A page zoomed away from, or one drawn ahead of a zoom, keeps its squares
/// without asking for any, and they are what shows it until it is drawn again.
fn squares_drawn_for(doc: &Doc, page: usize) -> Option<[u32; 2]> {
    let annotations = annotations_drawn(doc, page);
    let mine = doc.render.tiles.keys().filter(|key| key.page == page && key.annotations == annotations);
    mine.max_by_key(|key| key.full[0]).map(|key| key.full)
}

/// Whether a page still needs rendering at `scale`: it has no image, only a
/// part-drawn one, or one at another scale or with its annotations drawn in or
/// not when they should be the other way -- and pdfium hasn't failed on it,
/// and the GPU doesn't draw the whole of it.
pub(super) fn needs_render(doc: &Doc, page: usize, scale: f32) -> bool {
    let annotations = annotations_drawn(doc, page);
    !doc.render.failed.contains(&page)
        && !gpu::drawn_whole(doc, page)
        && doc.render.textures.get(&page).is_none_or(|t| !t.complete || (t.scale - scale).abs() > 1e-3 || t.annotations != annotations)
}

/// The pages to load once the view is drawn, nearest first: up to `count - 1`
/// the way the view is heading, then back the other way. Near either end of
/// the document there is less ahead, so more comes from behind.
pub(super) fn pages_ahead(first: usize, last: usize, n: usize, down: bool, count: usize) -> Vec<usize> {
    let after: Vec<usize> = (last + 1..n).take(count).collect();
    let before: Vec<usize> = (0..first).rev().take(count).collect();
    let (forward, backward) = if down { (after, before) } else { (before, after) };
    let leading = forward.len().min(count.saturating_sub(1).max(1));
    let mut pages: Vec<usize> = forward[..leading].to_vec();
    pages.extend(backward.iter().take(count.saturating_sub(pages.len())));
    let room = count.saturating_sub(pages.len());
    pages.extend(forward[leading..].iter().take(room));
    pages
}

/// Redraw the part of the page under the highlight with the page texture
/// tinted by the highlight colour. Tinting multiplies, so the white page turns
/// the highlight colour while black glyphs stay black -- see-through, like a
/// real highlighter, with no blend modes needed. Where sharp squares of the
/// zoomed-in view (`detail`) cover the page, they are tinted too, on top.
pub(super) fn paint_highlight(
    painter: &egui::Painter,
    texture: Option<TextureId>,
    detail: &[(TextureId, Rect)],
    page: Rect,
    r: Rect,
    color: Color32,
    turns: u8,
) {
    match texture {
        Some(id) => paint_image_region(painter, id, page, r, color, turns),
        None => { painter.rect_filled(r, CornerRadius::same(1), color.gamma_multiply(0.45)); }
    };
    for &(id, area) in detail {
        let part = r.intersect(area);
        if part.is_positive() {
            paint_image_region(painter, id, area, part, color, turns);
        }
    }
}

/// Tint a region using the same texture coordinates as the page beneath it.
fn paint_image_region(painter: &egui::Painter, texture: TextureId, page: Rect, region: Rect, color: Color32, turns: u8) {
    let uv = uv_within(page, region);
    let mut mesh = egui::Mesh::with_texture(texture);
    mesh.indices.extend_from_slice(&[0, 1, 2, 2, 1, 3]);
    let corners = [region.left_top(), region.right_top(), region.left_bottom(), region.right_bottom()];
    let coords = [uv.left_top(), uv.right_top(), uv.left_bottom(), uv.right_bottom()];
    for (pos, uv) in corners.into_iter().zip(coords) {
        let (u, v) = sheet_to_page(uv.x, uv.y, turns);
        mesh.vertices.push(egui::epaint::Vertex { pos, uv: pos2(u, v), color });
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Where `inner` falls within `outer`, as texture coordinates.
pub(super) fn uv_within(outer: Rect, inner: Rect) -> Rect {
    Rect::from_min_max(
        pos2((inner.min.x - outer.min.x) / outer.width(), (inner.min.y - outer.min.y) / outer.height()),
        pos2((inner.max.x - outer.min.x) / outer.width(), (inner.max.y - outer.min.y) / outer.height()),
    )
}

/// What a drag on a page starts, by what is in hand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DragStart {
    /// Measurement points land on press. An area's first point may become a
    /// rectangle once the pointer moves; calibration also starts on press.
    Nothing,
    /// A drawing tool draws.
    Draw,
    /// The highlighter follows the text from where the drag started.
    FollowText,
    /// The highlighter with Ctrl held: a box round the text.
    TextBox,
    /// The Select tool takes hold of what it lands on.
    Select,
    /// The Clip tool draws the box to lift out.
    Clip,
    /// A text tool drags out a box, or an arrow to one.
    PutText,
}

impl App {
    /// What a drag starting now would do, with Ctrl held or not. Only the
    /// highlighter picks out text: with any other tool in hand a drag across
    /// the page leaves the text alone.
    pub(super) fn drag_starts(&self, ctrl: bool) -> DragStart {
        if self.clipping.tool.is_some() {
            DragStart::Clip
        } else if self.text_tool.is_some() {
            DragStart::PutText
        } else if self.measure_tool.is_some() || self.pins.placing {
            DragStart::Nothing
        } else if self.tool.is_some() {
            DragStart::Draw
        } else if self.highlighting() {
            if ctrl { DragStart::TextBox } else { DragStart::FollowText }
        } else {
            DragStart::Select
        }
    }

    /* -------------------------------------------------------------- *
     * Page viewer
     * -------------------------------------------------------------- */

    pub(super) fn viewer(&mut self, ui: &mut Ui) {
        let hovering_file = ui.input(|i| !i.raw.hovered_files.is_empty());
        let area = ui.max_rect();

        if let Some(message) = self.fatal.clone() {
            self.message_card(ui, "pdfium could not be loaded", &message, false);
        } else if self.doc.is_none() {
            self.message_card(
                ui,
                "Kinetic PDF",
                "Open a PDF, take up the Highlighter (H) and drag across text to highlight it, and attach a note.\n\nHighlights are written \
                 into the PDF as real annotations, so they open anywhere. Drop a file on this window to get started.",
                true,
            );
        } else {
            self.pages(ui);
        }

        if hovering_file {
            ui.painter()
                .rect_stroke(area.shrink(12.0), CornerRadius::same(10), Stroke::new(2.5, ACCENT), StrokeKind::Inside);
        }
    }

    pub(super) fn message_card(&mut self, ui: &mut Ui, title: &str, body: &str, with_open: bool) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.12);
            Frame::NONE
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(32))
                .shadow(soft_shadow())
                .show(ui, |ui| {
                    ui.set_max_width(400.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(title).size(22.0).strong().color(TEXT));
                        ui.add_space(6.0);
                        ui.label(RichText::new(body).color(QUOTE_TEXT));
                        if with_open {
                            ui.add_space(14.0);
                            if styled_button(ui, "Open PDF…", Tone::Primary, false).clicked() {
                                self.pick_and_open();
                            }
                        }
                    });
                });
        });
    }

    pub(super) fn pages(&mut self, ui: &mut Ui) {
        // Fit modes follow the window.
        let view = ui.available_size();
        let bar = ui.spacing().scroll.allocated_width();
        let scroll_view = vec2((view.x - bar).max(1.0), (view.y - bar).max(1.0));
        let fit = self.doc.as_ref().and_then(|doc| self.fit_zoom(doc, scroll_view));
        let mut centre_fit = std::mem::take(&mut self.fit_requested);
        if let Some(fit) = fit {
            centre_fit |= self.zoom_anchor.is_some() || self.viewer_rect.size() != scroll_view;
            if (fit - self.zoom).abs() > self.zoom * 0.002 {
                self.change_zoom(fit, None);
                centre_fit = true;
            }
        }

        let Some(doc) = self.doc.as_ref() else { return };
        // The expanded canvas always has both scroll bars, so its usable view
        // is smaller than the panel by one bar in each direction.
        let mut layout = self.layout_for_view(doc, scroll_view);
        let mut content = vec2(content_width(scroll_view.x, layout.widest), layout.height);

        if std::mem::take(&mut self.rest_view) {
            self.scroll_x = Some(resting_scroll_x(scroll_view.x, layout.widest));
            self.scroll_y = Some(overscroll(scroll_view).y + if self.side_by_side { 0. } else { self.canvas_extra.y });
        }

        // Put the spot held during a zoom change back where it was on screen.
        let mut anchored = false;
        if let Some(anchor) = self.zoom_anchor.take() {
            // `anchor.page` is a sheet -- it came from `page_rects`, which is
            // where the sheets are on screen -- so its size is the sheet's,
            // the other way round from its page's when it has been turned.
            if let (Some(&top), Some(&scale), Some(sheet_size)) =
                (layout.tops.get(anchor.page), layout.scales.get(anchor.page), arrange::sheet_size(doc, anchor.page))
            {
                let size = sheet_size * scale;
                let point = vec2(layout.x(content.x, anchor.page) + anchor.fx * size.x, top + anchor.fy * size.y);
                let offset = ui.available_rect_before_wrap().min.to_vec2() + point - anchor.screen.to_vec2();
                anchored = true;
                self.scroll_x = Some(offset.x);
                self.scroll_y = Some(offset.y);
            }
        }

        if centre_fit && fit.is_some() {
            self.scroll_x = Some(resting_scroll_x(scroll_view.x, layout.widest));
        }

        // Dragging with the middle button grabs the document and moves it with
        // the pointer, in both directions.
        let (pressed, held, moved, at) = ui.ctx().input(|i| {
            (i.pointer.button_pressed(egui::PointerButton::Middle), i.pointer.middle_down(), i.pointer.delta(), i.pointer.hover_pos())
        });
        if pressed && at.is_some_and(|at| self.viewer_rect.contains(at)) {
            self.panning = true;
        }
        if !held {
            self.panning = false;
        }
        if self.panning && moved != Vec2::ZERO {
            self.scroll_x = Some(self.scroll_x.unwrap_or(self.scroll_offset.x) - moved.x);
            self.scroll_y = Some(self.scroll_y.unwrap_or(self.scroll_offset.y) - moved.y);
        }

        // Only extend when approaching an edge. Keep an equal shift in the
        // scroll offset so no paper moves when the available canvas grows.
        if !self.side_by_side {
            let x = self.scroll_x.unwrap_or(self.scroll_offset.x);
            let y = self.scroll_y.unwrap_or(self.scroll_offset.y);
            // Middle-drag can continue below the last page. Ordinary wheel
            // scrolling still has a stable end, including on short documents.
            content.y += self.canvas.bottom;
            let remaining = content.y - scroll_view.y - y;
            if (self.panning || anchored) && remaining < 32. {
                let extra = scroll_view.y.max(256.) - remaining;
                self.canvas.bottom += extra;
                content.y += extra;
            }
            let edge = x.min(content.x - scroll_view.x - x);
            let dx = if edge < 32. { scroll_view.x.max(256.) - edge } else { 0. };
            let dy = if y < 32. { scroll_view.y.max(256.) - y } else { 0. };
            if dx > 0. || dy > 0. {
                self.canvas_extra += vec2(dx, dy);
                layout.extend_canvas(vec2(dx, dy));
                content += vec2(2. * dx, dy);
                if dx > 0. { self.scroll_x = Some(x + dx); }
                if dy > 0. { self.scroll_y = Some(y + dy); }
            }
        }

        let mut area = egui::ScrollArea::both().id_salt("pages").auto_shrink(false)
            .wheel_scroll_multiplier(Vec2::splat(self.scroll_speed))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible).content_margin(0.0);
        if let Some(x) = self.scroll_x.take() {
            area = area.horizontal_scroll_offset(x.max(0.0));
        }
        if let Some(y) = self.scroll_y.take() {
            area = area.vertical_scroll_offset(y.max(0.0));
        }
        let output = with_zoom_scroll(ui, anchored || self.panning, |ui| area.show_viewport(ui, |ui, viewport| {
            ui.set_min_width(content.x);
            ui.set_height(content.y);
            if self.sheet_mode() {
                self.draw_sheets(ui, viewport, &layout);
            } else {
                self.draw_pages(ui, viewport, &layout);
            }
        }));
        self.viewer_rect = output.inner_rect;
        self.scroll_offset = output.state.offset();
        // Set last, so the hand wins over the text cursor the pages ask for.
        if self.panning {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
    }

    /// Lays out every page but only draws, and only asks the worker about, the
    /// ones in view -- so a 5,000-page document costs no more per frame than a
    /// five-page one.
    pub(super) fn draw_pages(&mut self, ui: &mut Ui, viewport: Rect, layout: &PageLayout) {
        let tops = &layout.tops;
        if tops.is_empty() {
            return;
        }
        let ctx = ui.ctx().clone();
        // Render at device resolution so text stays sharp on a high-DPI screen.
        let ppp = ctx.pixels_per_point().min(2.0);
        let max_side = ctx.input(|i| i.max_texture_side) as f32;
        let origin = ui.max_rect().min;
        self.content_origin = origin;
        let content_w = ui.max_rect().width();
        let busy = matches!(self.lifecycle.status(), Status::Saving);
        let signature_placing = self.signature_drawing();
        let signature_caption = self.signature_preview_caption();
        let signature_signing = self.signature_signing();
        let signature_modal = self.signature_modal() || self.show_settings || self.new_document.is_some()
            || self.print_options.is_some() || self.tool_creator.is_some() || self.image_editor.is_some() || self.discarding.is_some();
        let signature_paused = signature_modal || self.lifecycle.status() != Status::Idle || self.printing
            || self.signature_working();
        let focused = ctx.input(|i| i.focused);
        if busy || signature_placing || signature_modal || signature_signing || !focused {
            self.cancel_clip_curve_press();
            self.clipping.curve_capture = false;
        }

        // The column is the arrangement's sheets, so everything laid out down
        // it -- tops, scales, sizes -- is indexed by sheet. What is kept about
        // a page is kept against the page of the file, so each sheet's own
        // page is looked up where one is needed. Until the user does something
        // to the order the two are the same list. See `Doc::sheet_page`.
        let sizes = self.doc.as_ref().map_or_else(Vec::new, arrange::sheet_sizes);
        let n = tops.len();
        let first = tops.partition_point(|t| *t <= viewport.min.y).saturating_sub(1);
        let first = first / layout.columns * layout.columns;
        let mut last = first;
        while last + 1 < n && tops[last + 1] < viewport.max.y {
            last += 1;
        }
        // The page in view is whichever shows most of itself, not whichever
        // lies under a line a third of the way down the window. Zoomed in near
        // the foot of a sheet, that line falls on the next page while the
        // sheet being worked on still fills the screen -- and then the scale
        // panel, and everything else that goes by the page in view, was about
        // a page the user wasn't looking at.
        let shown = |sheet: usize| {
            let height = sizes.get(sheet).map_or(0.0, |s| s.y * layout.scales[sheet]);
            (tops[sheet] + height).min(viewport.max.y) - tops[sheet].max(viewport.min.y)
        };
        self.current_page = (first..=last)
            .max_by(|&a, &b| shown(a).total_cmp(&shown(b)).then(b.cmp(&a)))
            .unwrap_or(first);
        // A sheet pressed on beats all of that: it says which page is meant,
        // however the column is scrolled. It holds until that page is scrolled
        // out of sight.
        match self.picked_page {
            Some(page) if (first..=last).contains(&page) => self.current_page = page,
            Some(_) => self.picked_page = None,
            None => {}
        }

        let segments = match (&self.drag, &self.doc) {
            (Some(drag), Some(doc)) => drag_segments(doc, drag),
            _ => Vec::new(),
        };
        // How measurements are drawn, and the one being placed, worked out
        // before the document is borrowed to draw the pages.
        let preview = self.placing_preview();
        let clip_preview = self.clipping.placing.as_ref().and_then(|(sheet, _)| {
            self.clip_preview(*sheet).map(|points| (*sheet, points))
        });
        // What it is being drawn in comes from the tool's own settings, so a
        // measurement looks the same while it is being placed as it does once
        // it is down. See `tools.rs`.
        let held = self.held_tool().map(|key| self.tools.settings(key));
        // Everything picked out, the one the page has and any picked out with
        // it in the table, split into measurements and the rest by uid.
        self.settle_crop();
        let crop = self.clipping.crop.as_ref();
        let picked = self.picked_rows();
        let selection = if crop.is_some() { None } else { self.selection() };
        let group_frame = selection.as_ref().is_some_and(|s| s.group_row().is_some());
        let picked_measures: Vec<MarkupId> = if group_frame { Vec::new() } else {
            picked.iter().filter_map(|id| match id { RowId::Measure(id) => Some(*id), _ => None }).collect()
        };
        let picked_uids: Vec<u64> = picked.iter().filter_map(|id| match id { RowId::Note(uid) | RowId::Drawing(uid) => Some(*uid), _ => None }).collect();
        // The group frame replaces member outlines and never enables member
        // edit handles, including for text boxes and clips.
        let individual = self.active_measure.filter(|id| picked_measures.contains(id) && !self.is_grouped_markup(*id));
        // The reshape frame replaces both the individual marker handles and
        // the picked outline. Keep the outline if the centres coincide.
        let whole_count = self.whole_count();
        let painting = measure::Painting {
            active: individual.filter(|id| Some(*id) != whole_count),
            picked: if whole_count.is_some() && selection.is_some() { &[] } else { &picked_measures },
            cutting_out: self.measure_tool == Some(MeasureTool::Cutout),
            active_vertex: self.active_vertex,
            placing: preview.as_ref(),
            colour: held.as_ref().map_or(self.markup_color, |s| s.style.stroke),
            opacity: held.as_ref().map_or(1.0, |s| s.style.opacity),
            width: held.as_ref().map_or(self.markup_width, |s| s.style.width as f32),
            dash: held.as_ref().map_or(&[][..], |s| s.style.dash.as_slice()),
            count_marker: held.as_ref().and_then(|s| s.style.count_marker.as_ref()),
            label: measure::Label {
                colour: to_color32(held.as_ref().map_or(self.markup_color, |s| s.style.label_colour.unwrap_or(s.style.stroke))),
                font: held.as_ref().map_or_else(Default::default, |s| s.style.label_font),
                size: held.as_ref().map_or(10.0, |s| s.style.label_size),
            },
            fill: held.as_ref().and_then(|s| {
                s.style.fill.map(|rgb| measure::Fill {
                    colour: to_color32(rgb).gamma_multiply(s.style.fill_opacity),
                    pattern: s.style.pattern,
                    ruling: to_color32(s.style.pattern_colour.unwrap_or(s.style.stroke)).gamma_multiply(s.style.pattern_opacity),
                    cell: s.style.pattern_size,
                })
            }),
        };
        // The calibration line being drawn, if any, copied out before the
        // document is borrowed to draw the pages.
        let calibrating = match self.drag {
            Some(Drag::Calibrate { sheet, from, to, .. }) => Some((sheet, from, to)),
            _ => None,
        };
        let selecting = self.selecting();
        let highlighting = self.highlighting();
        let shrink_wide = self.shrink_wide;
        let mut drag_start = None;
        let mut clicked = None;
        let mut pressed = None;
        let mut double_clicked = false;
        let mut toggle_shrink = false;
        // What a right-click asked for, acted on once the pages are drawn:
        // the document is borrowed for drawing. See `context.rs`.
        let mut chose: Option<context::Action> = None;
        let mut alignment = None;
        let remembered = self.context_target;
        let mut right_clicked = None;
        let mut context_pick = None;
        let mut context_menus = Vec::new();
        self.page_rects.clear();

        let Some(doc) = self.doc.as_mut() else { return };
        if doc.arrange.edited() { self.signatures.placement.clear(); }

        // Images of the page either side are always kept, so they don't flicker.
        let distances = super::arrange::page_distances(doc.arrange.sheets(), first, last);
        let distance = |page: usize| distances.get(&page).copied().unwrap_or(usize::MAX);

        // How fast the view is moving. A fast scroll passes pages that each
        // take a second to load if they're dense, so nothing new is asked for
        // until the view slows to where it can be read.
        let now = ctx.input(|i| i.time);
        let (moved, elapsed) = self.last_view.map_or((0.0, 1.0), |(t, y)| (viewport.min.y - y, (now - t) as f32));
        self.last_view = Some((now, viewport.min.y));
        if moved.abs() > 0.5 {
            self.heading_down = moved > 0.0;
        }
        let moving = elapsed > 0.0 && moved.abs() / elapsed > FAST_SCROLL * viewport.height();
        if moving {
            // Look again shortly, in case that was the scroll's last frame.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.zoom != self.last_zoom {
            self.last_zoom = self.zoom;
            self.zoom_changed_at = now;
        }
        let settling = now - self.zoom_changed_at < ZOOM_SETTLE;
        if settling {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(ZOOM_SETTLE));
        }

        // The pages in view, from the middle of the view out, so the page the
        // view is on goes first.
        let middle = viewport.center().y;
        let mut order: Vec<usize> = (first..=last).collect();
        let off_middle = |s: usize| (tops[s] + sizes[s].y * layout.scales[s] / 2.0 - middle).abs();
        order.sort_by(|&a, &b| off_middle(a).total_cmp(&off_middle(b)));

        // The scale a sheet's page is drawn at. The page is drawn the way the
        // file holds it -- turning a sheet turns the picture, not the drawing
        // of it -- so the scale is worked out from the page's own size and the
        // sheet's place in the column.
        let scale_of = |sheet: usize| {
            let page = doc.sheet_file_page(sheet)?;
            Some(render_scale(doc.sizes[page], layout.scales[sheet], ppp, max_side))
        };
        // Once they're all drawn, load ahead: the way the view is heading,
        // then back the other way.
        let needs = |sheet: usize| match (doc.sheet_file_page(sheet), scale_of(sheet)) {
            (Some(page), Some(scale)) => needs_render(doc, page, scale),
            // A blank sheet is paper: there is nothing to draw and nothing to
            // wait for.
            _ => false,
        };
        let settled = order.iter().all(|&s| !needs(s));
        let ahead = if settled && !moving { pages_ahead(first, last, n, self.heading_down, LOOK_AHEAD) } else { Vec::new() };

        // Every page's drawing scale, for the helpers drawing ahead into the
        // page cache -- by page of the file, which is what they open. A page
        // shown by two sheets at once is drawn at the larger of their scales,
        // so neither is soft.
        let mut scales: Vec<f32> = vec![0.0; doc.arrange.file_pages()];
        for sheet in 0..n {
            if let (Some(page), Some(scale)) = (doc.sheet_file_page(sheet), scale_of(sheet)) {
                scales[page] = scales[page].max(scale);
            }
        }
        if *self.render_scales != scales {
            self.render_scales = Arc::new(scales);
        }
        // A measurement tool snaps to the drawing's own lines, which are
        // indexed as each page is read.
        let snapping = self.measure_tool.is_some();
        // Drawing ahead and the highlight scan hold off while the view moves
        // or a zoom settles.
        let holding = moving || settling;
        if let Ok(mut wanted) = self.wanted.lock() {
            // What the helpers are asked for is pages of the file, in the
            // order the sheets in view want them. A page shown by two sheets
            // is asked for once.
            let mut pages: Vec<usize> = Vec::with_capacity(order.len() + ahead.len());
            for &sheet in order.iter().chain(&ahead) {
                if let Some(page) = doc.sheet_file_page(sheet) {
                    if !pages.contains(&page) {
                        pages.push(page);
                    }
                }
            }
            if wanted.pages != pages || wanted.moving != holding {
                let unsettled: Vec<usize> = order.iter().copied().filter(|&s| needs(s)).filter_map(|s| doc.sheet_file_page(s)).collect();
                worker::trace(format_args!(
                    "ui: wanted {pages:?}, holding {holding}, heading down {}, in view but not drawn {unsettled:?}",
                    self.heading_down
                ));
            }
            wanted.generation = doc.generation;
            wanted.pages = pages;
            wanted.moving = holding;
            if !Arc::ptr_eq(&wanted.render_scales, &self.render_scales) {
                wanted.render_scales = Arc::clone(&self.render_scales);
            }
            let without_annotations = gpu::pages_without_annotations(doc);
            if *wanted.without_annotations != without_annotations {
                wanted.without_annotations = Arc::new(without_annotations);
            }
            wanted.skip_drawing_ahead = doc.render.reader.is_some();
            wanted.snapping = snapping;
        }
        // The page in view is read again for its lines the first time a
        // measurement tool wants them.
        if snapping {
            let sheet = self.current_page.min(n.saturating_sub(1));
            if let (Some(page), Some(scale)) = (doc.sheet_file_page(sheet), scale_of(sheet)) {
                gpu::want_snapping(doc, page, gpu::image_density(scale * ppp));
                gpu::trim_snapping(doc, page);
            }
        }

        let mut tile_full_now: HashMap<usize, [u32; 2]> = HashMap::new();
        // Pages small enough to be shown from their thumbnail; see
        // `gpu::thumbnail_is_enough`.
        let mut from_thumbnails: HashSet<usize> = HashSet::new();
        let mut sharp = true;
        let wanted_sheets: Vec<usize> = order.iter().chain(&ahead).copied().collect();
        // The pages behind those sheets, for the calls that look at what else
        // is wanted before deciding to wait.
        let wanted_pages: Vec<usize> = wanted_sheets.iter().filter_map(|&s| doc.sheet_file_page(s)).collect();
        for (i, &sheet) in wanted_sheets.iter().enumerate() {
            let in_view = i < order.len();
            // A blank sheet has no page of the file behind it: it is paper,
            // drawn where the sheet sits and nothing more.
            let Some(page) = doc.sheet_file_page(sheet) else { continue };
            let turns = doc.sheet_turns(sheet);
            let scale = render_scale(doc.sizes[page], layout.scales[sheet], ppp, max_side);
            let slow = doc.render.slow.contains(&page);
            // An earlier image of the page at this size comes straight back
            // from memory, as when zooming back out.
            let annotations = annotations_drawn(doc, page);
            if doc.render.textures.get(&page).is_none_or(|t| (t.scale - scale).abs() > 1e-3 || t.annotations != annotations) {
                if let Some(spare) = doc.render.spares.remove(&(page, scale.to_bits())).filter(|s| s.annotations == annotations) {
                    if let Some(old) = doc.render.textures.insert(page, spare) {
                        if old.complete {
                            doc.render.spares.insert((page, old.scale.to_bits()), old);
                        }
                    }
                }
            }
            // Zoomed out to where the page is no wider than its thumbnail,
            // that is every pixel the screen can show of it: nothing is read,
            // drawn or kept for it, and its text isn't worth extracting when
            // none of it can be picked out.
            let density = gpu::image_density(layout.scales[sheet] * ppp);
            if gpu::thumbnail_is_enough(doc, page, layout.scales[sheet] * ppp) {
                from_thumbnails.insert(page);
                // Squares drawn ahead of a zoom show through the thumbnail once
                // the zoom is under way -- not while the view rests out here,
                // where they would be one sharp patch on an otherwise soft page.
                if moving {
                    if let Some(full) = doc.render.tile_full.get(&page).copied().or_else(|| squares_drawn_for(doc, page)) {
                        tile_full_now.insert(page, full);
                    }
                }
                continue;
            }
            if moving {
                // Whatever squares the page has stay up while the view moves,
                // including ones drawn ahead for the zoom it is heading for:
                // zooming in from far out they are the only sharp thing there
                // is, and they grow into place as the zoom reaches them.
                let full = doc.render.tile_full.get(&page).copied().or_else(|| squares_drawn_for(doc, page));
                if let Some(full) = full {
                    tile_full_now.insert(page, full);
                }
                // Drawing by pdfium holds off until the view lands, but shapes
                // don't: they cost nothing to draw at any zoom once they're up,
                // and reading them takes long enough that starting when the
                // zoom ends is starting too late. Zooming from far out onto a
                // page that has only a thumbnail, waiting would mean watching
                // it stretch for the whole of the zoom. Only the page nearest
                // the middle of the view, which is where a zoom lands and what
                // drawing ahead aims at: the rest would be read for zooms they
                // are out of view by the end of.
                if i == 0 {
                    gpu::wait_for_shapes(doc, page, now, density, true, &[]);
                }
                sharp &= !in_view;
                continue;
            }
            if in_view && !doc.text.contains_key(&page) && doc.text_pending.insert(page) {
                let _ = self.tx.send(Request::Text { generation: doc.generation, page });
            }
            // A page whose annotations may go on the GPU waits a moment for
            // them, rather than have pdfium draw them in only to draw the page
            // again without them.
            // A page being handed to pdfium doesn't wait: pdfium is asked for it
            // now, and its shapes, read at whatever size fits, land when they do.
            let wanted_more = &wanted_pages[..i.min(wanted_pages.len())];
            let waiting = gpu::wait_for_shapes(doc, page, now, density, false, wanted_more);
            if waiting && !doc.render.handing_over.contains(&page) {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(gpu::SHAPES_WAIT));
                sharp &= !in_view;
                continue;
            }
            // A page the GPU draws whole needs nothing drawn by pdfium -- unless
            // it is being handed over, when its shapes only keep it on screen
            // until pdfium, which is what it is waiting for, has drawn it.
            if gpu::drawn_whole(doc, page) && !doc.render.handing_over.contains(&page) {
                continue;
            }
            // A slow page already showing waits for the zoom to settle.
            let wait_for_zoom = settling && slow && doc.render.textures.contains_key(&page);
            if !wait_for_zoom && needs_render(doc, page, scale) && doc.render.render_pending.insert(page) {
                let _ = self.tx.send(Request::Render { generation: doc.generation, page, scale });
            }
            // The page's image counts towards a sharp view unless squares cover
            // the view, in which case it's only the backdrop to them.
            let page_unsharp = in_view && needs_render(doc, page, scale);
            if !in_view || doc.render.failed.contains(&page) {
                sharp &= !page_unsharp;
                continue;
            }

            // The part of the page in view is drawn on its own, at full
            // sharpness, when that's worth doing: zoomed in past what the
            // whole-page image holds, or zoomed in on a slow page, whose view
            // alone draws several times faster than the whole of it (0.2 s
            // against 1 s for a dense drawing at twice fit width). It's drawn
            // as squares on a grid, which are kept: zooming back in or scrolling
            // back over an area shows the squares already drawn. The squares in
            // view come first, then those in a margin around it.
            let want = layout.scales[sheet] * ppp;
            let size = sizes[sheet] * layout.scales[sheet];
            let page_rect = Rect::from_min_size(pos2(layout.x(content_w, sheet), tops[sheet]), size);
            let visible = page_rect.intersect(viewport);
            if !visible.is_positive() {
                sharp &= !page_unsharp;
                continue;
            }
            let past_whole_page = scale < want * 0.99;
            let zoomed_into_slow = slow && visible.area() < page_rect.area() * 0.5;
            if !(past_whole_page || zoomed_into_slow) {
                sharp &= !page_unsharp;
                continue;
            }
            // At a quarter power of two, so a small zoom change keeps its squares.
            let tile_scale = quantize_scale(want);
            let full = [
                (doc.sizes[page].x * tile_scale).round().max(1.0) as u32,
                (doc.sizes[page].y * tile_scale).round().max(1.0) as u32,
            ];
            // The part of the page the view covers, in the page's own pixels:
            // squares are cut from the page as the file holds it, so a turned
            // sheet's view is carried back round to find them.
            let in_view_area = visible_page_pixels(page_rect, visible, full, turns);
            let (x0, y0) = (in_view_area[0], in_view_area[1]);
            let (x1, y1) = (x0 + in_view_area[2], y0 + in_view_area[3]);
            let (mx0, mx1) = (x0.saturating_sub(DETAIL_MARGIN), (x1 + DETAIL_MARGIN).min(full[0]));
            let (my0, my1) = (y0.saturating_sub(DETAIL_MARGIN), (y1 + DETAIL_MARGIN).min(full[1]));
            let around = [mx0, my0, mx1 - mx0, my1 - my0];
            for (column, row) in crate::raster::tile_cells(full, around) {
                if let Some(tile) = doc.render.tiles.get_mut(&TileKey { page, full, column, row, annotations }) {
                    tile.used = now;
                }
            }
            let missing = |area: [u32; 4]| -> Vec<(u32, u32)> {
                crate::raster::tile_cells(full, area)
                    .into_iter()
                    .filter(|&(column, row)| !doc.render.tiles.contains_key(&TileKey { page, full, column, row, annotations }))
                    .collect()
            };
            let in_view_missing = missing(in_view_area);
            if settling && slow && !in_view_missing.is_empty() {
                // Until the zoom settles, the squares from before it stay up --
                // unless every square in view at the new size is already here,
                // as when zooming back in.
                if let Some(&old) = doc.render.tile_full.get(&page) {
                    tile_full_now.insert(page, old);
                }
                sharp = false;
                continue;
            }
            tile_full_now.insert(page, full);
            if !in_view_missing.is_empty() {
                sharp = false;
            }
            if (settling && slow) || doc.render.detail_pending.contains(&page) {
                continue;
            }
            let mut cells = in_view_missing;
            if cells.is_empty() {
                cells = missing(around);
            }
            let (Some(c0), Some(c1), Some(r0), Some(r1)) = (
                cells.iter().map(|c| c.0).min(),
                cells.iter().map(|c| c.0).max(),
                cells.iter().map(|c| c.1).min(),
                cells.iter().map(|c| c.1).max(),
            ) else {
                continue;
            };
            // One region covering them, on square edges, no bigger than the
            // largest texture.
            let tile = crate::raster::TILE;
            let most = (max_side as u32 / tile).max(1) * tile;
            let (left, top) = (c0 * tile, r0 * tile);
            let right = ((c1 + 1) * tile).min(full[0]).min(left + most);
            let bottom = ((r1 + 1) * tile).min(full[1]).min(top + most);
            if right <= left || bottom <= top {
                continue;
            }
            doc.render.detail_pending.insert(page);
            let region = [left, top, right - left, bottom - top];
            let _ = self.tx.send(Request::RenderRegion { generation: doc.generation, page, full, region });
        }
        doc.render.tile_full = tile_full_now;
        self.view_sharp = sharp;
        // Squares aren't needed for pages the GPU draws whole. A page shown
        // from its thumbnail keeps any it has: they are the deeper zoom drawn
        // ahead for it, which is what makes zooming in sharp at once. Unused,
        // they are the first to go when the squares pass their budget.
        let drawn_whole = gpu::pages_drawn_whole(doc);
        doc.render.tiles.retain(|key, _| !drawn_whole.contains(&key.page));
        // Told to the helpers here, after the loop above decided which pages the
        // GPU keeps: a frame earlier, a page just handed to pdfium would still
        // have counted as the GPU's, and the drawing it is waiting for would be
        // stopped as soon as it was asked for.
        if let Ok(mut wanted) = self.wanted.lock() {
            if *wanted.drawn_whole != drawn_whole {
                wanted.drawn_whole = Arc::new(drawn_whole.clone());
            }
        }

        // Squares are kept while they fit their budget; those wanted on screen
        // longest ago go first.
        let tile_bytes = |t: &TileImage| {
            let [w, h] = t.handle.size();
            w * h * 4
        };
        let mut tile_total: usize = doc.render.tiles.values().map(tile_bytes).sum();
        if tile_total > self.tile_budget {
            let mut oldest: Vec<(f64, TileKey)> = doc.render.tiles.iter().map(|(key, t)| (t.used, *key)).collect();
            oldest.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (used, key) in oldest {
                if tile_total <= self.tile_budget || used >= now {
                    break;
                }
                if let Some(t) = doc.render.tiles.remove(&key) {
                    tile_total -= tile_bytes(&t);
                }
            }
        }
        // Thumbnails of the pages in view, from the cache, so a page scrolled
        // back to shows at once rather than waiting to be read again. A page
        // with none kept is asked about again every few seconds: one may have
        // been kept since, by the page being drawn here or by pdfium.
        for &page in &wanted_pages {
            let asked = doc.render.thumbs_asked.get(&page).copied();
            if !doc.render.thumbnails.contains_key(&page) && asked.is_none_or(|asked| now - asked >= THUMBNAIL_RETRY) {
                doc.render.thumbs_asked.insert(page, now);
                if let Some(thumbs) = &doc.render.thumbs {
                    thumbs.want(page);
                }
            }
        }
        // With the view drawn and nothing else being read, a page that has no
        // thumbnail is read just to be given one, nearest the view first, so
        // scrolling anywhere in a long document shows the pages rather than
        // blanks. One at a time, and it stops as soon as the view wants
        // anything.
        if sharp && !holding && !self.palette.open && self.tool_creator.is_none() {
            // The thumbnail reader walks source pages, not sheet positions.
            // A newly inserted blank has no source page to anchor it.
            if let Some(page) = doc.sheet_file_page(first).or_else(|| wanted_pages.first().copied()) {
                gpu::read_a_thumbnail_ahead(doc, page, now);
            }
        }
        self.pacer.mark("wanted");

        // They are small, but a long document holds many: the ones shown
        // longest ago go once they pass the budget.
        let thumbnail_bytes = |t: &Thumbnail| t.handle.size()[0] * t.handle.size()[1] * 4;
        let mut thumbnails_total: usize = doc.render.thumbnails.values().map(thumbnail_bytes).sum();
        if thumbnails_total > THUMBNAIL_BUDGET {
            let mut oldest: Vec<(f64, usize)> = doc.render.thumbnails.iter().map(|(&page, t)| (t.used, page)).collect();
            oldest.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (used, page) in oldest {
                if thumbnails_total <= THUMBNAIL_BUDGET || used >= now {
                    break;
                }
                if let Some(thumbnail) = doc.render.thumbnails.remove(&page) {
                    thumbnails_total -= thumbnail_bytes(&thumbnail);
                    doc.render.thumbs_asked.remove(&page);
                }
            }
        }

        // Spare page images only for pages near the view, and within a budget.
        doc.render.spares.retain(|(p, _), _| distance(*p) <= 1);
        let spare_total: usize = doc.render.spares.values().map(|t| t.handle.size()[0] * t.handle.size()[1] * 4).sum();
        if spare_total > self.spare_budget {
            doc.render.spares.clear();
        }
        // Traced whenever the textures held move by 32 MB, to see what the
        // process's memory is made of.
        {
            static LAST_STEP: AtomicU64 = AtomicU64::new(0);
            let page_total: usize = doc.render.textures.values().map(|t| t.handle.size()[0] * t.handle.size()[1] * 4).sum();
            let thumbnail_total: usize = doc.render.thumbnails.values().map(|t| t.handle.size()[0] * t.handle.size()[1] * 4).sum();
            let (shape_pages, shape_bytes) = gpu::uploaded(doc);
            let step = ((page_total + tile_total + spare_total + thumbnail_total + shape_bytes) >> 25) as u64;
            if LAST_STEP.swap(step, Ordering::Relaxed) != step {
                worker::trace(format_args!(
                    "ui: held: {} MB of pages, {} MB in {} squares, {} MB of spares, {} MB of thumbnails ({}), {} MB of shapes on the GPU ({shape_pages} pages)",
                    page_total >> 20,
                    tile_total >> 20,
                    doc.render.tiles.len(),
                    spare_total >> 20,
                    thumbnail_total >> 20,
                    doc.render.thumbnails.len(),
                    shape_bytes >> 20,
                ));
            }
        }

        // Drawing ahead of a zoom. Ctrl+scroll zooms towards the pointer, and
        // Ctrl +/- towards the middle of the view, so once the view is sharp
        // and the pointer has rested, helpers with nothing else to do draw that
        // spot as the deepest zoom would show it: the whole page at the size it
        // would need, then the squares around the spot, nearest first. Zooming
        // in there is then sharp at once -- and at any zoom on the way, since
        // squares from a deeper zoom stand in until the zoom's own arrive.
        match (ctx.input(|i| i.pointer.hover_pos()), self.pointer_rest) {
            (Some(at), Some((resting, _))) if at.distance(resting) < 4.0 => {}
            (Some(at), _) => self.pointer_rest = Some((at, now)),
            (None, _) => self.pointer_rest = None,
        }
        doc.render.predicting.retain(|_, sent| now - *sent < PREDICT_TIMEOUT);
        let deepest = ZOOMS[ZOOMS.len() - 1];
        let rested = self.pointer_rest.is_none_or(|(_, since)| now - since >= PREDICT_REST);
        if sharp && !holding && rested && self.zoom < deepest * 0.99 && doc.render.predicting.len() < PREDICT_JOBS {
            let spot = self
                .pointer_rest
                .map(|(at, _)| at - origin.to_vec2())
                .filter(|at| viewport.contains(*at))
                .unwrap_or_else(|| viewport.center());
            let page_rect = |s: usize| {
                let size = sizes[s] * layout.scales[s];
                Rect::from_min_size(pos2(layout.x(content_w, s), tops[s]), size)
            };
            // A page shown from its thumbnail is drawn ahead of a zoom too --
            // that is what makes zooming straight in from far out sharp at
            // once -- but only the screen the zoom would land on. Drawing the
            // whole sheet ahead at the deepest zoom was filling 320 MB with
            // squares of a zoom nobody had asked for.
            let landing_only = doc.sheet_file_page(self.current_page).is_some_and(|p| from_thumbnails.contains(&p));
            let spot_sheet = (first..=last).find(|&s| page_rect(s).contains(spot));
            let spot_page = spot_sheet.and_then(|s| doc.sheet_file_page(s)).filter(|&p| !gpu::drawn_whole(doc, p));
            if let (Some(sheet), Some(page)) = (spot_sheet, spot_page) {
                let rect = page_rect(sheet);
                let turns = doc.sheet_turns(sheet);
                let deep = deepest * layout.scales[sheet] / self.zoom;

                // The squares around the spot first, since they're what the zoom
                // would show: the view it would land on, then half a view
                // further each way once that's done.
                let mut landing_missing = false;
                let tile_scale = quantize_scale(deep * ppp);
                let full = [
                    (doc.sizes[page].x * tile_scale).round().max(1.0) as u32,
                    (doc.sizes[page].y * tile_scale).round().max(1.0) as u32,
                ];
                let edge = vec2(full[0] as f32, full[1] as f32);
                let sheet_edge = if turns % 2 == 1 { vec2(edge.y, edge.x) } else { edge };
                let fraction = (spot - rect.min) / rect.size();
                let centre = fraction * sheet_edge;
                let (u, v) = sheet_to_page(fraction.x, fraction.y, turns);
                let page_centre = vec2(u, v) * edge;
                let offset = (spot - viewport.min) * ppp;
                let view = viewport.size() * ppp;
                let tile = crate::raster::TILE;
                let spot_cell = ((page_centre.x.max(0.0) as u32) / tile, (page_centre.y.max(0.0) as u32) / tile);
                let around: &[f32] = if landing_only { &[0.0] } else { &[0.0, 0.5] };
                for &grow in around {
                    let margin = vec2(DETAIL_MARGIN as f32, DETAIL_MARGIN as f32) + view * grow;
                    let from = (centre - offset - margin).max(Vec2::ZERO);
                    let to = (centre - offset + view + margin).min(sheet_edge);
                    if to.x <= from.x || to.y <= from.y {
                        break;
                    }
                    let area = visible_page_pixels(
                        Rect::from_min_size(Pos2::ZERO, sheet_edge),
                        Rect::from_min_max(from.to_pos2(), to.to_pos2()),
                        full,
                        turns,
                    );
                    let annotations = annotations_drawn(doc, page);
                    let mut missing: Vec<(u32, u32)> = crate::raster::tile_cells(full, area)
                        .into_iter()
                        .filter(|&(column, row)| !doc.render.tiles.contains_key(&TileKey { page, full, column, row, annotations }))
                        .collect();
                    if grow == 0.0 {
                        landing_missing = !missing.is_empty();
                    }
                    if missing.is_empty() {
                        continue;
                    }
                    missing.sort_by_key(|&(column, row)| column.abs_diff(spot_cell.0).max(row.abs_diff(spot_cell.1)));
                    for (column, row) in missing {
                        if doc.render.predicting.len() >= PREDICT_JOBS {
                            break;
                        }
                        let (bx, by) = (column / PREDICT_BLOCK * PREDICT_BLOCK * tile, row / PREDICT_BLOCK * PREDICT_BLOCK * tile);
                        let block = [bx, by, (PREDICT_BLOCK * tile).min(full[0] - bx), (PREDICT_BLOCK * tile).min(full[1] - by)];
                        let key = PredictKey::Region(page, block);
                        if doc.render.predicting.contains_key(&key) {
                            continue;
                        }
                        doc.render.predicting.insert(key, now);
                        let _ = self.tx.send(Request::PredictRegion { generation: doc.generation, page, full, region: block });
                    }
                    // The nearer squares first; the further ones once they're done.
                    break;
                }

                // Then, once the view the zoom would land on is covered, the
                // whole page at the size it would be drawn at: the backdrop to
                // the squares, which on an overlay takes seconds on its own.
                let page_scale = render_scale(doc.sizes[page], deep, ppp, max_side);
                let key = PredictKey::Page(page, page_scale.to_bits());
                let have_page = doc.render.textures.get(&page).is_some_and(|t| t.complete && (t.scale - page_scale).abs() <= 1e-3)
                    || doc.render.spares.contains_key(&(page, page_scale.to_bits()));
                // The backdrop to those squares is a whole sheet at the
                // deepest zoom, which is worth having only once the page is
                // being looked at, not while it is an inch across.
                if !landing_only && !landing_missing && !have_page && doc.render.predicting.len() < PREDICT_JOBS && !doc.render.predicting.contains_key(&key) {
                    doc.render.predicting.insert(key, now);
                    let _ = self.tx.send(Request::PredictPage { generation: doc.generation, page, scale: page_scale });
                }
            }
        }

        // Let go of page images that have scrolled away: always keep the ones
        // asked for above, then the nearest others while they fit the budget.
        let mut others: Vec<(usize, usize)> =
            doc.render.textures.keys().map(|&p| (distance(p), p)).filter(|(d, _)| *d > 1 && *d <= 4).collect();
        others.sort_unstable();
        let mut kept: HashSet<usize> = distances.iter().filter_map(|(&p, &d)| (d <= 1).then_some(p)).collect();
        let mut bytes = 0;
        for (_, p) in others {
            let [w, h] = doc.render.textures[&p].handle.size();
            if bytes + w * h * 4 <= TEXTURE_BUDGET {
                bytes += w * h * 4;
                kept.insert(p);
            }
        }
        doc.render.textures.retain(|p, _| kept.contains(p) && !drawn_whole.contains(p));
        if let Some(gpu) = &self.gpu {
            gpu.keep_uploads_near(doc, first, last, &from_thumbnails);
        }
        self.pacer.mark("kept");
        doc.text.retain(|p, _| distance(*p) <= 12);
        doc.selectable.retain(|p| distance(p) <= 12);

        let painter = ui.painter();
        let screen_view = viewport.translate(origin.to_vec2());
        let crop_backdrop = (crop.is_some() && !signature_paused).then(|| ui.interact(screen_view, Id::unique("crop-backdrop"), Sense::click()));
        let page_shadow = Shadow { offset: [0, 2], blur: 12, spread: 0, color: Color32::from_black_alpha(34) };
        // Pages in view with nothing of their own on screen: paper with their
        // thumbnail stretched over it, standing in until something draws them.
        let mut stood_in_for = 0usize;
        self.blank_pages.clear();
        // A thumbnail drawn much bigger than it is stops being a picture of
        // the page and becomes a smear, which on a dense drawing reads as the
        // screen going dark, so it fades into the paper as it is stretched --
        // never dark, never blank either.
        let thumbnail_tint = |rect: Rect| {
            let stretch = rect.width() * ppp / crate::raster::THUMBNAIL_WIDTH as f32;
            let over = (stretch - MOST_THUMBNAIL_STRETCH) / (THUMBNAIL_FADED_AT - MOST_THUMBNAIL_STRETCH);
            let left = 1.0 - over.clamp(0.0, 1.0) * (1.0 - FAINTEST_THUMBNAIL);
            Color32::from_white_alpha((left * 255.0).round() as u8)
        };
        // What drawing the GPU's squares and thumbnails may do this frame: less
        // while the view moves, so it keeps up. A zoom counts as moving only in
        // the frames it changes in -- `ZOOM_SETTLE` is for pdfium, whose redraws
        // take seconds, and holding the GPU's squares back for it kept a zoom
        // from coming sharp for a third of a second longer than it needed to.
        let zooming = self.zoom_changed_at == now;
        let changing = moving || zooming || viewport.min.to_vec2() != self.scroll_offset;
        let mut budget = self.gpu.as_ref().map_or_else(|| gpu::DrawBudget::new(changing, 1.0), |gpu| gpu.budget(changing));
        // A moving view's frame also has to be ready for the next refresh,
        // after whatever else it has done: a frame that misses one shows the
        // last again, which reads as a stutter.
        if changing {
            budget = budget.until(self.pacer.drawing_deadline());
        }
        self.canvas.prepare(doc, layout, origin, content_w, screen_view, self.side_by_side);
        for (sheet, rect, clip) in self.canvas.regions() {
            self.page_rects.insert(sheet, rect);
            let mut layers = scratchpad::Layers { fonts: &mut self.text_fonts, gpu: self.gpu.as_ref(), drawings: &mut self.clipping.drawings, now, view: screen_view, settling };
            layers.paint(&painter.with_clip_rect(clip), doc, sheet, rect, &painting);
            if !(first..=last).contains(&sheet) {
                if let (Some(g), Some(s)) = (doc.sheet_geometry(sheet), selection.as_ref().filter(|s| Some(s.page) == doc.sheet_page(sheet))) {
                    reshape::paint_selection(&painter.with_clip_rect(clip), s, rect, &g, ctx.pointer_hover_pos());
                }
            }
        }
        for sheet in first..=last {
            let scale = layout.scales[sheet];
            let size = sizes[sheet] * scale;
            let rect = Rect::from_min_size(origin + vec2(layout.x(content_w, sheet), tops[sheet]), size);
            // Keyed by sheet: everything that hit-tests against a rectangle on
            // screen is asking where the user pointed, which is a place in the
            // column, not a place in the file.
            self.page_rects.insert(sheet, rect);
            let workspace = layout::workspace(rect, screen_view, sheet, n, self.side_by_side);
            let preview_area = if self.side_by_side { rect } else { screen_view };
            let turns = doc.sheet_turns(sheet);
            let geometry = doc.sheet_geometry(sheet);

            painter.add(page_shadow.as_shape(rect, CornerRadius::same(2)));

            let Some(page) = doc.sheet_page(sheet) else { continue };

            // While zooming, the old texture stretches to fit until the sharp
            // one arrives, which beats flashing a blank page.
            // A page the GPU draws whole is paper, with the GPU's drawing on it.
            // One shown from its thumbnail has neither.
            let whole = gpu::drawn_whole(doc, page) && !from_thumbnails.contains(&page);
            let texture: Option<TextureId> = doc.render.textures.get(&page).filter(|_| !whole && !from_thumbnails.contains(&page)).map(|t| t.handle.id());
            if whole || texture.is_some() || doc.render.thumbnails.contains_key(&page) {
                doc.render.save_previews.remove(&page);
            }
            match texture {
                Some(id) => {
                    arrange::image_turned(painter, rect, id, turns, Color32::WHITE);
                }
                None if whole => {
                    painter.rect_filled(rect, CornerRadius::same(0), Color32::WHITE);
                    // A heavy page is drawn into squares a few at a time, over
                    // its thumbnail, which shows until they're all there.
                    // Not an overlay's: its layers multiply, so a thumbnail of both
                    // under them would show through whatever the slider says.
                    if gpu::is_tiled(doc, page) && doc.overlay.is_none() {
                        let tint = thumbnail_tint(rect);
                        if let Some(thumbnail) = doc.render.thumbnails.get_mut(&page) {
                            thumbnail.used = now;
                            arrange::image_turned(painter, rect, thumbnail.handle.id(), turns, tint);
                        }
                    }
                }
                // A page put in since the file was opened is paper: there is
                // nothing of it in the file to draw, only what goes over it.
                None if !doc.in_file(page) => {
                    painter.rect_filled(rect, CornerRadius::same(0), Color32::WHITE);
                    painter.rect_stroke(rect, CornerRadius::same(0), Stroke::new(1.0, BORDER), StrokeKind::Inside);
                }
                None if doc.render.save_previews.contains_key(&page) => {
                    let (handle, saved_turns) = &doc.render.save_previews[&page];
                    arrange::image_turned(painter, rect, handle.id(), (saved_turns + turns) % 4, Color32::WHITE);
                }
                None => {
                    if !from_thumbnails.contains(&page) && !doc.render.tile_full.contains_key(&page) {
                        stood_in_for += 1;
                    }
                    painter.rect_filled(rect, CornerRadius::same(0), Color32::WHITE);
                    // Its thumbnail, until whatever draws it properly arrives:
                    // soft, but the page rather than a blank.
                    let tint = thumbnail_tint(rect);
                    match doc.render.thumbnails.get_mut(&page) {
                        Some(thumbnail) => {
                            thumbnail.used = now;
                            arrange::image_turned(painter, rect, thumbnail.handle.id(), turns, tint);
                        }
                        None => {
                            // Blank: nothing of the page at all.
                            self.blank_pages.push(page);
                            painter.text(rect.center(), Align2::CENTER_CENTER, format!("Page {}", page + 1), FontId::proportional(12.0), SUBTLE);
                        }
                    }
                }
            }
            // Squares drawn zoomed in, over the whole-page image.
            // Squares from other zooms stand in until this zoom's own arrive:
            // coarser ones first, sharper ones over them, this zoom's on top.
            // A square is a piece of the page as the file holds it, so on a
            // turned sheet it is placed where the turn puts it and drawn
            // turned with it.
            let detail: Vec<(TextureId, Rect)> = match doc.render.tile_full.get(&page).filter(|_| !whole) {
                Some(&full) => {
                    let mut pieces: Vec<(u32, TextureId, Rect)> = doc
                        .render.tiles
                        .iter()
                        .filter(|(key, _)| key.page == page && key.annotations == annotations_drawn(doc, page))
                        .map(|(key, tile)| (key.full[0], tile.handle.id(), tile_screen_rect(rect, key.full, key.column, key.row, turns)))
                        .filter(|(_, _, area)| area.intersects(screen_view))
                        .collect();
                    pieces.sort_by_key(|&(width, ..)| if width == full[0] { u32::MAX } else { width });
                    pieces.into_iter().map(|(_, id, area)| (id, area)).collect()
                }
                None => Vec::new(),
            };
            for &(id, area) in &detail {
                arrange::image_turned(painter, area, id, turns, Color32::WHITE);
            }
            painter.rect_stroke(rect, CornerRadius::same(0), Stroke::new(1.0, Color32::from_black_alpha(14)), StrokeKind::Outside);

            // Highlights and search matches tint what's under them, as a
            // highlighter does. Where the GPU draws over the page they go with
            // its drawing, over every shape; elsewhere they tint the page's
            // image. Outlines go over either.
            // A page shown from its thumbnail may keep its shapes for zooming in,
            // but the thumbnail is all there is room to show of it.
            let gpu_layer = self.gpu.as_ref().filter(|_| gpu::draws_over(doc, page) && !from_thumbnails.contains(&page));
            let mut marks: Vec<(Rect, Color32)> = Vec::new();
            let mut outlines: Vec<(Rect, Stroke)> = Vec::new();
            let mut mark = |area: Rect, colour: Color32| match gpu_layer {
                Some(_) => marks.push((area, colour)),
                None => paint_highlight(painter, texture, &detail, rect, area, colour, turns),
            };
            if let Some(g) = geometry {
                for e in doc.session.highlights().iter().filter(|e| e.hl.page == page) {
                    for q in &e.hl.quads {
                        let r = to_screen(rect, &g, q).intersect(rect);
                        if !r.is_positive() {
                            continue;
                        }
                        mark(r, to_color32(e.hl.color));
                        if picked_uids.contains(&e.uid) {
                            outlines.push((r.expand(1.0), Stroke::new(2.0, ACCENT)));
                        }
                    }
                }

                // Search matches, found by binary search since they're in page order.
                let hits = &self.search.hits;
                let from = hits.partition_point(|h| h.page < page);
                let to = hits.partition_point(|h| h.page <= page);
                for (i, hit) in hits.iter().enumerate().take(to).skip(from) {
                    let current = self.search.current == Some(i);
                    for q in &hit.quads {
                        let r = to_screen(rect, &g, q).intersect(rect);
                        if !r.is_positive() {
                            continue;
                        }
                        mark(r, if current { HIT_CURRENT } else { HIT });
                        if current {
                            outlines.push((r.expand(1.5), Stroke::new(2.0, HIT_OUTLINE)));
                        }
                    }
                }
            }
            if let Some(gpu) = gpu_layer {
                self.view_sharp &= gpu.paint_page(painter, doc, page, rect, scale, screen_view, &marks, turns, now, &mut budget);
            }
            for (area, stroke) in outlines {
                painter.rect_stroke(area, CornerRadius::same(2), stroke, StrokeKind::Outside);
            }
            // What's been erased shows as paper, over the page's drawing.
            if let Some(g) = geometry {
                clip::paint_erasures(painter, doc, page, rect, &g);
            }
            // The page's markups from the back of their layers to the front,
            // each run drawn by what paints that kind. Drawings made with the
            // older tools sit above clips, which are pictures laid on the page,
            // and below everything else.
            if let Some(g) = geometry {
                let band = painter.with_clip_rect(workspace);
                let preview_painter = if self.side_by_side { &band } else { painter };
                let painter = &band;
                let mut drawings_done = false;
                for (pass, items) in measure::stack_runs(doc, page) {
                    if pass != measure::Pass::Clips && !std::mem::replace(&mut drawings_done, true) {
                        paint_markups(painter, doc, page, rect, &g, &picked_uids);
                    }
                    match pass {
                        measure::Pass::Clips => clip::paint_clips(painter, self.gpu.as_ref(), &mut self.clipping.drawings, rect, &g, screen_view, individual, &picked_measures, now, &items, crop.and_then(|draft| draft.for_sheet(sheet)), doc.session.frame_art.as_deref()),
                        measure::Pass::Shapes => paint_measurements(painter, doc, page, rect, &g, &painting, &items),
                        measure::Pass::Text => {
                            text::paint_text_boxes(painter, &mut self.text_fonts, rect, &g, (sheet, doc.arrange.sheets().len()), individual, &picked_measures, self.text_editing.as_ref(), &items, settling);
                            self.text_fonts.paint_embeds(painter, rect, &g, &items, doc.session.frame_art.as_deref(), self.gpu.as_ref(), &mut self.clipping.drawings, now);
                        }
                    }
                }
                if !drawings_done {
                    paint_markups(painter, doc, page, rect, &g, &picked_uids);
                }
                if let Some(Drag::Markup { markup, sheet: owner }) = &self.drag {
                    if *owner == sheet { markups::paint_shape(preview_painter, rect, &g, scale, markup); }
                }
                paint_placing(preview_painter, doc, page, rect, &g, &painting);
            }
            if let Some(g) = geometry {
                pins::paint(painter, doc, page, rect, &g, self.pins.selected.as_deref());
            }
            if let (Some(g), Some(selection)) = (geometry, selection.as_ref().filter(|s| s.page == page)) {
                let clipped;
                let handles = if self.side_by_side {
                    clipped = painter.with_clip_rect(rect);
                    &clipped
                } else { painter };
                reshape::paint_selection(handles, selection, rect, &g, ctx.pointer_hover_pos());
            }
            if let (Some(g), Some(draft)) = (geometry, crop) {
                draft.paint(painter, sheet, rect, &g);
            }
            if let (Some(g), Some(line)) = (geometry, calibrating.filter(|(on, ..)| *on == sheet)) {
                let scale = page_scale(doc, page);
                paint_calibration(painter, line, scale, rect, &g);
            }

            if let Some(g) = geometry {
                if let Some(chars) = doc.selectable_text(page) {
                    for (_, range) in segments.iter().filter(|(s, _)| *s == sheet) {
                        for band in selection::bands(&chars, range.clone()) {
                            painter.rect_filled(to_screen(rect, &g, &band), CornerRadius::same(0), SELECTION);
                        }
                    }
                }

                if self.drag.is_none() && self.text_tool == Some(true) {
                    if let Some((tip_sheet, tip)) = self.callout_placing {
                        if tip_sheet == sheet {
                            if let Some(pointer) = ui.ctx().pointer_hover_pos().filter(|p| preview_area.contains(*p)) {
                                let end = g.from_view((pointer.x - rect.left()) / rect.width(), (pointer.y - rect.top()) / rect.height());
                                text::paint_text_drag(painter, rect, &g, tip, end, true);
                            }
                        }
                    }
                }
                if let Some(Drag::PutText { sheet: box_sheet, start, end, arrow, control }) = self.drag {
                    if box_sheet == sheet {
                        text::paint_text_drag_with_control(painter, rect, &g, start, end, arrow, control);
                    }
                }
                // The Clip tool's box.
                if let Some(Drag::Clip { sheet: box_sheet, start, end }) = self.drag {
                    if box_sheet == sheet {
                        clip::paint_clip_box(painter, rect, &g, start, end);
                    }
                }
                if let Some((_, points)) = clip_preview.as_ref().filter(|(on, _)| *on == sheet) {
                    clip::paint_clip_outline(painter, rect, &g, points, None);
                    ctx.request_repaint();
                }

                // The box being drawn, with Ctrl held.
                if let Some(Drag::Box { sheet: box_sheet, start, end }) = self.drag {
                    if box_sheet == sheet {
                        let area = to_screen(rect, &g, &box_between(start, end));
                        painter.rect_filled(area, CornerRadius::same(0), ACCENT.gamma_multiply(0.06));
                        painter.rect_stroke(area, CornerRadius::same(0), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
                    }
                }

                // The Select tool's box. Dragged rightwards it takes only
                // what is wholly inside, and is drawn solid; leftwards it
                // takes whatever it touches, and is drawn dashed, the way a
                // net catches more than a frame.
                if let Some(Drag::Pick { sheet: box_sheet, start, end, .. }) = self.drag {
                    if box_sheet == sheet {
                        let at = |(x, y): (f32, f32)| {
                            let (fx, fy) = g.to_view(x, y);
                            pos2(rect.min.x + fx * rect.width(), rect.min.y + fy * rect.height())
                        };
                        let (from, to) = (at(start), at(end));
                        let area = Rect::from_two_pos(from, to);
                        let stroke = Stroke::new(1.0, ACCENT);
                        match picked::BoxRule::of_drag(from, to) {
                            picked::BoxRule::Inside => {
                                painter.rect_filled(area, CornerRadius::same(0), ACCENT.gamma_multiply(0.08));
                                painter.rect_stroke(area, CornerRadius::same(0), stroke, StrokeKind::Inside);
                            }
                            picked::BoxRule::Touching => {
                                painter.rect_filled(area, CornerRadius::same(0), ACCENT.gamma_multiply(0.04));
                                let ring = [area.left_top(), area.right_top(), area.right_bottom(), area.left_bottom(), area.left_top()];
                                painter.extend(Shape::dashed_line(&ring, stroke, 5.0, 3.0));
                            }
                        }
                    }
                }
            }

            if let Some(geometry) = geometry {
                self.signatures.placement.page(ui, signatures::Binding { generation: doc.generation, file: doc.snapshot.file() },
                    page, sheet, rect, geometry, !signature_paused && !doc.session.is_signature_read_only(), &signature_caption);
            }
            if !busy && !signature_placing && !signature_modal && !signature_signing {
                // The page itself remains the coordinate reference. Document content
                // tools still operate only on real paper, not on working notes.
                let area = if highlighting || self.pins.placing || self.clipping.tool.is_some() { rect } else { workspace };
                let response = ui.interact(area, Id::new(("page", sheet)), Sense::click_and_drag());
                let hovered = response.hover_pos().zip(geometry).map(|(pos, g)| (pos, g, to_pdf(rect, &g, pos)));
                let local = hovered.filter(|_| crop.is_none()).and_then(|(_, _, point)| picked::select_hit(doc, page, rect, point, sizes[sheet].x / rect.width(), selection.as_ref()));
                // A gesture belongs to the artwork under the press, even when
                // its owner is above or below the current input band.
                let crossing = |pos| {
                    if !selecting || crop.is_some() || rect.contains(pos) { return None; }
                    self.canvas.hit(doc, pos, selection.as_ref())
                };
                let spill = hovered.filter(|_| local.is_none()).and_then(|(pos, ..)| crossing(pos));
                let hit = local.or(spill.map(|(_, h)| h));
                let owner = spill.map_or(sheet, |(s, _)| s);
                if let Some((pos, g, (px, py))) = hovered {
                    let over_highlight =
                        doc.session.highlights().iter().any(|e| e.hl.page == page && e.hl.quads.iter().any(|q| q.contains(px, py)));
                    let over_text = doc.selectable_text(page)
                        .is_some_and(|chars| chars.iter().any(|c| c.bounds.is_some_and(|b| b.contains(px, py))));
                    if crop.is_some() {
                        // Crop bars supply their own cursor after the page rects are known.
                    } else if self.tool.is_some() || self.measure_tool.is_some() || self.clipping.tool.is_some() || self.text_tool.is_some() || self.pins.placing {
                        ctx.set_cursor_icon(CursorIcon::Crosshair);
                    } else if highlighting {
                        // The highlighter reads the page as text: Ctrl held
                        // for a box, and a highlight already there opens.
                        if ctx.input(|i| i.modifiers.command) {
                            ctx.set_cursor_icon(CursorIcon::Crosshair);
                        } else if over_highlight {
                            ctx.set_cursor_icon(CursorIcon::PointingHand);
                        } else if over_text {
                            ctx.set_cursor_icon(CursorIcon::Text);
                        }
                    } else if doc.session.pins().iter().any(|pin| {
                        let (x, y) = g.to_view(pin.position[0], pin.position[1]);
                        pin.page == page && doc.session.layers().is_visible(pin.layer) && !doc.session.layers().is_locked(pin.layer)
                            && pins::marker_rect(rect.min + vec2(x * rect.width(), y * rect.height())).contains(pos)
                    }) {
                        ctx.set_cursor_icon(CursorIcon::Grab);
                    } else if let Some(hit) = hit {
                        let cursor = match hit {
                            SelectHit::Tip(id) | SelectHit::Measure(id, _)
                                if doc.session.measures().get(id).is_some_and(|m| m.group_id.is_some()) => {
                                    if picked::editable_group(&doc.session, id).is_some() { CursorIcon::Move } else { CursorIcon::Default }
                                }
                            SelectHit::Tip(_) => CursorIcon::Grab,
                            SelectHit::Measure(id, _) if whole_count == Some(id) => CursorIcon::Move,
                            SelectHit::Measure(id, hit) => {
                                let clip = doc.session.measures().get(id).is_some_and(|m| matches!(m.kind, markup_model::MarkupKind::Clip | markup_model::MarkupKind::Text | markup_model::MarkupKind::Box | markup_model::MarkupKind::Ellipse | markup_model::MarkupKind::Pen));
                                match hit {
                                    markup_model::Hit::Vertex { .. } if clip => CursorIcon::ResizeNwSe,
                                    markup_model::Hit::Vertex { .. } | markup_model::Hit::Midpoint { .. } if !clip => CursorIcon::Grab,
                                    _ => CursorIcon::Move,
                                }
                            }
                            SelectHit::GroupBody(_) => CursorIcon::Move,
                            SelectHit::Drawing(_) | SelectHit::Note(_) => CursorIcon::PointingHand,
                        };
                        ctx.set_cursor_icon(cursor);
                    }
                }
                // Only the left button selects text or opens a highlight; the
                // middle button is for moving the document.
                if response.drag_started_by(egui::PointerButton::Primary) {
                    drag_start = ctx.input(|i| i.pointer.press_origin()).map(|pos| {
                        let source = crossing(pos).filter(|_| geometry.is_some_and(|g| {
                            picked::select_hit(doc, page, rect, to_pdf(rect, &g, pos), 1. / scale, selection.as_ref()).is_none()
                        }));
                        (source.map_or(sheet, |(s, _)| s), pos)
                    });
                }
                if response.clicked_by(egui::PointerButton::Primary) {
                    clicked = response.interact_pointer_pos().map(|pos| (owner, pos));
                }
                // A measurement's point lands where the button goes down, not
                // where it comes up: a click that slips a pixel is a drag as
                // far as the interface is concerned, and would place nothing.
                // Only the page the press landed on sets this. The pressed
                // flag is the pointer's, not this page's, so it is true for
                // every page in the loop: assigning unconditionally let a
                // later page overwrite the press with its own `None`, and the
                // press was lost whenever the one pressed wasn't drawn last.
                // Zoomed in that is nearly always the only page in view;
                // zoomed out it nearly never is, which is why drawing and
                // measuring stopped working as the view was pulled back.
                if ctx.input(|i| i.pointer.primary_pressed()) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        pressed = Some((owner, pos));
                        // Pressing a sheet is how you say which page you mean.
                        if crop.is_none() { self.picked_page = Some(owner); }
                    }
                }
                // Use the same hit as hover and drag, including the group
                // fallback only when no real markup occupies that spot.
                let target = match hit {
                    Some(SelectHit::Tip(id) | SelectHit::Measure(id, _)) => context::Target::Measurement(id),
                    Some(SelectHit::Drawing(uid)) => context::Target::Drawing(uid),
                    Some(SelectHit::GroupBody(_)) => context::Target::Picked,
                    Some(SelectHit::Note(_)) | None => context::Target::Page,
                };
                // One of several picked out speaks for them all.
                let target = match target {
                    context::Target::Measurement(id) if picked.len() > 1 && picked.contains(&RowId::Measure(id)) => context::Target::Picked,
                    context::Target::Drawing(uid) if picked.len() > 1 && picked.contains(&RowId::Drawing(uid)) => context::Target::Picked,
                    other => other,
                };
                // While the menu is open the pointer has left whatever was
                // clicked -- it is on its way to the menu -- so the hit test
                // says the bare page and the menu would close under it. What
                // the right-click landed on is remembered until it closes.
                let mut target = target;
                if response.secondary_clicked() {
                    // A right-click can also be the first press on a group.
                    // Do not expose single-member actions for it.
                    if let context::Target::Measurement(id) = target {
                        let members = doc.session.group_members(id);
                        if !members.is_empty() {
                            if doc.session.ungroup_command(&members).is_some() {
                                context_pick = Some(members.into_iter().map(RowId::Measure).collect::<Vec<_>>());
                                target = context::Target::Picked;
                            } else {
                                target = context::Target::Page;
                            }
                        }
                    }
                    self.align_key = hit.map(SelectHit::row);
                    right_clicked = Some((page, target));
                }
                let target = match (response.context_menu_opened(), remembered) {
                    (true, Some((on, was))) if on == page => was,
                    _ => target,
                };
                if response.double_clicked_by(egui::PointerButton::Primary)
                    || (self.measure_tool == Some(MeasureTool::Split) && response.triple_clicked_by(egui::PointerButton::Primary))
                {
                    double_clicked = true;
                }
                if crop.is_none() && !self.clipping.crop_capture {
                    context_menus.push((response, target, owner));
                }
            }

            // Oversized pages say how they're shown, and switch between shrunk
            // and actual size. Registered after the page, so it gets the click.
            if sizes[sheet].x > doc.usual_size.x * OVERSIZED {
                let label = if shrink_wide {
                    format!("Shrunk to fit, {:.0}%  ·  Show actual size", scale * 100.0)
                } else {
                    "Actual size  ·  Shrink to fit".to_owned()
                };
                if size_badge(ui, rect, page, &label).clicked() {
                    toggle_shrink = true;
                }
            }
        }

        self.pacer.mark("sheets");
        // Thumbnails get what the pages in view left of the frame.
        if let Some(gpu) = &self.gpu {
            gpu.advance_thumbnails(doc, &mut budget);
            gpu.trim_tiles(doc, now);
        }
        self.pacer.mark("thumbnails");
        self.view_stood_in = stood_in_for > 0;
        // A still view whose drawing is under way: its frames aren't held to
        // the display's refreshes (`App::ui`).
        self.filling = !changing && budget.drew();
        // Resolve dynamic menu items after releasing the mutable document
        // borrow: image actions depend on both the session and window state.
        if let Some(doc) = self.doc.as_ref() {
            for (response, target, sheet) in context_menus {
                let mut items = target.items_for(self);
            if let context::Target::Measurement(id) = target {
                let count = picked::editable_count_len(&doc.session, id);
                if count > 1 {
                    items.insert(0, context::Item { label: "Select all count items", action: context::Action::SelectAllCountItems(id), apart: false });
                }
                if count > 0 {
                    items.insert(0, context::Item { label: "Continue count", action: context::Action::ContinueCount(id), apart: false });
                }
            }
            if super::count_from_markup::can_create(&doc.session, target, context_pick.as_deref().unwrap_or(&picked)) {
                items.insert(0, context::Item { label: "Create a count tool…", action: context::Action::CreateCountTool(target), apart: false });
            }
                if items.is_empty() { continue; }
                response.context_menu(|ui| {
                    ui.set_min_width(190.0);
                    let rows = context_pick.as_deref().unwrap_or(&picked);
                    if let Some(plan) = align::Plan::for_target(doc, sheet, target, rows, self.align_key) {
                        if let Some(command) = plan.menu(ui, &doc.session, response.secondary_clicked()) {
                            alignment = Some(command);
                        }
                    }
                    let grouping = (target == context::Target::Picked).then(|| {
                        context::picked_group_item(&doc.session, context_pick.as_deref().unwrap_or(&picked))
                    }).flatten();
                    for item in grouping.into_iter().chain(items) {
                        if item.apart {
                            ui.separator();
                        }
                        let button = egui::Button::new(item.label);
                        let button = match item.action {
                            context::Action::Group => button.shortcut_text("Ctrl+G"),
                            context::Action::Ungroup => button.shortcut_text("Ctrl+Shift+G"),
                            _ => button,
                        };
                        if ui.add(button).clicked() {
                            chose = Some(item.action);
                            ui.close();
                        }
                        // Layers come from the document, not the static items.
                        if item.label == "Send to back" && matches!(target, context::Target::Measurement(_) | context::Target::Picked) {
                            ui.menu_button("Move to layer", |ui| {
                                for (layer, depth) in doc.session.layers().top_first() {
                                    let label = format!("{}{}", "    ".repeat(depth), layer.name);
                                    if ui.button(label).clicked() {
                                        chose = Some(context::Action::MoveTo(target, Some(layer.id)));
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                if ui.button("New layer…").clicked() {
                                    chose = Some(context::Action::MoveTo(target, None));
                                    ui.close();
                                }
                            });
                        }
                    }
                });
            }
        }
        if let (Some(command), Some(doc)) = (alignment, self.doc.as_mut()) {
            doc.session.apply(command);
        }
        if let Some(rows) = context_pick { self.pick(&rows); }
        if right_clicked.is_some() {
            self.context_target = right_clicked;
        }
        if let Some(action) = chose {
            self.act_on_context(action);
        }
        if toggle_shrink {
            self.set_shrink_wide(!shrink_wide);
        }
        if signature_placing {
            self.cancel_curve_press();
            self.signatures.placement.finish_frame(ui);
            return; // This drag must never be delivered to annotation tools.
        }
        let crop_click = clicked.map(|(sheet, pos)| (Some(sheet), pos)).or_else(|| {
            let response = crop_backdrop.filter(|r| r.clicked_by(egui::PointerButton::Primary))?;
            response.interact_pointer_pos().map(|pos| (None, pos))
        });
        if self.crop_input(&ctx, pressed.filter(|_| focused), crop_click.filter(|_| focused)) { return; }
        // A press on the page away from the box being typed into closes it.
        // With a text tool in hand that's all it does: it doesn't go on to
        // put another box down.
        if let (Some((_, pos)), Some(editing)) = (pressed, self.text_editing.as_ref()) {
            if !editing.screen.contains(pos) {
                self.finish_text_edit();
                self.text_closed = self.text_tool.is_some();
            }
        }
        // Keep a multi-click drawing on its starting sheet while crossing
        // the gray canvas. A click on actual paper still addresses that paper.
        if !self.side_by_side {
            let owner = self.callout_placing.map(|(s, _)| s).or_else(|| {
                let placing = self.placing.as_ref()?;
                self.doc.as_ref()?.first_sheet_showing(placing.page)
            });
            if let Some(owner) = owner.filter(|s| self.page_rects.contains_key(s)) {
                for (sheet, pos) in [&mut pressed, &mut drag_start, &mut clicked].into_iter().flatten() {
                    if !self.page_rects[sheet].contains(*pos) { *sheet = owner; }
                }
            }
        }
        // Handles may lie outside the shape itself on another input band.
        if selecting && selection.is_some() {
            for (owner, _, clip) in self.canvas.regions() {
                for (sheet, pos) in [&mut pressed, &mut drag_start, &mut clicked].into_iter().flatten() {
                    if clip.contains(*pos) && self.handle_at(owner, *pos).is_some() { *sheet = owner; }
                }
            }
        }
        // Over a handle of the frame, the pointer says what it does.
        if self.drag.is_none() {
            if let Some(pos) = ctx.pointer_hover_pos() {
                let on_handle = selection.as_ref().is_some_and(|selection| self.page_rects.iter().any(|(&sheet, rect)| {
                    (!self.side_by_side || rect.contains(pos)) && self.doc.as_ref().and_then(|d| d.sheet_page(sheet)) == Some(selection.page)
                        && self.handle_cursor(&ctx, sheet, pos)
                }));
                if on_handle && selection.as_ref().is_some_and(|s| s.turning) {
                    reshape::paint_turn_pointer(&ctx, pos);
                }
            }
        }
        let ctrl = ctx.input(|i| i.modifiers.command);
        if let Some((sheet, pos)) = pressed.filter(|_| self.selecting()) {
            // The Select tool picks out what is under a press whether or not
            // it goes on to become a drag, so a drag moves what it landed on.
            // Taking hold of a corner waits for the drag to start.
            if let Some(pin) = self.pin_at(sheet, pos) { self.pick_pin(pin); }
            else { self.press_to_pick(sheet, pos, ctrl); }
        }
        if ctx.input(|i| i.pointer.primary_pressed()) {
            self.curve_capture = false;
            self.cancel_curve_press();
            self.cancel_clip_curve_press();
            self.clipping.curve_capture = false;
        }
        if busy || signature_modal || signature_signing {
            self.cancel_curve_press();
        }
        let clip_curve_started = focused && pressed.is_some_and(|(sheet, _)| self.start_clip_curve_press(sheet));
        self.clipping.curve_capture |= clip_curve_started;
        let clip_curve_input = self.clipping.curve_capture;
        let curve_started = focused && !clip_curve_input && pressed.is_some_and(|(sheet, _)| self.start_curve_press(sheet));
        let curve_input = self.curve_capture;
        if let Some((sheet, pos)) = drag_start.filter(|_| focused && !curve_input && !clip_curve_input) {
            if self.selecting() && self.pin_at(sheet, pos).is_some() {
                self.start_pin_drag(sheet, pos);
            } else {
                match self.drag_starts(ctrl) {
                    DragStart::Nothing => {
                        if matches!(self.measure_tool, Some(MeasureTool::Area | MeasureTool::Polygon | MeasureTool::Cutout)) {
                            let page = self.doc.as_ref().and_then(|doc| doc.sheet_page(sheet));
                            let start = self.placing.as_ref().and_then(|placing| {
                                (Some(placing.page) == page && placing.points.len() == 1).then_some(placing.points[0])
                            });
                            if let Some(start) = start {
                                self.drag = Some(Drag::AreaRectangle { sheet, start, end: start });
                            }
                        }
                    }
                    DragStart::Draw => {
                        if measure::curved_draw_kind(self.tool).is_some() {
                            self.placing = None;
                        }
                        self.start_markup(sheet, pos);
                    }
                    DragStart::TextBox => {
                        if let Some(point) = self.pdf_point(sheet, pos) {
                            self.drag = Some(Drag::Box { sheet, start: point, end: point });
                            self.popup = None;
                        }
                    }
                    DragStart::FollowText => {
                        if let Some(caret) = self.caret_for(sheet, pos) {
                            self.drag = Some(Drag::Text { anchor: (sheet, caret), focus: (sheet, caret) });
                            self.popup = None;
                        }
                    }
                    DragStart::Select => self.start_select_drag(sheet, pos, ctrl),
                    DragStart::Clip => self.start_clip(sheet, pos),
                    DragStart::PutText if std::mem::take(&mut self.text_closed) => {}
                    DragStart::PutText => self.start_text(sheet, pos, ctrl),
                }
            }
        }
        if self.drag.is_some() {
            self.update_drag(ui);
        }
        self.paint_snap(ui);
        if clip_curve_input {
            self.update_clip_curve_press(clip_curve_started);
            self.clipping.curve_capture = ctx.input(|i| i.pointer.primary_down() && i.focused);
        } else if curve_input {
            self.update_curve_press(curve_started, double_clicked, clicked);
            self.curve_capture = ctx.input(|i| i.pointer.primary_down() && i.focused);
        } else if self.measure_tool == Some(MeasureTool::Split) {
            // Place on press even if the gesture becomes a drag. Only the
            // double-click finish waits for egui's release notification.
            if let Some((sheet, pos)) = pressed.filter(|_| focused) {
                self.split_press(sheet, pos);
            }
            if focused && double_clicked && clicked.is_some() {
                self.split_double_click();
            }
        } else if let Some((sheet, pos)) = pressed.filter(|_| self.measure_tool.is_some_and(|t| t.kind().is_some())) {
            self.measure_click(sheet, pos, double_clicked);
        } else if let Some((sheet, pos)) = pressed.filter(|_| self.measure_tool.is_some()) {
            // Calibrating or checking: the first press puts an end down, the
            // next draws the line, and dragging between them does both.
            self.start_calibration(sheet, pos);
        } else if let Some((sheet, pos)) = clicked {
            if self.pins.placing {
                self.place_pin(sheet, pos);
            } else if let Some(pin) = self.pin_at(sheet, pos).filter(|_| self.selecting()) {
                self.pick_pin(pin);
            } else if self.selecting() {
                // Double-click only the top hit, never a handle or a member
                // of a group. Text is opened for typing; pictures for cropping.
                let edit = (double_clicked && !ctrl && self.handle_at(sheet, pos).is_none()).then(|| self.select_at(sheet, pos)).flatten();
                match edit {
                    Some(SelectHit::Measure(id, _)) if !self.is_grouped_markup(id) && self.text_box_at(sheet, pos) == Some(id) => self.open_text_editor(id, Some(sheet), true),
                    Some(SelectHit::Measure(id, _)) if self.doc.as_ref().is_some_and(|doc| picked::can_select_count(&doc.session, id)) => self.select_all_count_items(id),
                    Some(SelectHit::Measure(id, hit)) if focused && !matches!(hit, markup_model::Hit::Vertex { .. }) && self.can_crop(id) => {
                        self.current_page = sheet;
                        self.start_crop(id);
                    }
                    _ => {
                        self.click_to_pick(sheet, pos, ctrl);
                        if !ctrl && self.prefs.dock.is_visible(dock::Tab::Markdown) {
                            if let [RowId::Measure(id)] = self.picked_rows().as_slice() {
                                if self.doc.as_ref().and_then(|d| d.session.measures().get(*id)).and_then(markup_model::story::words).is_some() && !self.is_grouped_markup(*id) {
                                    self.open_text_editor(*id, None, false);
                                }
                            }
                        }
                    }
                }
            } else if self.clipping.tool.is_some() {
                // Clicks go round a polygon; a drag draws a box instead.
                self.clip_click(sheet, pos);
            } else if let Some(arrow) = self.text_tool {
                // A click puts a box down a usual size; one being typed
                // into is closed by it instead.
                if std::mem::take(&mut self.text_closed) {
                    // The press closed one being typed into.
                } else {
                    self.click_text(sheet, pos, arrow);
                }
            } else if measure::curved_draw_kind(self.tool).is_some() {
                self.click_draw_anchor(sheet, pos);
            } else if !self.measure_tool.is_some_and(|t| t.kind().is_some()) {
                self.click_page(sheet, pos);
            }
        }
        // Let go without a click or a drag coming of it, the press is spent.
        if !ctx.input(|i| i.pointer.primary_down()) {
            self.text_closed = false;
        }
    }
}

#[cfg(test)]
mod zoom_scroll_tests {
    use super::*;

    #[test]
    fn zoom_at_document_end_does_not_spring_back_after_the_zoom_frame() {
        let ctx = egui::Context::default();
        // A 10-page stack, at the bottom, then zoomed to 200% around a point
        // 200 px below the viewport top. Check the idle frame too: the spring
        // updates persisted state *after* laying out the zoom frame's content.
        let bottom = 10_000.0 - 600.0;
        let anchored_offset = (bottom + 200.0) * 2.0 - 200.0;
        for (height, offset, anchored, expected) in [
            (10_000.0, None, false, 0.0),
            (10_000.0, Some(bottom), false, bottom),
            (20_000.0, Some(anchored_offset), true, anchored_offset),
            (20_000.0, None, false, anchored_offset),
        ] {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)));
            let mut frame = ctx.run_ui(input, |ui| {
                let mut area = egui::ScrollArea::vertical().content_margin(0.0);
                if let Some(y) = offset { area = area.vertical_scroll_offset(y); }
                let output = with_zoom_scroll(ui, anchored, |ui| area.show_viewport(ui, |ui, viewport| {
                    ui.set_height(height);
                    assert!((viewport.min.y - expected).abs() < 1.0);
                }));
                assert!((output.state.clamped_offset().y - expected).abs() < 1.0);
            });
            frame.textures_delta.clear();
        }
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;

    #[test]
    fn rotated_highlights_sample_the_content_beneath_them_including_edge_tiles() {
        let ctx = egui::Context::default();
        let full = [crate::raster::TILE + 137, crate::raster::TILE * 2 + 91];
        for turns in 0..4 {
            let size = vec2(full[0] as f32, full[1] as f32);
            let size = if turns % 2 == 1 { vec2(size.y, size.x) } else { size };
            let page = Rect::from_min_size(pos2(40.0, 65.0), size * 0.5);
            let tile = tile_screen_rect(page, full, 1, 2, turns);
            let region = Rect::from_min_max(
                tile.min + tile.size() * 0.2,
                tile.min + tile.size() * 0.7,
            );
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let painter = ui.ctx().layer_painter(egui::LayerId::background());
                paint_highlight(&painter, Some(TextureId::User(1)), &[(TextureId::User(2), tile)], page, region, Color32::YELLOW, turns);
            });
            output.textures_delta.clear();
            let meshes: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            }).collect();
            assert_eq!(meshes.len(), 2);
            for vertex in &meshes[0].vertices {
                let tile_vertex = meshes[1].vertices.iter().find(|v| v.pos == vertex.pos).unwrap();
                // Tile (1, 2) is a partial tile at the lower-right of the source.
                let source = vec2(crate::raster::TILE as f32, (crate::raster::TILE * 2) as f32)
                    + tile_vertex.uv.to_vec2() * vec2(137.0, 91.0);
                let whole = vertex.uv.to_vec2() * vec2(full[0] as f32, full[1] as f32);
                assert!((source - whole).length() < 0.001, "turn {turns}: tile and page tint different content");
            }
            // Clockwise: the screen's top-left samples toward the source's bottom-left.
            if turns == 1 {
                let uv = meshes[1].vertices[0].uv;
                assert!((uv.x - 0.2).abs() < 0.0001 && (uv.y - 0.8).abs() < 0.0001);
            }
        }
    }

    /// Going out to the sheet and back again is where you started, whatever
    /// the turn. Everything that places a square, a highlight or a pointer on
    /// a turned sheet rests on these two agreeing.
    #[test]
    fn a_spot_carried_round_and_back_is_where_it_started() {
        for turns in 0..4 {
            for &(u, v) in &[(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.25, 0.75), (0.5, 0.5)] {
                let (fx, fy) = page_to_sheet(u, v, turns);
                let (back_u, back_v) = sheet_to_page(fx, fy, turns);
                assert!(
                    (back_u - u).abs() < 1e-6 && (back_v - v).abs() < 1e-6,
                    "turn {turns}: ({u}, {v}) came back as ({back_u}, {back_v})"
                );
            }
        }
    }

    /// A quarter-turn clockwise puts the page's top-left corner at the top
    /// right of the sheet, and carries the rest round after it.
    #[test]
    fn a_quarter_turn_clockwise_sends_the_top_left_corner_to_the_top_right() {
        assert_eq!(page_to_sheet(0.0, 0.0, 1), (1.0, 0.0));
        assert_eq!(page_to_sheet(1.0, 0.0, 1), (1.0, 1.0));
        assert_eq!(page_to_sheet(1.0, 1.0, 1), (0.0, 1.0));
        assert_eq!(page_to_sheet(0.0, 1.0, 1), (0.0, 0.0));
        // ...and four of them is where it started.
        for &(u, v) in &[(0.0, 0.0), (0.3, 0.8)] {
            assert_eq!(page_to_sheet(u, v, 4), (u, v));
        }
    }

    /// The squares covering the view on a turned sheet are the squares of the
    /// page that are really under it -- the top of a sheet turned clockwise is
    /// the page's left-hand edge.
    #[test]
    fn the_view_of_a_turned_sheet_asks_for_the_part_of_the_page_under_it() {
        // A sheet 400 wide and 200 tall on screen, showing a page whose own
        // pixels are 200 across and 400 down: turned a quarter clockwise.
        let sheet = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        let full = [200, 400];
        // The left half of the sheet as drawn.
        let left_half = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 200.0));
        let [x, y, w, h] = visible_page_pixels(sheet, left_half, full, 1);
        // Turned clockwise the page's bottom edge becomes the sheet's left, so
        // the sheet's left-hand half is the lower half of the page -- which in
        // the page's own pixels, counted downwards, is its second half.
        assert_eq!([x, y, w, h], [0, 200, 200, 200], "the left of a clockwise sheet is the bottom of its page");
        // Unturned, the same strip is the page's own left-hand half.
        let [x, y, w, h] = visible_page_pixels(sheet, left_half, full, 0);
        assert_eq!([x, y, w, h], [0, 0, 100, 400], "unturned, the left of the sheet is the left of the page");
    }

    /// A square lands on screen where its part of the page is once the sheet
    /// is turned, not where it would sit unturned.
    #[test]
    fn a_square_lands_where_the_turn_puts_it() {
        let sheet = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        // One square covering the whole page fills the sheet, turned or not.
        assert_eq!(tile_screen_rect(sheet, [crate::raster::TILE, crate::raster::TILE], 0, 0, 1), sheet);
        assert_eq!(tile_screen_rect(sheet, [crate::raster::TILE, crate::raster::TILE], 0, 0, 0), sheet);
    }
}
