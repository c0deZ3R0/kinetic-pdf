//! Pages drawn on the GPU (crates/gpu-lines): whole, or just their
//! annotations over pdfium's drawing of the page without them.
//!
//! pdfium draws on the CPU, and a dense drawing or a markup overlay of stamps
//! takes it a second or more at every zoom. Instead a thread reads each page
//! into shapes as the page is wanted. A page the GPU can draw entirely, within
//! `whole_page_most`, is drawn whole: pdfium draws nothing of it, and it's sharp
//! at any zoom with nothing to draw again. Otherwise, if the GPU can draw all
//! the page's annotations, pdfium draws the page without them and they're
//! painted over it. Anything else is left to pdfium, as is every page on a
//! machine drawing OpenGL in software, or with `KINETIC_PDF_GPU=0`.
//! Placed clips share one upload per drawing; the visible crop is draw state.
//!
//! PATH: src/app/gpu.rs
//! CONSUMED BY: the viewer, page thumbnails, and document overlays

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{self, Color32, Rect, Vec2};
use eframe::{egui_glow, glow};
use gpu_lines::{annotation_shapes, cost, lopdf, page_shapes_unless, Canvas, CanvasBatch, CanvasPool, Mark, PendingImage, Prepared, Progress, Renderer, Shapes, Upload, MOST_IMAGE_DENSITY, STOPPED};
pub(super) use gpu_lines::Uploaded;

use super::{App, Doc};
use crate::cache::Cache;
use crate::worker::{trace, Wanted};
use markup_model::{Pt, SnapIndex};

/// Curves are flattened to within this many points.
const TOLERANCE: f32 = 0.05;

/// Seconds a page waits for its shapes before pdfium draws it after all,
/// counted from when the page was first wanted rather than from when the
/// reader got to it. Most pages are read in 20-40 ms; the heaviest drawing
/// sheet measured takes 266 ms, and waiting that long for it held the first
/// page of a drawing set off the screen, so pdfium draws meanwhile and the
/// shapes replace its drawing when they arrive.
pub(super) const SHAPES_WAIT: f64 = 0.15;

/// A page whose shapes would take more GPU memory than this -- one of large
/// photos, say -- isn't drawn whole on the GPU: a sixteenth of the memory
/// free when the app started, from 256 MB to 1 GB (`whole_page_most_for`).
fn whole_page_most() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| whole_page_most_for(crate::pool::free_memory()))
}

/// The most a page's shapes may take with `free` bytes of memory free. A
/// driver keeps copies of its own, so a page costs the process a few times
/// its shapes. Pages of a million tiny outlined triangles come to 280 MB: at
/// a flat 256 MB they went to pdfium, which took 14 s to draw one, where the
/// GPU draws it in 8 ms.
fn whole_page_most_for(free: u64) -> usize {
    const MB: u64 = 1024 * 1024;
    (free / 16).clamp(256 * MB, 1024 * MB) as usize
}

/// GPU memory for shapes of pages away from the view, past which the farthest
/// are let go: as much as one page may take (`whole_page_most`), so the
/// biggest page there is can still be kept. On a machine without a graphics
/// card of its own this is taken from the computer's memory, and the driver
/// keeps copies of its own.
fn upload_budget() -> usize {
    whole_page_most()
}

/// Pages either side of the view whose shapes always stay uploaded.
const KEEP_NEAR: usize = 1;

/// Milliseconds a megabyte of a page's shapes takes to come back from the
/// cache, unsqueezed and read: a civil drawing sheet's 84 MB came back in
/// 382 ms, and 22 MB of another in 123 ms.
const RESTORE_MS_PER_MB: f64 = 5.0;

/// Whether shapes of `bytes` that took `took` milliseconds to read are worth
/// keeping in the cache: if reading them back would be quicker. A sheet of a
/// million and a half small filled shapes took 4.4 s to read and comes back
/// in 0.4 s, but a drawing sheet's shapes zoomed right in are 211 MB, which
/// come back no sooner than the page reads in 163 ms.
fn worth_keeping(bytes: usize, took: f64) -> bool {
    took > RESTORE_MS_PER_MB * bytes as f64 / f64::from(1 << 20)
}

/// How long a frame spends sending a page's shapes to the GPU, so a heavy page
/// goes up over several frames rather than holding one up. Sent 32 MB at a
/// time, a drawing sheet's frames took up to 18 ms over it, and scrolling past
/// the sheet visibly jerked.
const UPLOAD_PER_FRAME: std::time::Duration = std::time::Duration::from_micros(2000);

/// Bytes sent at a time within `UPLOAD_PER_FRAME`: small enough that the last
/// piece doesn't carry a frame far past it.
const UPLOAD_PIECE: usize = 1024 * 1024;

/// A page's thumbnail being drawn on the GPU, a piece a frame out of
/// `DRAW_PER_FRAME`, then read back and collected once it's there. The page's
/// shapes are held until it's drawn.
pub(super) struct DrawingThumbnail {
    page: usize,
    file: u64,
    shapes: Arc<Uploaded>,
    canvas: Canvas,
    progress: Progress,
    reading: Option<PendingImage>,
}

impl DrawingThumbnail {
    pub(super) fn revision_committed(&mut self, previous: u64, committed: u64, changed: &[usize]) {
        if self.file == previous && !changed.contains(&self.page) {
            self.file = committed;
        }
    }
}

/// Side of the squares a page drawn whole on the GPU is drawn into, in pixels
/// of the screen. Drawn afresh every frame, a drawing sheet of 58,000 clipped
/// runs took 60 ms of each frame it was on screen; drawn once into squares,
/// a frame only lays them down, and a square too many to draw in one frame is
/// drawn over several.
const TILE: u32 = 512;

/// Microseconds of drawing (`cost`) a frame gives squares and thumbnails.
const DRAW_PER_FRAME: f32 = 3000.0;

/// Pages drawn whole that are estimated (`cost`) to draw in less than this
/// are drawn afresh each frame rather than into squares: they cost next to
/// nothing, and stay as sharp through a zoom as when it stops.
const TILE_ABOVE: f32 = 500.0;

/// GPU memory for drawn squares, past which those shown longest ago go.
const TILE_MEMORY: usize = 256 * 1024 * 1024;

/// Microseconds of drawing a frame gives squares and thumbnails while the
/// view stands still: the frame may run long, but nothing on screen is moving
/// to show it, and the sooner the view is sharp the better.
const DRAW_STILL: f32 = 8000.0;

/// What's left of a frame's drawing time, shared out as the pages in view are
/// drawn, then to thumbnails. Counted in estimated work (`cost`), and fitted to
/// what this GPU really takes (`Calibration`); the clock stops it as well.
pub(super) struct DrawBudget {
    remaining: f32,
    deadline: Instant,
    /// Real microseconds per estimated one.
    ratio: f32,
    /// Whether anything was drawn with it.
    drew: bool,
}

impl DrawBudget {
    /// A frame's budget, `ratio` being real work per estimated work.
    pub(super) fn new(moving: bool, ratio: f32) -> DrawBudget {
        // Finish stationary views sooner, while keeping input responsive.
        // Allocation and scanning count against the wall-clock limit too.
        let micros = if moving { DRAW_PER_FRAME } else { DRAW_STILL };
        DrawBudget { remaining: micros / ratio, deadline: Instant::now() + std::time::Duration::from_micros(micros as u64), ratio, drew: false }
    }

    /// This budget, stopping by `deadline` if it's sooner.
    pub(super) fn until(self, deadline: Option<Instant>) -> DrawBudget {
        DrawBudget { deadline: deadline.map_or(self.deadline, |d| d.min(self.deadline)), ..self }
    }

    /// Estimated work left: what's left of the budget, or of the clock.
    fn available(&self) -> f32 {
        let left = self.deadline.saturating_duration_since(Instant::now()).as_secs_f32() * 1e6;
        self.remaining.min(left / self.ratio)
    }

    fn spend(&mut self, estimated: f32) {
        self.remaining -= estimated.max(1.0);
        self.drew |= estimated > 0.0;
    }

    /// Whether anything was drawn with it this frame.
    pub(super) fn drew(&self) -> bool {
        self.drew
    }
}

/// Timer queries a frame's drawing can have waiting for their answers.
const TIMERS: usize = 32;

/// How much real work each microsecond of estimated work (`cost`) comes to on
/// this machine. The estimates were measured on one GPU and are far off on
/// others -- on a laptop's discrete GPU the squares of a heavy sheet took a
/// twentieth to a fiftieth of what they were estimated at, so a frame drew a
/// fraction of what it had room for, and a sheet took fifteen frames a square
/// to come sharp. So the draws are timed on the GPU itself as they're made,
/// and the time on the CPU as well, and the budget is fitted to the slower of
/// the two. It starts where the estimates are, and learns within a few draws.
struct Calibration {
    /// The log of real time per estimated time, smoothed.
    log_ratio: f32,
    /// Queries free to time a draw with.
    free: Vec<glow::Query>,
    /// Draws timed and not yet answered: the query, the estimate, and the time
    /// the CPU took.
    waiting: std::collections::VecDeque<(glow::Query, f32, f32)>,
    /// This OpenGL can't time draws, so only the CPU's time counts.
    untimed: bool,
}

/// How far each draw's timing moves the ratio, in log space.
const LEARN: f32 = 0.3;

/// Draws estimated at less than this aren't timed: too little to measure.
const TIMED_ABOVE: f32 = 200.0;

impl Calibration {
    fn ratio(&self) -> f32 {
        // No faster than a hundred times the estimates, and no slower than
        // four times: a measurement gone wrong can't run away with it.
        self.log_ratio.exp().clamp(0.01, 4.0)
    }

    fn learn(&mut self, real: f32, estimated: f32) {
        let sample = (real.max(1.0) / estimated).ln();
        self.log_ratio += (sample - self.log_ratio) * LEARN;
    }
}

impl Gpu {
    /// This frame's drawing budget, fitted to this GPU from the draws timed so
    /// far, whose answers are taken first.
    pub(super) fn budget(&self, moving: bool) -> DrawBudget {
        let Ok(mut calibration) = self.calibration.lock() else { return DrawBudget::new(moving, 1.0) };
        unsafe {
            use glow::HasContext;
            while let Some(&(query, estimated, cpu)) = calibration.waiting.front() {
                if self.gl.get_query_parameter_u32(query, glow::QUERY_RESULT_AVAILABLE) == 0 {
                    break;
                }
                let gpu = self.gl.get_query_parameter_u64(query, glow::QUERY_RESULT) as f32 / 1000.0;
                calibration.waiting.pop_front();
                calibration.free.push(query);
                calibration.learn(gpu.max(cpu), estimated);
            }
        }
        DrawBudget::new(moving, calibration.ratio())
    }

    /// `paint_some` into `canvas` from `from` with what's left of `budget`,
    /// timed, and the time learnt from once the GPU answers (`budget`).
    #[allow(clippy::too_many_arguments)]
    fn paint_timed(&self, shapes: &Uploaded, canvas: &Canvas, page_to_pixels: [f32; 6], scale: f32, from: Progress, budget: &mut DrawBudget, batch: Option<&CanvasBatch<'_>>) -> Progress {
        use glow::HasContext;
        let available = budget.available();
        let query = self.calibration.lock().ok().and_then(|mut c| if c.untimed { None } else { c.free.pop() });
        let started = Instant::now();
        unsafe {
            if let Some(query) = query {
                self.gl.begin_query(glow::TIME_ELAPSED, query);
            }
            let (reached, spent) = match batch {
                Some(batch) => batch.paint_some_until(&self.renderer, shapes, canvas, page_to_pixels, scale, from, available, budget.deadline),
                None => self.renderer.paint_some_until(&self.gl, shapes, canvas, page_to_pixels, scale, from, available, budget.deadline),
            };
            let cpu = started.elapsed().as_secs_f32() * 1e6;
            if query.is_some() {
                self.gl.end_query(glow::TIME_ELAPSED);
            }
            budget.spend(spent);
            if let Ok(mut calibration) = self.calibration.lock() {
                match query {
                    Some(query) if spent >= TIMED_ABOVE => calibration.waiting.push_back((query, spent, cpu)),
                    Some(query) => calibration.free.push(query),
                    None if spent >= TIMED_ABOVE => calibration.learn(cpu, spent),
                    None => {}
                }
            }
            reached
        }
    }
}

/// A square of a page drawn at a scale, turned as its sheet is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct TileKey {
    page: usize,
    /// Keep the previous drawing visible while its replacement is prepared.
    shapes: u64,
    /// The screen pixels a point, as bits.
    scale: u32,
    turns: u8,
    column: u32,
    row: u32,
}

struct Tile {
    canvas: Canvas,
    /// How far its drawing has got, until it's done.
    progress: Option<Progress>,
    /// The upload it's drawn from (`Uploaded::id`).
    shapes: u64,
    /// When it was last in view.
    used: f64,
}

/// Squares of pages drawn on the GPU (`TILE`), kept while they're shown.
pub(super) struct Tiles {
    tiles: HashMap<TileKey, Tile>,
    pool: CanvasPool,
}

impl Default for Tiles {
    fn default() -> Self {
        Self { tiles: HashMap::new(), pool: CanvasPool::new(32 * 1024 * 1024) }
    }
}

/// A square laid over the page: its texture, and where, in pixels from the
/// page's top left -- left, top, width, height -- sampled nearest when it's
/// drawn at the scale it's shown at.
struct TileDraw {
    texture: glow::Texture,
    at: [f32; 4],
    nearest: bool,
}

/// Whether drawing `uploaded` every frame costs enough (`TILE_ABOVE`) to be
/// worth drawing into squares instead.
fn worth_tiling(uploaded: &Uploaded) -> bool {
    uploaded.runs() as f32 * cost::RUN + uploaded.len() as f32 * cost::SHAPE > TILE_ABOVE
}

/// Whether `page` is drawn into squares, so its thumbnail can stand in for
/// any not drawn yet.
pub(super) fn is_tiled(doc: &Doc, page: usize) -> bool {
    matches!(doc.render.drawing.get(&page), Some(PageDrawing::Gpu { whole: true, uploaded: Some(uploaded), .. }) if worth_tiling(uploaded))
}

/// Who draws a page.
pub(super) enum PageDrawing {
    /// Not known yet: its shapes were wanted from this time, and `asked` once
    /// the reader -- which reads one page at a time -- has been given it.
    Reading { since: f64, asked: bool },
    /// pdfium draws all of it.
    Pdfium,
    /// The GPU draws the page's annotations, or with `whole` all of it.
    /// `uploaded` is `None` while its shapes are let go to save memory -- and
    /// meanwhile a page drawn whole is left to pdfium -- and `reading` once
    /// they've been asked for again. `density` is the pixels a point its
    /// images were kept at, so a deeper zoom can have the page read again.
    Gpu { whole: bool, uploaded: Option<Arc<Uploaded>>, reading: bool, density: f32 },
}

/// What a page's own shapes would come to read at each density there is,
/// worked out from what they came to when it was read: its images grow with
/// the density until they reach their own size (`Shapes::image_bytes_at`),
/// and the rest doesn't grow at all.
#[derive(Clone, Copy)]
pub(super) struct Sizes {
    /// The bytes at each of `IMAGE_DENSITIES`, then at `MOST_IMAGE_DENSITY`.
    at_steps: [usize; IMAGE_DENSITIES.len() + 1],
    /// What the page's lines and fills take whatever the density: all but its
    /// images.
    other: usize,
}

impl Sizes {
    fn of(shapes: &Shapes, density: f32) -> Sizes {
        let atlas = shapes.atlas.pages.len() * gpu_lines::ATLAS_SIZE as usize * shapes.atlas.height() as usize * 4;
        let other = shapes.bytes().saturating_sub(atlas);
        let mut at_steps = [0; IMAGE_DENSITIES.len() + 1];
        for (bytes, step) in at_steps.iter_mut().zip(density_steps()) {
            // What was read at `density` is at least what any denser read takes.
            let floor = if step >= density { atlas } else { 0 };
            *bytes = other + shapes.image_bytes_at(step).max(floor);
        }
        Sizes { at_steps, other }
    }

    /// What the page's images come to at each step, in KB, for the trace.
    fn images(&self) -> String {
        self.at_steps.iter().map(|bytes| ((bytes - self.other) >> 10).to_string()).collect::<Vec<_>>().join(" ")
    }

    /// Whether reading the page again at `density`, having read it at `at`,
    /// would make its images noticeably sharper: they'd take at least
    /// `SHARPER_BY` more, and a fiftieth more than the page does now. Reading a
    /// heavy sheet again takes seconds and every square of it is drawn again
    /// after, so a sheet of lines with a small picture on it, whose picture
    /// grows by a megabyte, isn't read again for it; a scanned sheet, or one
    /// with a photo on it worth the name, is.
    fn sharper(&self, density: f32, at: f32) -> bool {
        let (now, then) = (self.at(at), self.at(density));
        then.saturating_sub(now) > SHARPER_BY.max(now / 50)
    }

    /// What the page's shapes would come to at `density`, one of the steps.
    fn at(&self, density: f32) -> usize {
        let step = density_steps().position(|step| step >= density).unwrap_or(self.at_steps.len() - 1);
        self.at_steps[step]
    }
}

/// The least that a page's images have to grow by for it to be read again at
/// a denser zoom (`Sizes::sharper`).
const SHARPER_BY: usize = 4 << 20;

/// The densities a page's images are read at, coarsest first.
fn density_steps() -> impl DoubleEndedIterator<Item = f32> {
    IMAGE_DENSITIES.into_iter().chain([MOST_IMAGE_DENSITY])
}

/// What reading a page came to.
enum Read {
    /// All of the page's shapes, with `whole`, or its annotations'. `sizes`
    /// is what the page's own shapes came to, whether they are drawn or were
    /// too big for the GPU. `slow` if the page took a while to read, so its
    /// shapes are worth holding on to.
    Shapes { shapes: Prepared, whole: bool, sizes: Option<Sizes>, slow: bool },
    Failed(String),
    /// The page was no longer wanted by the time its turn came, or its read
    /// stopped to let a page wanted more go first.
    Skipped,
}

use crate::raster::THUMBNAIL_WIDTH;

/// A page's thumbnail, `THUMBNAIL_WIDTH` across and as tall as the page is.
pub(super) fn thumbnail_size(page: egui::Vec2) -> [u32; 2] {
    let height = (THUMBNAIL_WIDTH as f32 * page.y / page.x.max(1.0)).round();
    [THUMBNAIL_WIDTH, (height as u32).clamp(1, 4 * THUMBNAIL_WIDTH)]
}

#[cfg(test)]
#[path = "sheet_deletion_tests.rs"]
mod sheet_deletion_tests;

/// Reads pages' thumbnails back from the page cache, off the thread that
/// draws: they're small, but a hundred of them is still a hundred reads.
pub(super) struct Thumbnails {
    requests: Sender<usize>,
    results: Receiver<(usize, [usize; 2], Vec<u8>)>,
}

impl Thumbnails {
    /// Reads the thumbnails kept for file `file`, as they're asked for.
    pub(super) fn spawn(cache: Option<Arc<Cache>>, file: u64, ctx: egui::Context) -> Option<Thumbnails> {
        let cache = cache?;
        let (requests, asked) = mpsc::channel::<usize>();
        let (found, results) = mpsc::channel();
        let run = move || {
            for page in asked {
                if let Some((size, rgba)) = cache.load(crate::cache::Key::thumbnail(file, page)) {
                    if found.send((page, size, rgba)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        };
        std::thread::Builder::new().name("page thumbnails".into()).spawn(run).ok().map(|_| Thumbnails { requests, results })
    }

    /// Asks for page `page`'s thumbnail, if one was kept.
    pub(super) fn want(&self, page: usize) {
        let _ = self.requests.send(page);
    }
}

/// A page's shapes as the cache kept them: the flag saying whether the GPU
/// draws the whole page, then the shapes themselves. `None` if they were
/// written by another build, or don't read back.
fn restored(kept: &[u8], density: f32) -> Option<Read> {
    let (whole, shapes) = kept.split_first()?;
    let shapes = Shapes::from_bytes(shapes)?;
    let sizes = Some(Sizes::of(&shapes, density));
    // Only pages that were slow to read are kept.
    Some(Read::Shapes { shapes: Prepared::new(shapes), whole: *whole != 0, sizes, slow: true })
}

/// Pixels a page point to keep a page's images at, for a page shown at
/// `scale` device pixels a point: the next power of two at or above it, up to
/// `MOST_IMAGE_DENSITY`. Powers of two, so zooming a little doesn't read the
/// page again. Zoomed out to where a sheet is an inch across, its photos are
/// kept at an eighth of a pixel a point -- sixty-fourth the memory of a pixel
/// a point -- since that is all the screen shows of them.
pub(super) fn image_density(scale: f32) -> f32 {
    IMAGE_DENSITIES.into_iter().find(|&step| step >= scale).unwrap_or(MOST_IMAGE_DENSITY)
}

/// The steps a page's images are kept at, coarsest first; past the last of them
/// comes `MOST_IMAGE_DENSITY`.
const IMAGE_DENSITIES: [f32; 6] = [0.125, 0.25, 0.5, 1.0, 2.0, 4.0];

/// Page `page`'s shapes: all of them, if the GPU can draw the page whole, or
/// else its annotations', with its images kept at `density` pixels a point.
/// With `stop`, reading gives up as soon as it is set.
fn read_page<'d>(doc: &'d lopdf::Document, page: usize, density: f32, stop: Option<&'d AtomicBool>) -> Read {
    let number = page as u32 + 1;
    let started = Instant::now();
    let milliseconds = || started.elapsed().as_secs_f64() * 1000.0;
    let mut sizes = None;
    let why_not = match page_shapes_unless(doc, number, TOLERANCE, density, stop) {
        Err(e) if e == STOPPED => {
            trace(format_args!("gpu: stopped reading page {page} after {:.0} ms, for a page wanted more", milliseconds()));
            return Read::Skipped;
        }
        Ok(shapes) if shapes.not_drawn.is_empty() && shapes.bytes() <= whole_page_most() => {
            let sizes = Sizes::of(&shapes, density);
            trace(format_args!("gpu: read page {page} whole at {density} px a point in {:.0} ms, {} MB; images by density, KB: {}", milliseconds(), shapes.bytes() >> 20, sizes.images()));
            return Read::Shapes { shapes: Prepared::new(shapes), whole: true, sizes: Some(sizes), slow: false };
        }
        Ok(shapes) if !shapes.not_drawn.is_empty() => {
            let listed: Vec<String> = shapes.not_drawn.iter().map(|(what, n)| format!("{what} ({n})")).collect();
            listed.join(", ")
        }
        Ok(shapes) => {
            // Too big for the GPU at this zoom. What it came to says whether
            // it would fit at another, so the page isn't read again to find
            // out (`too_big_for_the_gpu`).
            sizes = Some(Sizes::of(&shapes, density));
            format!("{} MB", shapes.bytes() >> 20)
        }
        Err(e) => e,
    };
    let annotations = annotation_shapes(doc, number, TOLERANCE, density);
    trace(format_args!("gpu: page {page} isn't drawn whole ({why_not}); read its annotations, in {:.0} ms in all", milliseconds()));
    annotations.map_or_else(Read::Failed, |shapes| Read::Shapes { shapes: Prepared::new(shapes), whole: false, sizes, slow: false })
}

/// A page's shapes on their way to the GPU.
pub(super) struct Uploading {
    page: usize,
    whole: bool,
    density: f32,
    /// Read only to be thumbnailed, so its shapes go again once it is.
    ahead_only: bool,
    upload: Upload,
}

/// What a read comes back as: the page, the density it was read at, whether
/// it was read only to be thumbnailed, what came of it, and the lines to snap
/// to if any were wanted.
type ReadResult = (usize, f32, bool, Read, Option<Arc<SnapIndex>>);

/// The thread reading a document's pages into shapes, a page at a time: each
/// asked for at a density (`image_density`), and answered with the one it was
/// read at.
pub(super) struct Reader {
    /// A page, the density to keep its images at, and whether it's wanted only
    /// for its thumbnail -- which is the one kind of read for a page that
    /// isn't in view. Or a piece of a page to lift out as a clip.
    requests: Sender<Job>,
    results: Receiver<ReadResult>,
    /// Set while a page wanted more than the one being read waits for the
    /// reader, so that read stops and lets it go first (`wait_for_shapes`).
    /// Just after opening a drawing set, the reader spent 5 s on a sheet of two
    /// million objects that had been ahead of the first page, and every sheet
    /// looked at meanwhile waited for it.
    give_way: Arc<AtomicBool>,
}

impl Reader {
    /// Reads the pages of `snapshot`, opened as document `generation`, that are
    /// asked for while `wanted` still wants them. Pages read before are taken
    /// from `cache`, and the slow ones are kept there as they're read.
    pub(super) fn spawn(
        snapshot: crate::document::Snapshot,
        generation: u64,
        wanted: Arc<Mutex<Wanted>>,
        ctx: egui::Context,
        cache: Option<Arc<Cache>>,
    ) -> Reader {
        let (requests, asked) = mpsc::channel::<Job>();
        let (found, results) = mpsc::channel();
        let give_way = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&give_way);
        let run = move || {
            let file = Some(snapshot.file());
            let mut snapshot = Some(snapshot);
            let mut doc: Option<Result<lopdf::Document, String>> = None;
            for job in asked {
                let (page, density, for_thumbnail, least) = match job {
                    Job::Page(page, density, for_thumbnail, least) => (page, density, for_thumbnail, least),
                    // A clip is lifted from the document already parsed for
                    // the pages, rather than parsing the file again for it.
                    Job::Capture(capture) => {
                        let parsed = parse_once(&mut doc, &mut snapshot);
                        capture.run(parsed.as_ref().map_err(Clone::clone));
                        // The page it made way for is read in its turn.
                        stop.store(false, Ordering::Relaxed);
                        ctx.request_repaint();
                        continue;
                    }
                };
                let still_wanted = for_thumbnail || wanted.lock().map(|w| w.rank(generation, page).is_some()).unwrap_or(true);
                if !still_wanted {
                    if found.send((page, density, for_thumbnail, Read::Skipped, None)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    continue;
                }
                let started = Instant::now();
                // Shapes kept at another density stand in for the page rather
                // than have it read again: they're drawn at once, and the page
                // is read again at this density only if its images would come
                // out sharper (`wait_for_shapes`).
                // Not coarser than `least`, though: a page read again for being too
                // coarse was loaded from a coarser copy here again and again, twenty
                // times in two seconds, its squares drawn afresh each time.
                let at_densities = std::iter::once(density).chain(density_steps().rev().filter(|&step| step != density)).filter(|&at| at >= least);
                let kept = cache.as_ref().zip(file).and_then(|(cache, file)| {
                    at_densities.filter(|&at| cache.has_shapes(file, page, at)).find_map(|at| {
                        let kept = cache.load_shapes(file, page, at)?;
                        Some((at, restored(&kept, at)?))
                    })
                });
                let (density, read) = match kept {
                    Some((at, read)) => {
                        trace(format_args!("gpu: page {page}'s shapes came from the cache in {:.0} ms, kept at {at} px a point", started.elapsed().as_secs_f64() * 1000.0));
                        (at, read)
                    }
                    None => {
                        let doc = parse_once(&mut doc, &mut snapshot);
                        // Timed from here, so the one-off parse above doesn't
                        // count as the page's own reading.
                        let reading = Instant::now();
                        let mut read = match doc {
                            Ok(doc) => read_page(doc, page, density, Some(stop.as_ref())),
                            Err(e) => Read::Failed(e.clone()),
                        };
                        // Keeping a page that read quickly isn't worth the
                        // disk it takes; one with anything left undrawn isn't
                        // kept at all, since what comes back would be missing
                        // it without saying so.
                        // A page read only for its thumbnail keeps the
                        // thumbnail, which is 50 KB; its shapes, read small
                        // and wanted once, aren't worth the room.
                        let took = reading.elapsed().as_secs_f64() * 1000.0;
                        let took_long = took >= f64::from(crate::cache::SLOW_MS);
                        if let Read::Shapes { slow, .. } = &mut read {
                            *slow = took_long;
                        }
                        let slow = !for_thumbnail && took_long;
                        if let (Some(cache), Some(file), Read::Shapes { shapes, whole, .. }) = (cache.as_ref(), file, &read) {
                            if slow && shapes.shapes().not_drawn.is_empty() && worth_keeping(shapes.shapes().bytes(), took) {
                                let bytes = shapes.shapes().to_bytes_with_prefix(&[u8::from(*whole)]);
                                trace(format_args!("gpu: keeping page {page}'s shapes, {} MB", bytes.len() >> 20));
                                cache.store_shapes(file, page, density, bytes);
                            }
                        }
                        (density, read)
                    }
                };
                // The lines to snap to, indexed here rather than on the UI
                // thread: 29 ms for a sheet of 400,000 of them.
                let snapping = wanted.lock().map(|w| w.snapping).unwrap_or(false);
                let snap = match (&read, snapping) {
                    (Read::Shapes { shapes, .. }, true) => Some(Arc::new(snap_index(shapes.shapes()))),
                    _ => None,
                };
                if found.send((page, density, for_thumbnail, read, snap)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        };
        if let Err(e) = std::thread::Builder::new().name("page shapes".into()).spawn(run) {
            trace(format_args!("gpu: could not start reading pages: {e}"));
        }
        Reader { requests, results, give_way }
    }

    /// Asks for page `page`'s shapes at `density`, or with `for_thumbnail`
    /// just enough of them for its thumbnail. Says whether the reader is
    /// still there to ask. Any call to give way is over: it was for a page
    /// that is asked for now, and a thumbnail is only asked for when nothing
    /// is waiting.
    fn ask(&self, page: usize, density: f32, for_thumbnail: bool) -> bool {
        self.ask_at_least(page, density, for_thumbnail, 0.0)
    }

    /// `ask`, with shapes kept in the cache taken only if they're at `least`
    /// px a point: for a page read again because what it has is too coarse,
    /// which a coarser copy from the cache would answer with the same again.
    fn ask_at_least(&self, page: usize, density: f32, for_thumbnail: bool, least: f32) -> bool {
        self.give_way.store(false, Ordering::Relaxed);
        self.requests.send(Job::Page(page, density, for_thumbnail, least)).is_ok()
    }

    /// Has a piece of a page lifted out as a clip, as soon as the page being
    /// read has given way: someone is waiting on it. Gives the capture back
    /// if the reader has gone.
    pub(super) fn capture(&self, capture: super::clip::Capture) -> Result<(), super::clip::Capture> {
        self.give_way.store(true, Ordering::Relaxed);
        self.requests.send(Job::Capture(Box::new(capture))).map_err(|e| match e.0 {
            Job::Capture(capture) => *capture,
            Job::Page(..) => unreachable!("sent a capture"),
        })
    }
}

/// What the reader is asked to do.
enum Job {
    /// A page, the density to keep its images at, whether it's wanted only
    /// for its thumbnail, and the least density shapes kept in the cache may
    /// have to stand in for it.
    Page(usize, f32, bool, f32),
    Capture(Box<super::clip::Capture>),
}

/// The document, parsed the first time it's needed. The file's bytes go once
/// it is: lopdf keeps what it needs, and they are 81 MB of an 85 MB drawing
/// set.
fn parse_once<'d>(doc: &'d mut Option<Result<lopdf::Document, String>>, snapshot: &mut Option<crate::document::Snapshot>) -> &'d Result<lopdf::Document, String> {
    doc.get_or_insert_with(|| {
        let started = Instant::now();
        let parsed = snapshot.take().ok_or_else(|| "No document snapshot".to_owned())
            .and_then(|snapshot| lopdf::Document::load_mem(snapshot.bytes()).map_err(|e| e.to_string()));
        trace(format_args!("gpu: parsed the document in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0));
        parsed
    })
}

/// The GPU's side: the context, and the shaders every page shares.
pub(super) struct Gpu {
    pub(super) gl: Arc<glow::Context>,
    pub(super) renderer: Arc<Renderer>,
    /// Which GPU draws, for the trace and the scroll benchmark: on a laptop
    /// with two, it may not be the one expected.
    pub(super) name: String,
    /// Samples a pixel for squares and thumbnails drawn off screen, as the
    /// window has, so filled shapes' edges come out as smooth.
    pub(super) samples: i32,
    /// How long drawing really takes here, per estimated microsecond.
    calibration: Mutex<Calibration>,
}

/// The GPU and driver the window draws with, whether or not pages are drawn
/// on it, so a benchmark says what it ran on either way.
pub(super) fn describe(cc: &eframe::CreationContext<'_>) -> String {
    cc.gl.as_ref().map_or_else(|| "no OpenGL context".to_owned(), |gl| Renderer::describe(gl))
}

impl Gpu {
    /// The GPU, unless pages aren't to be drawn on it here.
    pub(super) fn new(cc: &eframe::CreationContext<'_>) -> Option<Gpu> {
        let gl = Arc::clone(cc.gl.as_ref()?);
        let name = Renderer::describe(&gl);
        trace(format_args!("gpu: drawing with {name}"));
        if std::env::var_os("KINETIC_PDF_GPU").is_some_and(|v| v == "0") {
            return None;
        }
        if Renderer::is_software(&gl) {
            trace(format_args!("gpu: OpenGL draws in software here, so pdfium draws everything"));
            return None;
        }
        match Renderer::new(&gl) {
            Ok(renderer) => {
                let samples = unsafe { glow::HasContext::get_parameter_i32(gl.as_ref(), glow::MAX_SAMPLES) }.clamp(0, 4);
                // Queries to time draws with, if this OpenGL has them.
                let free: Vec<glow::Query> = (0..TIMERS).filter_map(|_| unsafe { glow::HasContext::create_query(gl.as_ref()).ok() }).collect();
                let untimed = free.len() < TIMERS;
                if untimed {
                    trace(format_args!("gpu: draws can't be timed here; only the CPU's time counts"));
                }
                let calibration = Mutex::new(Calibration { log_ratio: 0.0, free, waiting: Default::default(), untimed });
                Some(Gpu { gl, renderer: Arc::new(renderer), name, samples, calibration })
            }
            Err(e) => {
                trace(format_args!("gpu: {e}, so pdfium draws everything"));
                None
            }
        }
    }

    /// Frees the shapes uploaded for a document's pages, and any on their way.
    /// Lets go of every square drawn of the pages, to be drawn afresh: an
    /// overlay's layers were faded differently.
    pub(super) fn forget_tiles(&self, tiles: &mut Tiles) {
        tiles.pool.clear(&self.gl);
        for tile in std::mem::take(&mut tiles.tiles).into_values() {
            tile.canvas.destroy(&self.gl);
        }
    }

    pub(super) fn release(&self, drawing: HashMap<usize, PageDrawing>, uploading: Option<Uploading>, thumbnails: Vec<DrawingThumbnail>, mut tiles: Tiles) {
        tiles.pool.clear(&self.gl);
        for state in drawing.into_values() {
            if let PageDrawing::Gpu { uploaded: Some(uploaded), .. } = state {
                self.free(uploaded);
            }
        }
        if let Some(uploading) = uploading {
            uploading.upload.destroy(&self.gl);
        }
        for thumbnail in thumbnails {
            self.drop_thumbnail(thumbnail);
        }
        for tile in tiles.tiles.into_values() {
            tile.canvas.destroy(&self.gl);
        }
    }

    /// After a save that changed how `pages` are drawn, reads the saved file
    /// afresh. Pages on the GPU keep their drawing until the new one is up
    /// (see `wait_for_shapes`).
    pub(super) fn reread(&self, render: &mut super::render::RenderState, reader: Reader, pages: &[usize]) {
        render.reader = Some(reader);
        // Whatever the old reader had yet to answer is asked for again, and
        // what the GPU had nothing to draw of is worth another look: the save
        // may have given it something.
        render.drawing.retain(|_, state| !matches!(state, PageDrawing::Reading { .. }));
        for page in pages {
            render.left_to_pdfium.remove(page);
        }
        for state in render.drawing.values_mut() {
            if let PageDrawing::Gpu { reading, .. } = state {
                *reading = false;
            }
        }
        if let Some(uploading) = render.uploading.take_if(|u| pages.contains(&u.page)) {
            uploading.upload.destroy(&self.gl);
        }
        // Thumbnails of the pages as they were before the save.
        let (stale, kept) = std::mem::take(&mut render.thumbnails_drawing).into_iter().partition(|t| pages.contains(&t.page));
        render.thumbnails_drawing = kept;
        for thumbnail in stale {
            self.drop_thumbnail(thumbnail);
        }
    }

    fn free(&self, uploaded: Arc<Uploaded>) {
        // A paint callback holds the shapes only for the frame it draws, so
        // between frames nothing else does.
        if let Ok(uploaded) = Arc::try_unwrap(uploaded) {
            uploaded.destroy(&self.gl);
        }
    }

    /// Sends a frame's worth of the page on its way to the GPU; once it's all
    /// there, takes the next page read, starting to upload shapes the GPU can
    /// draw and leaving the rest to pdfium. Says whether an upload is under way.
    fn take_shapes(&self, doc: &mut Doc, ctx: &egui::Context, cache: Option<&Cache>) -> bool {
        self.collect_thumbnails(doc, ctx, cache);
        if let Some(mut uploading) = doc.render.uploading.take() {
            let started = Instant::now();
            let mut done = false;
            while !done && started.elapsed() < UPLOAD_PER_FRAME {
                done = uploading.upload.step(&self.gl, UPLOAD_PIECE);
            }
            if !done {
                doc.render.uploading = Some(uploading);
                return true;
            }
            let Uploading { page, whole, density, ahead_only, upload } = uploading;
            let what = if whole { "the whole of page" } else { "the annotations of page" };
            trace(format_args!("gpu: {what} {page} on the GPU, {} MB at {density} px a point", upload.bytes() >> 20));
            let uploaded = Arc::new(upload.finish());
            // A page the GPU draws whole has its thumbnail taken now, while
            // its shapes are there: it shows the page while they're being read
            // again after being let go, and on the next open before they are.
            if doc.render.redraw.contains(&page) { doc.render.thumbnails.remove(&page); }
            if whole && !doc.render.thumbnails.contains_key(&page) && !doc.render.thumbnails_drawing.iter().any(|t| t.page == page) {
                self.take_thumbnail(doc, page, &uploaded);
            }
            // A page read only for its thumbnail lets its shapes go again at
            // once: they were read small, and the page is read afresh at the
            // density it needs whenever it is looked at. Unless reading it
            // was slow: then they are what zooming in on it shows, sharp at
            // once, while it is read again at the density the zoom needs.
            // Its thumbnail holds them until it's drawn.
            let kept = if ahead_only && !doc.render.slow_to_read.contains(&page) {
                self.free(uploaded);
                None
            } else {
                Some(uploaded)
            };
            let state = PageDrawing::Gpu { whole, uploaded: kept, reading: false, density };
            doc.render.redraw.remove(&page);
            if let Some(PageDrawing::Gpu { uploaded: Some(old), .. }) = doc.render.drawing.insert(page, state) {
                self.free(old);
            }
        }
        for uploaded in std::mem::take(&mut doc.render.releasing) {
            self.free(uploaded);
        }
        self.finish_handing_over(doc);
        let Some(reader) = &doc.render.reader else { return false };
        while let Ok((page, density, ahead_only, read, snap)) = reader.results.try_recv() {
            // The lines to snap to, if they were wanted while it was read.
            if let Some(snap) = snap {
                doc.render.snap_asked.remove(&page);
                if !snap.is_empty() {
                    trace(format_args!("gpu: page {page} has {} lines to snap to, {} MB", snap.len(), snap.bytes() >> 20));
                    doc.render.snap.insert(page, snap);
                }
            }
            // What the page's own shapes came to, so it needn't be read again
            // at a zoom they wouldn't fit at.
            if let Read::Shapes { sizes: Some(sizes), .. } = &read {
                doc.render.shape_sizes.insert(page, *sizes);
            }
            if let Read::Shapes { slow: true, .. } = &read {
                doc.render.slow_to_read.insert(page);
            }
            if doc.render.reading.is_some_and(|(on, _)| on == page) {
                doc.render.reading = None;
            }
            let state = match read {
                Read::Skipped => {
                    // A read for a thumbnail stopped to let a page in view go
                    // first, so it is tried again once nothing else is.
                    if ahead_only {
                        doc.render.thumbs_ahead.remove(&page);
                    }
                    match doc.render.drawing.get_mut(&page) {
                        Some(PageDrawing::Gpu { reading, .. }) => *reading = false,
                        Some(PageDrawing::Reading { .. }) => drop(doc.render.drawing.remove(&page)),
                        _ => {}
                    }
                    continue;
                }
                Read::Failed(error) => {
                    trace(format_args!("gpu: page {page} couldn't be read, so pdfium draws it: {error}"));
                    doc.render.left_to_pdfium.insert(page);
                    PageDrawing::Pdfium
                }
                Read::Shapes { shapes, whole: false, .. } if shapes.shapes().primitives.is_empty() => {
                    doc.render.left_to_pdfium.insert(page);
                    PageDrawing::Pdfium
                }
                Read::Shapes { shapes, whole: false, .. } if !shapes.shapes().not_drawn.is_empty() => {
                    let listed: Vec<String> = shapes.shapes().not_drawn.iter().map(|(what, n)| format!("{what} ({n})")).collect();
                    trace(format_args!("gpu: pdfium draws page {page}'s annotations, having {}", listed.join(", ")));
                    doc.render.left_to_pdfium.insert(page);
                    PageDrawing::Pdfium
                }
                // The page counts as still being read until it's all there.
                Read::Shapes { shapes, whole, .. } => match self.renderer.begin_upload(&self.gl, shapes) {
                    Ok(upload) => {
                        doc.render.uploading = Some(Uploading { page, whole, density, ahead_only, upload });
                        return true;
                    }
                    Err(e) => {
                        trace(format_args!("gpu: page {page}'s shapes couldn't be uploaded, so pdfium draws it: {e}"));
                        doc.render.left_to_pdfium.insert(page);
                        PageDrawing::Pdfium
                    }
                },
            };
            if let Some(PageDrawing::Gpu { uploaded: Some(old), .. }) = doc.render.drawing.insert(page, state) {
                self.free(old);
            }
        }
        false
    }

    /// Starts drawing `page` small from the shapes in hand. It's drawn a piece
    /// a frame (`advance_thumbnails`) and collected once it's read back
    /// (`collect_thumbnails`): drawn at once, a heavy sheet's took as long as
    /// drawing the sheet whole, 60 ms, in the frame it arrived in.
    fn take_thumbnail(&self, doc: &mut Doc, page: usize, uploaded: &Arc<Uploaded>) {
        let Some(&points) = doc.sizes.get(page) else { return };
        match Canvas::new(&self.gl, thumbnail_size(points), self.samples) {
            Some(canvas) => doc.render.thumbnails_drawing.push(DrawingThumbnail { page, file: doc.snapshot.file(), shapes: Arc::clone(uploaded), canvas, progress: Progress::START, reading: None }),
            None => trace(format_args!("gpu: page {page}'s thumbnail couldn't be drawn")),
        }
    }

    /// Draws more of the thumbnails under way with what's left of the frame's
    /// `budget`, and starts reading back those that are done.
    pub(super) fn advance_thumbnails(&self, doc: &mut Doc, budget: &mut DrawBudget) {
        for thumbnail in doc.render.thumbnails_drawing.iter_mut().filter(|t| t.reading.is_none()) {
            if budget.available() <= 0.0 {
                break;
            }
            let Some(&points) = doc.sizes.get(thumbnail.page) else { continue };
            // Page points to pixels, the origin at the top left, as the
            // viewer's own drawing has them.
            let scale = thumbnail.canvas.size()[0] as f32 / points.x.max(f32::EPSILON);
            let page_to_pixels = [scale, 0.0, 0.0, -scale, 0.0, points.y * scale];
            let reached = self.paint_timed(&thumbnail.shapes, &thumbnail.canvas, page_to_pixels, scale, thumbnail.progress, budget, None);
            thumbnail.progress = reached;
            if reached.is_done(&thumbnail.shapes) {
                thumbnail.reading = thumbnail.canvas.start_read(&self.gl);
                if thumbnail.reading.is_none() {
                    trace(format_args!("gpu: page {}'s thumbnail couldn't be read back", thumbnail.page));
                }
            }
        }
    }

    /// Takes the thumbnails the GPU has finished drawing, keeps each to show
    /// its page with while nothing better is there, and puts it in the page
    /// cache.
    fn collect_thumbnails(&self, doc: &mut Doc, ctx: &egui::Context, cache: Option<&Cache>) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut doc.render.thumbnails_drawing).into_iter().partition(|t| {
            // Drawn but not readable: nothing more will come of it.
            let failed = t.progress.is_done(&t.shapes) && t.reading.is_none();
            failed || t.reading.as_ref().is_some_and(|reading| reading.is_ready(&self.gl))
        });
        doc.render.thumbnails_drawing = waiting;
        for mut thumbnail in ready {
            let page = thumbnail.page;
            let file = thumbnail.file;
            let rgba = thumbnail.reading.take().and_then(|reading| reading.read(&self.gl));
            let size = thumbnail.canvas.size().map(|side| side as usize);
            self.drop_thumbnail(thumbnail);
            let Some(rgba) = rgba else { continue };
            let texture = crate::worker::make_texture(ctx, format!("page-{page}-thumbnail"), size, &rgba);
            trace(format_args!("gpu: took page {page}'s thumbnail"));
            if file == doc.snapshot.file() {
                doc.render.thumbnails.insert(page, super::Thumbnail { handle: texture, used: f64::MAX });
            }
            if let Some(cache) = cache {
                cache.store(crate::cache::Key::thumbnail(file, page), size, rgba);
            }
        }
        if !doc.render.thumbnails_drawing.is_empty() {
            ctx.request_repaint();
        }
    }

    /// Lets go of a thumbnail under way, and of the page's shapes if nothing
    /// else holds them.
    fn drop_thumbnail(&self, thumbnail: DrawingThumbnail) {
        let DrawingThumbnail { shapes, canvas, reading, .. } = thumbnail;
        if let Some(reading) = reading {
            reading.destroy(&self.gl);
        }
        canvas.destroy(&self.gl);
        self.free(shapes);
    }

    /// The squares to lay over the part of `page` in `view`, drawn at `rect`
    /// on screen (`TILE`), drawing those missing with what's left of the
    /// frame's `budget`. Squares drawn at another scale, stretched, stand in
    /// for those not drawn yet at this one. Says whether every square in view
    /// is drawn at this scale.
    #[allow(clippy::too_many_arguments)]
    fn tiles_for(&self, tiles: &mut Tiles, page: usize, shapes: &Uploaded, size: Vec2, rect: Rect, view: Rect, turns: u8, ppp: f32, scale: f32, now: f64, budget: &mut DrawBudget) -> (Vec<TileDraw>, bool) {
        let sheet = if turns % 2 == 1 { egui::vec2(size.y, size.x) } else { size };
        let full = [(sheet.x * scale).round().max(1.0) as u32, (sheet.y * scale).round().max(1.0) as u32];
        // The part in view, in pixels from the page's top left.
        let from = ((view.min - rect.min) * ppp).max(Vec2::ZERO);
        let to = (view.max - rect.min) * ppp;
        let last = |to: f32, full: u32| ((to.ceil().max(1.0) as u32 - 1) / TILE).min((full - 1) / TILE);
        let columns = (from.x as u32 / TILE)..=last(to.x, full[0]);
        let rows = (from.y as u32 / TILE)..=last(to.y, full[1]);

        // Capture only if there is work: cached revisits need no GL queries.
        let mut batch = None;
        let mut drawn = Vec::new();
        let mut complete = true;
        let (started, budget_before) = (Instant::now(), budget.remaining);
        let (mut made, mut finished, mut in_view) = (0usize, 0usize, 0usize);
        for row in rows.clone() {
            for column in columns.clone() {
                let key = TileKey { page, shapes: shapes.id(), scale: scale.to_bits(), turns, column, row };
                let (width, height) = ((full[0] - column * TILE).min(TILE), (full[1] - row * TILE).min(TILE));
                if !tiles.tiles.contains_key(&key) {
                    if budget.available() <= 0.0 {
                        complete = false;
                        continue;
                    }
                    let batch = batch.get_or_insert_with(|| CanvasBatch::new(&self.gl));
                    let Some(canvas) = batch.new_canvas([width, height], self.samples, &mut tiles.pool) else {
                        complete = false;
                        continue;
                    };
                    tiles.tiles.insert(key, Tile { canvas, progress: Some(Progress::START), shapes: shapes.id(), used: now });
                    made += 1;
                }
                let Some(tile) = tiles.tiles.get_mut(&key) else { continue };
                tile.used = now;
                in_view += 1;
                if let Some(progress) = tile.progress.filter(|_| budget.available() > 0.0) {
                    let left = -((column * TILE) as f32);
                    let top = -((row * TILE) as f32);
                    let page_to_pixels = page_to_pixels(size, scale, left, top, turns);
                    let batch = batch.get_or_insert_with(|| CanvasBatch::new(&self.gl));
                    let reached = self.paint_timed(shapes, &tile.canvas, page_to_pixels, scale, progress, budget, Some(batch));
                    tile.progress = if reached.is_done(shapes) {
                        tile.canvas.keep_only_texture_in(&self.gl, &mut tiles.pool);
                        finished += 1;
                        None
                    } else {
                        Some(reached)
                    };
                }
                if tile.progress.is_none() {
                    let at = [(column * TILE) as f32, (row * TILE) as f32, width as f32, height as f32];
                    drawn.push(TileDraw { texture: tile.canvas.texture(), at, nearest: true });
                } else {
                    complete = false;
                }
            }
        }
        // What drawing squares came to this frame, against what it was
        // estimated at and the ratio the budget was fitted with.
        let estimated = budget_before - budget.remaining;
        if estimated > 0.0 {
            trace(format_args!(
                "gpu: squares of page {page}: {} of {in_view} in view done, {made} begun and {finished} finished; {estimated:.0} us estimated at {:.3}, {:.0} us on the CPU",
                drawn.len(),
                budget.ratio,
                started.elapsed().as_secs_f64() * 1e6
            ));
        }
        if complete {
            return (drawn, true);
        }
        // Squares drawn at other scales, stretched to this one, under this
        // scale's: what the page looked like a moment ago beats its thumbnail.
        let seen = [from.x, from.y, to.x, to.y];
        let mut stand_ins: Vec<(TileKey, TileDraw)> = tiles
            .tiles
            .iter_mut()
            .filter(|(key, tile)| {
                key.page == page && key.turns == turns
                    && (key.scale != scale.to_bits() || key.shapes != shapes.id())
                    && tile.progress.is_none()
            })
            .filter_map(|(key, tile)| {
                let stretch = scale / f32::from_bits(key.scale);
                let [width, height] = tile.canvas.size();
                let at = [(key.column * TILE) as f32 * stretch, (key.row * TILE) as f32 * stretch, width as f32 * stretch, height as f32 * stretch];
                let shown = at[0] < seen[2] && at[1] < seen[3] && at[0] + at[2] > seen[0] && at[1] + at[3] > seen[1];
                if shown {
                    tile.used = now;
                    Some((*key, TileDraw { texture: tile.canvas.texture(), at, nearest: key.scale == scale.to_bits() }))
                } else {
                    None
                }
            })
            .collect();
        // Stable order: sharper stand-ins over coarser ones, and the new
        // drawing over the previous drawing at the same scale.
        stand_ins.sort_unstable_by_key(|(key, _)| (key.scale, key.shapes == shapes.id(), key.row, key.column));
        let mut stand_ins: Vec<TileDraw> = stand_ins.into_iter().map(|(_, draw)| draw).collect();
        stand_ins.extend(drawn);
        (stand_ins, false)
    }

    /// Lets go of squares that can't be shown again -- drawn from shapes the
    /// page no longer has, or left half drawn out of view -- and of those
    /// shown longest ago while they take more than `TILE_MEMORY`.
    pub(super) fn trim_tiles(&self, doc: &mut Doc, now: f64) {
        let current = |page: usize| match doc.render.drawing.get(&page) {
            Some(PageDrawing::Gpu { whole: true, uploaded: Some(uploaded), .. }) => Some(uploaded.id()),
            _ => None,
        };
        let gone: Vec<TileKey> = doc
            .render.gpu_tiles
            .tiles
            .iter()
            .filter(|(key, tile)| (current(key.page) != Some(tile.shapes) || tile.progress.is_some()) && tile.used < now)
            .map(|(key, _)| *key)
            .collect();
        for key in gone {
            if let Some(tile) = doc.render.gpu_tiles.tiles.remove(&key) {
                tile.canvas.destroy(&self.gl);
            }
        }
        let bytes = |tile: &Tile| tile.canvas.bytes();
        let mut total: usize = doc.render.gpu_tiles.tiles.values().map(bytes).sum();
        let pool = &mut doc.render.gpu_tiles.pool;
        if total + pool.bytes() > TILE_MEMORY {
            // Spare attachments are cheaper to lose than completed tile images.
            pool.clear(&self.gl);
        }
        total += pool.bytes();
        if total <= TILE_MEMORY {
            return;
        }
        let mut oldest: Vec<(f64, TileKey)> = doc.render.gpu_tiles.tiles.iter().filter(|(_, tile)| tile.used < now).map(|(key, tile)| (tile.used, *key)).collect();
        oldest.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, key) in oldest {
            if total <= TILE_MEMORY {
                break;
            }
            if let Some(tile) = doc.render.gpu_tiles.tiles.remove(&key) {
                total -= bytes(&tile);
                tile.canvas.destroy(&self.gl);
            }
        }
    }

    /// Paints what the GPU draws of `page`, drawn at `rect`, where it's in
    /// `view` -- the whole page, or its annotations over an image of the page
    /// drawn without them -- with `marks`, highlights and the like on screen
    /// in their colours, over it all.
    /// Draws the page's shapes into `rect`, turned through `turns`
    /// quarter-turns clockwise for a sheet the user has turned.
    ///
    /// The turn goes into the page-to-pixels transform, so it costs nothing:
    /// the same uploaded shapes are drawn, through a different matrix. Culling
    /// follows, since the renderer works the scissor box out from all four
    /// corners of a bounds through that same matrix.
    ///
    /// A heavy page drawn whole (`worth_tiling`) is drawn into squares kept
    /// between frames instead, with what's left of the frame's `budget`, and
    /// the squares laid down.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_page(
        &self,
        painter: &egui::Painter,
        doc: &mut Doc,
        page: usize,
        rect: Rect,
        layout_scale: f32,
        view: Rect,
        marks: &[(Rect, Color32)],
        turns: u8,
        now: f64,
        budget: &mut DrawBudget,
    ) -> bool {
        let Some(PageDrawing::Gpu { whole, uploaded: Some(uploaded), .. }) = doc.render.drawing.get(&page) else { return true };
        let visible = rect.intersect(view);
        if !draws_over(doc, page) || !visible.is_positive() {
            return true;
        }
        let (whole, uploaded) = (*whole, Arc::clone(uploaded));
        let size = doc.sizes[page];
        let marks: Vec<Mark> = marks
            .iter()
            .map(|&(area, colour)| Mark {
                rect: page_points(rect, size, area, turns),
                colour: [colour.r(), colour.g(), colour.b()].map(|c| f32::from(c) / 255.0),
            })
            .collect();
        let renderer = Arc::clone(&self.renderer);
        let ppp = painter.ctx().pixels_per_point();
        // Keep the layout scale: subtracting translated screen coordinates
        // to recover it from rect.width() loses bits during panning, creating
        // different cache keys for the same zoom. Keys and drawing must use
        // the same scale, including when the page is turned or fit to width.
        let scale = layout_scale * ppp;
        // Its layers being faded apart, drawn straight each frame: squares
        // would each be drawn again for every step of the slider.
        if whole && worth_tiling(&uploaded) && now >= doc.render.fading_until {
            let (tiles, complete) = self.tiles_for(&mut doc.render.gpu_tiles, page, &uploaded, size, rect, visible, turns, ppp, scale, now, budget);
            if !complete {
                painter.ctx().request_repaint();
            }
            // An overlay's squares show only once they're all there: its layers
            // multiply, so what shows through the gaps would muddy them. Until
            // then it's drawn straight, the squares carrying on underneath.
            if complete || doc.overlay.is_none() {
                let callback = egui_glow::CallbackFn::new(move |info, painter| {
                    let ppp = info.pixels_per_point;
                    let viewport = info.viewport_in_pixels();
                    let screen = [viewport.width_px as f32, viewport.height_px as f32];
                    // On whole pixels, so each square's pixels land on the
                    // screen's rather than blurring across them.
                    let left = (rect.min.x * ppp - viewport.left_px as f32).round();
                    let top = (rect.min.y * ppp - viewport.top_px as f32).round();
                    for tile in &tiles {
                        renderer.blit(painter.gl(), tile.texture, [left + tile.at[0], top + tile.at[1], tile.at[2], tile.at[3]], screen, tile.nearest);
                    }
                    renderer.paint_marks(painter.gl(), &marks, page_to_pixels(size, scale, left, top, turns), screen, scale);
                });
                painter.add(egui::PaintCallback { rect: visible, callback: Arc::new(callback) });
                return complete;
            }
        }
        let callback = egui_glow::CallbackFn::new(move |info, painter| {
            let ppp = info.pixels_per_point;
            let viewport = info.viewport_in_pixels();
            // Page points to pixels in the viewport, whose origin is its
            // top left. Rotation changes the transform, not the scale.
            let left = rect.min.x * ppp - viewport.left_px as f32;
            let top = rect.min.y * ppp - viewport.top_px as f32;
            let page_to_pixels = page_to_pixels(size, scale, left, top, turns);
            renderer.paint(painter.gl(), &uploaded, &marks, page_to_pixels, [viewport.width_px as f32, viewport.height_px as f32], scale);
        });
        painter.add(egui::PaintCallback { rect: visible, callback: Arc::new(callback) });
        true
    }

    /// Lets go of the shapes of pages pdfium has taken over (too big for the
    /// GPU at this zoom) once pdfium has actually drawn them, so the page is
    /// never left without a drawing in between.
    pub(super) fn finish_handing_over(&self, doc: &mut Doc) {
        let drawn: Vec<usize> = doc
            .render.handing_over
            .iter()
            .copied()
            .filter(|page| doc.render.textures.get(page).is_some_and(|texture| texture.complete && texture.annotations))
            .collect();
        for page in drawn {
            if let Some(PageDrawing::Gpu { uploaded, .. }) = doc.render.drawing.get_mut(&page) {
                if let Some(uploaded) = uploaded.take() {
                    trace(format_args!("gpu: pdfium has drawn page {page}; let its shapes go, {} MB", uploaded.bytes() >> 20));
                    self.free(uploaded);
                }
            }
            doc.render.drawing.insert(page, PageDrawing::Pdfium);
            doc.render.handing_over.remove(&page);
        }
    }

    /// Lets go of the shapes of pages away from the view, farthest first,
    /// while those beyond its neighbours take more than `upload_budget` --
    /// and of any page shown from its thumbnail, wherever it is, since
    /// nothing draws from them.
    pub(super) fn keep_uploads_near(&self, doc: &mut Doc, first: usize, last: usize, from_thumbnails: &HashSet<usize>) {
        // A page shown from its thumbnail needs no shapes -- unless it was slow
        // to read, when they are kept for zooming in on it, within the budget
        // below like the pages away from the view. Otherwise zooming in on a
        // heavy sheet from far out showed its thumbnail stretched into blocks
        // for as long as the sheet took to read again.
        for &page in from_thumbnails.iter().filter(|page| !doc.render.slow_to_read.contains(page)) {
            if let Some(PageDrawing::Gpu { uploaded, .. }) = doc.render.drawing.get_mut(&page) {
                if let Some(uploaded) = uploaded.take() {
                    trace(format_args!("gpu: page {page} is shown from its thumbnail; let its shapes go, {} MB", uploaded.bytes() >> 20));
                    self.free(uploaded);
                }
            }
        }
        let distances = super::arrange::page_distances(doc.arrange.sheets(), first, last);
        let distance = |page: usize| distances.get(&page).copied().unwrap_or(usize::MAX);
        let mut far: Vec<(usize, usize, usize)> = doc
            .render.drawing
            .iter()
            .filter_map(|(&page, state)| match state {
                PageDrawing::Gpu { uploaded: Some(uploaded), .. } if distance(page) > KEEP_NEAR || from_thumbnails.contains(&page) => Some((distance(page), page, uploaded.bytes())),
                _ => None,
            })
            .collect();
        let mut total: usize = far.iter().map(|&(.., bytes)| bytes).sum();
        far.sort_unstable();
        while total > upload_budget() {
            let Some((_, page, bytes)) = far.pop() else { break };
            if let Some(PageDrawing::Gpu { uploaded, .. }) = doc.render.drawing.get_mut(&page) {
                if let Some(uploaded) = uploaded.take() {
                    self.free(uploaded);
                    trace(format_args!("gpu: let go of page {page}'s shapes, {} MB", bytes >> 20));
                }
            }
            total -= bytes;
        }
    }
}

impl App {
    /// Takes the pages read for the open document since the last frame, a
    /// frame's worth of uploading at a time.
    pub(super) fn receive_shapes(&mut self, ctx: &egui::Context) {
        let cache = self.cache.clone();
        if let (Some(gpu), Some(doc)) = (&self.gpu, self.doc.as_mut()) {
            if gpu.take_shapes(doc, ctx, cache.as_deref()) {
                ctx.request_repaint();
            }
            // Thumbnails read back from the cache for pages asked about.
            let now = ctx.input(|i| i.time);
            let read: Vec<(usize, [usize; 2], Vec<u8>)> = doc.render.thumbs.as_ref().map(|t| t.results.try_iter().collect()).unwrap_or_default();
            for (page, size, rgba) in read {
                if !doc.render.thumbnails.contains_key(&page) {
                    let texture = crate::worker::make_texture(ctx, format!("page-{page}-thumbnail"), size, &rgba);
                    doc.render.thumbnails.insert(page, super::Thumbnail { handle: texture, used: now });
                }
            }
        }
    }
}

/// Pixels a point images are kept at for a page read only to be thumbnailed:
/// the thumbnail is 320 pixels across, so this is as much as it shows.
const THUMBNAIL_DENSITY: f32 = 0.125;

/// Has one page that hasn't got a thumbnail read, so it has one before anyone
/// scrolls to it -- nearest the view first, and only while nothing else is
/// being read. Says whether it asked for one.
///
/// The page's shapes go up as any other page's, its thumbnail is taken from
/// them, and they are let go again with the rest of the pages away from the
/// view; read small, they cost a few megabytes. A page whose thumbnail can't
/// be had this way -- one pdfium has to draw -- is left, and gets one when
/// pdfium next draws it (`pool::keep_thumbnail`).
pub(super) fn read_a_thumbnail_ahead(doc: &mut Doc, near: usize, now: f64) -> bool {
    let Some(reader) = &doc.render.reader else { return false };
    if doc.render.uploading.is_some() || doc.render.drawing.values().any(|state| matches!(state, PageDrawing::Reading { asked: true, .. } | PageDrawing::Gpu { reading: true, .. })) {
        return false;
    }
    // Only the file's own pages have anything to read.
    let pages = doc.arrange.file_pages();
    let wanted = |page: &usize| {
        *page < pages && !doc.render.thumbnails.contains_key(page) && !doc.render.thumbs_ahead.contains(page) && !matches!(doc.render.drawing.get(page), Some(PageDrawing::Pdfium))
    };
    // Outwards from the view: after it, then before it, as loading ahead goes.
    let Some(page) = (0..pages).flat_map(|step| [near + step, near.wrapping_sub(step)]).find(wanted) else { return false };
    doc.render.thumbs_ahead.insert(page);
    if !reader.ask(page, THUMBNAIL_DENSITY, true) {
        return false;
    }
    doc.render.drawing.entry(page).or_insert(PageDrawing::Reading { since: now, asked: true });
    doc.render.reading = Some((page, true));
    trace(format_args!("gpu: reading page {page} ahead for its thumbnail"));
    true
}

/// Whether `page`, drawn at `scale` device pixels a point, is no wider than
/// its thumbnail -- which is then all the screen can show of it, so the page
/// needs neither its shapes nor an image of it.
pub(super) fn thumbnail_is_enough(doc: &Doc, page: usize, scale: f32) -> bool {
    // An overlay's thumbnail shows both sets whatever the slider says.
    if doc.overlay.is_some() {
        return false;
    }
    let width = doc.sizes.get(page).map_or(0.0, |size| size.x * scale);
    width <= THUMBNAIL_WIDTH as f32 && doc.render.thumbnails.contains_key(&page)
}

/// Whether the GPU draws over `page` as it's shown now: the whole page, or its
/// annotations over an image of the page drawn without them.
pub(super) fn draws_over(doc: &Doc, page: usize) -> bool {
    match doc.render.drawing.get(&page) {
        Some(PageDrawing::Gpu { whole, uploaded: Some(_), .. }) => *whole || doc.render.textures.get(&page).is_some_and(|t| !t.annotations),
        _ => false,
    }
}

/// A rectangle on screen as left, bottom, right and top in the points of the
/// page drawn at `page`, `size` points in size.
/// The affine taking a point of the page, in PDF user space, to a pixel in the
/// viewport -- as `[a, b, c, d, e, f]`, where `px = a*x + c*y + e` and
/// `py = b*x + d*y + f` (see `mat3` in the renderer).
///
/// `turns` quarter-turns clockwise. Page space has y upwards and the viewport
/// has y downwards, which is the flip in the unturned case; each further
/// quarter-turn hands the axes round and moves the origin to the corner the
/// page now starts from.
fn page_to_pixels(size: Vec2, scale: f32, left: f32, top: f32, turns: u8) -> [f32; 6] {
    let (w, h) = (size.x * scale, size.y * scale);
    match turns % 4 {
        1 => [0.0, scale, scale, 0.0, left, top],
        2 => [-scale, 0.0, 0.0, scale, left + w, top],
        3 => [0.0, -scale, -scale, 0.0, left + h, top + w],
        _ => [scale, 0.0, 0.0, -scale, left, top + h],
    }
}

/// A rectangle on screen as a box of the page in user space --
/// `[left, bottom, right, top]` -- undoing whatever turn the sheet is drawn
/// with. The inverse of `page_to_pixels`, in points rather than pixels.
fn page_points(page: Rect, size: Vec2, area: Rect, turns: u8) -> [f32; 4] {
    // Points across and down the sheet as it is drawn. A sheet on its side is
    // as wide as its page is tall, so the scale comes off the edge that is
    // across the screen.
    let across = if turns % 2 == 1 { size.y } else { size.x };
    let scale = page.width() / across;
    let corner = |sx: f32, sy: f32| {
        let (u, v) = ((sx - page.min.x) / scale, (sy - page.min.y) / scale);
        // Back to user space, where y counts upwards from the bottom.
        match turns % 4 {
            1 => (v, u),
            2 => (size.x - u, v),
            3 => (size.x - v, size.y - u),
            _ => (u, size.y - v),
        }
    };
    let (a, b) = (corner(area.min.x, area.min.y), corner(area.max.x, area.max.y));
    [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
}

/// Whether pdfium draws `page`'s annotations into its images: unless the GPU
/// draws them over an image of the page without.
pub(super) fn annotations_drawn(doc: &Doc, page: usize) -> bool {
    !matches!(doc.render.drawing.get(&page), Some(PageDrawing::Gpu { whole: false, .. }))
}

/// Whether the GPU draws the whole of `page` now, so pdfium needn't.
pub(super) fn drawn_whole(doc: &Doc, page: usize) -> bool {
    matches!(doc.render.drawing.get(&page), Some(PageDrawing::Gpu { whole: true, uploaded: Some(_), .. }))
}

/// The pages whose annotations the GPU draws over pdfium's drawing of them.
pub(super) fn pages_without_annotations(doc: &Doc) -> HashSet<usize> {
    doc.render.drawing.keys().copied().filter(|&page| !annotations_drawn(doc, page)).collect()
}

/// The shapes on the GPU now: how many pages, and the bytes they hold. The
/// graphics driver keeps copies of its own, so the process holds more.
pub(super) fn uploaded(doc: &Doc) -> (usize, usize) {
    let pages = doc.render.drawing.values().filter_map(|state| match state {
        PageDrawing::Gpu { uploaded: Some(uploaded), .. } => Some(uploaded.bytes()),
        _ => None,
    });
    pages.fold((0, 0), |(count, bytes), page| (count + 1, bytes + page))
}

/// The pages the GPU draws whole now, which pdfium needn't draw. A page being
/// handed to pdfium isn't one of them: it is still drawn from its shapes, but
/// pdfium is drawing it as well, and takes over when it's done.
pub(super) fn pages_drawn_whole(doc: &Doc) -> HashSet<usize> {
    doc.render.drawing.keys().copied().filter(|&page| drawn_whole(doc, page) && !doc.render.handing_over.contains(&page)).collect()
}


/// Asks for `page`'s shapes if they're needed, and says whether drawing the
/// page should wait for them. Only one page is read and uploaded at a time,
/// the pages in view first, so only one page's shapes are ever in hand; the
/// rest wait their turn. A page whose drawing a save made out of date is read
/// again while its old drawing stays up.
/// The densest images `page`'s shapes can hold and still fit the GPU, from what
/// they came to when it was last read -- `density` if they fit at it, a coarser
/// step if not, and `None` if even the coarsest is too much. Reading a drawing
/// sheet's photos at the deepest zoom comes to hundreds of megabytes and takes
/// 600 ms to find out, so once a page has been read at any zoom it isn't read
/// again at a size that wouldn't fit.
fn density_that_fits(doc: &Doc, page: usize, density: f32) -> Option<f32> {
    let Some(sizes) = doc.render.shape_sizes.get(&page) else { return Some(density) };
    let steps = density_steps();
    steps.rev().find(|&step| step <= density && sizes.at(step) <= whole_page_most())
}

pub(super) fn wait_for_shapes(doc: &mut Doc, page: usize, now: f64, density: f32, moving: bool, wanted_more: &[usize]) -> bool {
    let Some(reader) = &doc.render.reader else { return false };
    let fits = density_that_fits(doc, page, density);
    // Zoomed in past what the page's images can be held at, pdfium takes it
    // over, since only pdfium can draw them this sharp. The shapes keep drawing
    // it meanwhile, with their images as sharp as they fit: every line and
    // letter is exactly right, and photos come good when pdfium arrives, which
    // on a sheet like this takes a second or more.
    let mut over_to_pdfium = false;
    let density = match fits {
        Some(fits) => {
            over_to_pdfium = fits < density;
            if over_to_pdfium {
                if doc.render.handing_over.insert(page) {
                    trace(format_args!("gpu: page {page} is too big for the GPU at {density} px a point; drawn at {fits} while pdfium takes it over"));
                }
            } else {
                // Zoomed back out before pdfium got there, it keeps its shapes.
                doc.render.handing_over.remove(&page);
            }
            fits
        }
        None => {
            let has_shapes = matches!(doc.render.drawing.get(&page), Some(PageDrawing::Gpu { uploaded: Some(_), .. }));
            if has_shapes {
                if doc.render.handing_over.insert(page) {
                    trace(format_args!("gpu: page {page} is too big for the GPU at {density} px a point; pdfium takes it over"));
                }
            } else {
                doc.render.drawing.insert(page, PageDrawing::Pdfium);
            }
            return false;
        }
    };
    // A page pdfium has drawn stays drawn by it: it is sharper than the shapes
    // could be at this zoom, which is why it was handed over. Zoomed back out to
    // where the shapes fit again, it is worth another look.
    if matches!(doc.render.drawing.get(&page), Some(PageDrawing::Pdfium)) {
        let worth_another_look =
            !over_to_pdfium && doc.render.shape_sizes.contains_key(&page) && !doc.render.left_to_pdfium.contains(&page);
        if !worth_another_look {
            doc.render.handing_over.remove(&page);
            return false;
        }
        doc.render.drawing.remove(&page);
    }
    let busy = doc.render.drawing.values().any(|state| matches!(state, PageDrawing::Reading { asked: true, .. } | PageDrawing::Gpu { reading: true, .. }));
    // Zoomed in past what the page's images were kept at, it is read again at
    // the density the zoom shows, its old shapes staying up meanwhile. Not
    // while the zoom is still moving, though: the page would be read again at
    // every step it passed through, each read outliving the zoom that asked for
    // it. Whatever is up keeps drawing until the view lands.
    // A page whose images wouldn't come out noticeably sharper -- none, all of
    // them already as big as they are, or too little of them to see -- isn't
    // read again (`Sizes::sharper`): a page of a million outlined triangles
    // takes 2 s to read, and every square of it has to be drawn again after.
    let sharper = |at: f32| doc.render.shape_sizes.get(&page).is_none_or(|sizes| sizes.sharper(density, at));
    let coarse = !moving && matches!(doc.render.drawing.get(&page), Some(PageDrawing::Gpu { density: at, .. }) if *at < density && sharper(*at));
    let stale = doc.render.redraw.contains(&page) || coarse;
    // The page being read stops for this one if this one is wanted more --
    // `wanted_more` are the pages that come before it -- or the other is read
    // only for its thumbnail. A sheet of two million objects takes seconds to
    // read, and one that was ahead of the view when it was asked for, or
    // being thumbnailed, held up every page looked at meanwhile.
    let needs_reader = match doc.render.drawing.get(&page) {
        None => true,
        Some(PageDrawing::Reading { asked, .. }) => !asked,
        Some(PageDrawing::Gpu { uploaded, reading, .. }) => (uploaded.is_none() || stale) && !reading,
        Some(PageDrawing::Pdfium) => false,
    };
    let outranked = doc.render.reading.is_some_and(|(on, thumbnail)| on != page && (thumbnail || !wanted_more.contains(&on)));
    if busy && needs_reader && outranked {
        reader.give_way.store(true, Ordering::Relaxed);
    }
    match doc.render.drawing.get_mut(&page) {
        // A page whose turn hasn't come is still on the clock: its wait runs
        // from now, so the pages in view behind a heavy one aren't held up for
        // as long as that one takes to read.
        None if busy => {
            doc.render.drawing.insert(page, PageDrawing::Reading { since: now, asked: false });
            true
        }
        None => {
            let asked = reader.ask(page, density, false);
            if asked {
                doc.render.reading = Some((page, false));
                doc.render.drawing.insert(page, PageDrawing::Reading { since: now, asked });
            }
            asked
        }
        Some(PageDrawing::Reading { since, asked }) => {
            if !*asked && !busy {
                *asked = reader.ask(page, density, false);
                if *asked {
                    doc.render.reading = Some((page, false));
                }
            }
            now - *since < SHAPES_WAIT
        }
        Some(PageDrawing::Gpu { uploaded, reading, .. }) if uploaded.is_none() || stale => {
            if !*reading && !busy {
                // Read again for being too coarse, nothing coarser will do.
                let least = if coarse && uploaded.is_some() { density } else { 0.0 };
                *reading = reader.ask_at_least(page, density, false, least);
                if *reading {
                    doc.render.reading = Some((page, false));
                }
            }
            false
        }
        Some(_) => false,
    }
}


/// The lines of a page's shapes, indexed for snapping: strokes only, since a
/// fill reaches the GPU as triangles whose inner edges are nothing anyone
/// would snap to. In the page's own space, as the shapes are.
pub(super) fn snap_index(shapes: &Shapes) -> SnapIndex {
    let lines = shapes.primitives.iter().filter(|p| {
        let style = shapes.style_of(p);
        !style.is_triangle() && !style.is_image()
    });
    SnapIndex::build(lines.map(|p| {
        let [a, b, _] = p.points;
        [Pt::new(f64::from(a[0]), f64::from(a[1])), Pt::new(f64::from(b[0]), f64::from(b[1]))]
    }))
}

/// Memory for the lines of pages kept ready to snap to. A dense drawing sheet
/// of 400,000 lines takes 8 MB, so this holds the pages around the view.
const SNAP_BUDGET: usize = 64 * 1024 * 1024;

/// Asks for page `page`'s lines to snap to, unless they're in hand already or
/// the reader is busy. The page is read again for them, which also refreshes
/// what draws it; pages pdfium draws have no lines to offer.
pub(super) fn want_snapping(doc: &mut Doc, page: usize, density: f32) {
    if doc.render.snap.contains_key(&page) || doc.render.snap_asked.contains(&page) || doc.render.left_to_pdfium.contains(&page) {
        return;
    }
    let busy = doc.render.reading.is_some()
        || doc.render.drawing.values().any(|state| matches!(state, PageDrawing::Reading { asked: true, .. } | PageDrawing::Gpu { reading: true, .. }));
    if busy {
        return;
    }
    let Some(reader) = &doc.render.reader else { return };
    if reader.ask(page, density, false) {
        doc.render.snap_asked.insert(page);
        doc.render.reading = Some((page, false));
    }
}

/// Lets go of the lines of pages furthest from the view, over `SNAP_BUDGET`.
pub(super) fn trim_snapping(doc: &mut Doc, current: usize) {
    let mut kept: Vec<(usize, usize, usize)> =
        doc.render.snap.iter().map(|(&page, index)| (page.abs_diff(current), page, index.bytes())).collect();
    kept.sort_unstable();
    let mut total = 0;
    for (_, page, bytes) in kept {
        total += bytes;
        if total > SNAP_BUDGET {
            doc.render.snap.remove(&page);
            doc.render.snap_asked.remove(&page);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn a_page_may_take_more_of_the_gpu_the_more_memory_is_free() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(whole_page_most_for(2 * 1024 * MB), 256 * MB as usize, "never less than before");
        assert_eq!(whole_page_most_for(8 * 1024 * MB), 512 * MB as usize);
        assert_eq!(whole_page_most_for(64 * 1024 * MB), 1024 * MB as usize, "never more than a gigabyte");
        assert_eq!(whole_page_most_for(u64::MAX), 1024 * MB as usize, "no answer from the system");
    }

    #[test]
    fn shapes_are_kept_when_they_come_back_sooner_than_the_page_reads() {
        let mb = |n: usize| n << 20;
        assert!(worth_keeping(mb(84), 4443.0), "a sheet of a million and a half fills");
        assert!(worth_keeping(mb(18), 163.0), "a drawing sheet at fit width");
        assert!(!worth_keeping(mb(211), 163.0), "the same sheet zoomed right in");
    }

    fn calibration() -> Calibration {
        Calibration { log_ratio: 0.0, free: Vec::new(), waiting: Default::default(), untimed: true }
    }

    #[test]
    fn the_budget_learns_how_fast_this_gpu_really_is_within_a_few_draws() {
        let mut c = calibration();
        assert_eq!(c.ratio(), 1.0, "it starts where the estimates are");
        // Squares estimated at 3,000 us that really take 100.
        for _ in 0..12 {
            c.learn(100.0, 3000.0);
        }
        assert!((c.ratio() - 1.0 / 30.0).abs() < 0.01, "about a thirtieth: {}", c.ratio());
        // A frame's still budget is then thirty times the estimated work, and
        // the clock still has the last word.
        let budget = DrawBudget::new(false, c.ratio());
        assert!(budget.available() > DRAW_STILL * 20.0 && budget.available() <= DRAW_STILL / c.ratio());
        // Cut short by a frame that has to make the next refresh.
        let soon = DrawBudget::new(true, c.ratio()).until(Some(Instant::now()));
        assert!(soon.available() <= 0.0, "past its deadline, nothing more is drawn");
        assert!(!soon.drew());
        // A slow GPU is learnt as quickly, and a nonsense timing can't run away.
        for _ in 0..40 {
            c.learn(1.0e9, 10.0);
        }
        assert_eq!(c.ratio(), 4.0);
        for _ in 0..40 {
            c.learn(0.0, 1.0e9);
        }
        assert_eq!(c.ratio(), 0.01);
    }

    #[test]
    fn a_page_is_read_again_only_when_its_images_would_come_out_noticeably_sharper() {
        let mb = |n: usize| n << 20;
        // A heavy sheet of lines with a little picture on it: 279 MB of lines,
        // and a picture that grows by less than a megabyte a step.
        let mut steps = [0; IMAGE_DENSITIES.len() + 1];
        for (i, bytes) in steps.iter_mut().enumerate() {
            *bytes = mb(279) + (i + 1) * mb(1) / 2;
        }
        let lines = Sizes { at_steps: steps, other: mb(279) };
        assert!(!lines.sharper(4.0, 2.0) && !lines.sharper(MOST_IMAGE_DENSITY, 2.0), "not read again for a smudge");
        // A scanned sheet, all picture, quadrupling with each step.
        let mut steps = [0; IMAGE_DENSITIES.len() + 1];
        for (i, bytes) in steps.iter_mut().enumerate() {
            *bytes = mb(1) + (mb(1) << (2 * i)).min(mb(900));
        }
        let scan = Sizes { at_steps: steps, other: mb(1) };
        assert!(scan.sharper(4.0, 2.0), "read again, much sharper");
        assert!(!scan.sharper(2.0, 2.0), "not at the density it has");
    }

    #[test]
    fn screen_rectangles_become_page_points_from_the_bottom_left() {
        // A 100 x 50 point page drawn twice its size at 10, 20 on screen.
        let page = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 100.0));
        let area = Rect::from_min_max(pos2(30.0, 40.0), pos2(50.0, 60.0));
        assert_eq!(page_points(page, vec2(100.0, 50.0), area, 0), [10.0, 30.0, 20.0, 40.0]);
    }
}

#[cfg(test)]
mod turned_transform_tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    /// Every corner of the page, through the transform, lands on the corner of
    /// the sheet the turn puts it at. The matrix is `[a, b, c, d, e, f]` with
    /// `px = a*x + c*y + e` and `py = b*x + d*y + f`; page space has y upwards
    /// and the viewport has it downwards.
    fn at(size: Vec2, scale: f32, turns: u8, x: f32, y: f32) -> (f32, f32) {
        let [a, b, c, d, e, f] = page_to_pixels(size, scale, 0.0, 0.0, turns);
        (a * x + c * y + e, b * x + d * y + f)
    }

    #[test]
    fn an_unturned_page_stands_the_way_the_file_holds_it() {
        let size = vec2(100.0, 200.0);
        // Page bottom-left is the sheet's bottom-left; page top-left its top-left.
        assert_eq!(at(size, 2.0, 0, 0.0, 0.0), (0.0, 400.0));
        assert_eq!(at(size, 2.0, 0, 0.0, 200.0), (0.0, 0.0));
        assert_eq!(at(size, 2.0, 0, 100.0, 200.0), (200.0, 0.0));
    }

    #[test]
    fn a_quarter_turn_clockwise_lays_the_page_on_its_side() {
        let size = vec2(100.0, 200.0);
        // Turned clockwise, the page's left-hand edge becomes the sheet's top,
        // so the sheet is 200 across and 100 down at scale 1.
        assert_eq!(at(size, 1.0, 1, 0.0, 0.0), (0.0, 0.0), "page bottom-left goes to the sheet's top-left");
        assert_eq!(at(size, 1.0, 1, 0.0, 200.0), (200.0, 0.0), "page top-left goes to the top-right");
        assert_eq!(at(size, 1.0, 1, 100.0, 200.0), (200.0, 100.0), "page top-right goes to the bottom-right");
        assert_eq!(at(size, 1.0, 1, 100.0, 0.0), (0.0, 100.0), "page bottom-right goes to the bottom-left");
    }

    #[test]
    fn every_turn_fills_the_sheet_and_no_more() {
        let size = vec2(100.0, 200.0);
        for turns in 0..4 {
            let corners = [(0.0, 0.0), (100.0, 0.0), (0.0, 200.0), (100.0, 200.0)];
            let placed: Vec<(f32, f32)> = corners.iter().map(|&(x, y)| at(size, 1.0, turns, x, y)).collect();
            let (xs, ys): (Vec<f32>, Vec<f32>) = placed.iter().copied().unzip();
            let span = |v: &[f32]| v.iter().copied().fold(f32::NEG_INFINITY, f32::max) - v.iter().copied().fold(f32::INFINITY, f32::min);
            let (across, down) = if turns % 2 == 1 { (200.0, 100.0) } else { (100.0, 200.0) };
            assert_eq!((span(&xs), span(&ys)), (across, down), "turn {turns}");
            assert_eq!((xs.iter().copied().fold(f32::INFINITY, f32::min), ys.iter().copied().fold(f32::INFINITY, f32::min)), (0.0, 0.0), "turn {turns} starts at the corner");
        }
    }

    /// The screen-to-page direction undoes the page-to-screen one, so a
    /// highlight handed to the GPU covers what the user sees it covering.
    #[test]
    fn marks_come_back_to_the_part_of_the_page_they_cover() {
        let size = vec2(100.0, 200.0);
        // A sheet turned clockwise: 200 across, 100 down, at the origin.
        let sheet = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        // Turned clockwise the page's bottom edge becomes the sheet's left, so
        // the left-hand quarter of the sheet is the bottom quarter of the page
        // -- 0 to 50 up a page 200 tall.
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(50.0, 100.0));
        assert_eq!(page_points(sheet, size, area, 1), [0.0, 0.0, 100.0, 50.0]);
    }
}

/* ------------------------------------------------------------------ *
 * Clips
 * ------------------------------------------------------------------ */

/// GPU memory for clips' drawings, past which those drawn longest ago are
/// let go; they're read again from the PDF each clip carries if they come
/// back into view.
const CLIP_MEMORY: usize = 256 * 1024 * 1024;

/// The most one clip's drawing may take on the GPU. Its images are kept as
/// sharp as fits in this: read at full sharpness, a sheet's worth of photos
/// came to 529 MB, past `CLIP_MEMORY` on its own.
const ONE_CLIP_MOST: usize = 128 * 1024 * 1024;

/// A clip's shapes from the PDF it carries, its images as sharp as fits in
/// `ONE_CLIP_MOST`. Read first at a density that's cheap whatever it holds;
/// what it comes to says what it would at the others (`Sizes`), so it's read
/// again only if something sharper fits.
fn read_clip(pdf: &[u8]) -> Result<Shapes, String> {
    const FIRST: f32 = 1.0;
    let (shapes, _) = gpu_lines::clip_shapes(pdf, TOLERANCE, FIRST)?;
    if shapes.image_sizes.is_empty() {
        return Ok(shapes);
    }
    let sizes = Sizes::of(&shapes, FIRST);
    let sharpest = density_steps().rev().find(|&step| sizes.at(step) <= ONE_CLIP_MOST).unwrap_or(FIRST);
    if sharpest <= FIRST {
        return Ok(shapes);
    }
    trace(format_args!("gpu: reading a clip's images again at {sharpest} px a point"));
    gpu_lines::clip_shapes(pdf, TOLERANCE, sharpest).map(|(shapes, _)| shapes)
}

/// The drawings of the clips on the pages, on the GPU, by `ClipArt::id`: a
/// clip is read from the PDF it carries once, on a thread of its own, and
/// sent up a piece a frame like a page. Moving, resizing or cropping one
/// changes draw parameters only, so nothing is read or sent again.
#[derive(Default)]
pub(super) struct ClipDrawings {
    loader: Option<ClipLoader>,
    states: HashMap<u64, ClipState>,
    /// Read, waiting their turn to go up, and the one going up.
    waiting: Vec<(u64, Prepared)>,
    uploading: Option<(u64, Upload)>,
}

struct ClipLoader {
    requests: Sender<(u64, Arc<Vec<u8>>)>,
    results: Receiver<(u64, Result<Prepared, String>)>,
}

enum ClipState {
    Reading,
    Ready { uploaded: Arc<Uploaded>, used: f64 },
    Failed,
}

/// Where a clip's drawing is up to.
pub(super) enum ClipShown {
    Ready(Arc<Uploaded>),
    /// Being read or sent up: shown as its outline meanwhile.
    Coming,
    /// Its PDF couldn't be read.
    Failed,
}

impl Gpu {
    /// Clip `art`'s drawing, asking for it if it hasn't been.
    pub(super) fn clip_drawing(&self, clips: &mut ClipDrawings, art: &markup_model::ClipArt, now: f64, ctx: &egui::Context) -> ClipShown {
        match clips.states.get_mut(&art.id) {
            Some(ClipState::Ready { uploaded, used }) => {
                *used = now;
                return ClipShown::Ready(Arc::clone(uploaded));
            }
            Some(ClipState::Reading) => return ClipShown::Coming,
            Some(ClipState::Failed) => return ClipShown::Failed,
            None => {}
        }
        let loader = clips.loader.get_or_insert_with(|| {
            let (requests, asked) = mpsc::channel::<(u64, Arc<Vec<u8>>)>();
            let (found, results) = mpsc::channel();
            let ctx = ctx.clone();
            let run = move || {
                for (id, pdf) in asked {
                    let started = Instant::now();
                    let read = read_clip(&pdf).map(Prepared::new);
                    trace(format_args!("gpu: read a clip's drawing in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0));
                    if found.send((id, read)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            };
            if let Err(e) = std::thread::Builder::new().name("clips".into()).spawn(run) {
                trace(format_args!("gpu: could not start reading clips: {e}"));
            }
            ClipLoader { requests, results }
        });
        let asked = loader.requests.send((art.id, Arc::clone(&art.pdf))).is_ok();
        clips.states.insert(art.id, if asked { ClipState::Reading } else { ClipState::Failed });
        ClipShown::Coming
    }

    /// Takes the clips read since the last frame, sends a frame's worth of
    /// them up, and lets go of those drawn longest ago past `CLIP_MEMORY`.
    pub(super) fn advance_clips(&self, clips: &mut ClipDrawings, now: f64, ctx: &egui::Context) {
        if let Some(loader) = &clips.loader {
            for (id, read) in loader.results.try_iter() {
                match read {
                    Ok(prepared) => clips.waiting.push((id, prepared)),
                    Err(e) => {
                        trace(format_args!("gpu: a clip's drawing couldn't be read: {e}"));
                        clips.states.insert(id, ClipState::Failed);
                    }
                }
            }
        }
        let started = Instant::now();
        while started.elapsed() < UPLOAD_PER_FRAME {
            let Some((id, mut upload)) = clips.uploading.take().or_else(|| {
                let (id, prepared) = clips.waiting.pop()?;
                match self.renderer.begin_upload(&self.gl, prepared) {
                    Ok(upload) => Some((id, upload)),
                    Err(e) => {
                        trace(format_args!("gpu: a clip's drawing couldn't be sent up: {e}"));
                        clips.states.insert(id, ClipState::Failed);
                        None
                    }
                }
            }) else {
                break;
            };
            if upload.step(&self.gl, UPLOAD_PIECE) {
                clips.states.insert(id, ClipState::Ready { uploaded: Arc::new(upload.finish()), used: now });
            } else {
                clips.uploading = Some((id, upload));
            }
        }
        if clips.uploading.is_some() || !clips.waiting.is_empty() {
            ctx.request_repaint();
        }
        let bytes = |state: &ClipState| match state {
            ClipState::Ready { uploaded, .. } => uploaded.bytes(),
            _ => 0,
        };
        let mut total: usize = clips.states.values().map(bytes).sum();
        if total <= CLIP_MEMORY {
            return;
        }
        let mut oldest: Vec<(f64, u64)> = clips
            .states
            .iter()
            // Never one shown in the last few seconds: let go and read again
            // every frame, a big clip flickered.
            .filter_map(|(&id, state)| match state {
                ClipState::Ready { used, .. } if *used < now - 5.0 => Some((*used, id)),
                _ => None,
            })
            .collect();
        oldest.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, id) in oldest {
            if total <= CLIP_MEMORY {
                break;
            }
            if let Some(ClipState::Ready { uploaded, .. }) = clips.states.remove(&id) {
                total -= uploaded.bytes();
                self.free(uploaded);
            }
        }
    }

    /// Paints a clip's drawing, `to_screen` taking its points to screen
    /// points as `[a, b, c, d, e, f]`, within `within` on screen. The crop
    /// stays in drawing points, separate from the screen-aligned viewport.
    pub(super) fn paint_clip(&self, painter: &egui::Painter, uploaded: Arc<Uploaded>, to_screen: [f64; 6], within: Rect, crop: Option<[f32; 4]>, dim_hidden: bool) {
        let renderer = Arc::clone(&self.renderer);
        let callback = egui_glow::CallbackFn::new(move |info, painter| {
            let ppp = f64::from(info.pixels_per_point);
            let viewport = info.viewport_in_pixels();
            let [a, b, c, d, e, f] = to_screen;
            let to_pixels = [a * ppp, b * ppp, c * ppp, d * ppp, e * ppp - f64::from(viewport.left_px), f * ppp - f64::from(viewport.top_px)].map(|v| v as f32);
            // Pixels a point of the drawing covers, for its hairlines.
            let scale = ((a * d - b * c).abs().sqrt() * ppp) as f32;
            let screen = [viewport.width_px as f32, viewport.height_px as f32];
            if let Some(crop) = crop {
                renderer.paint_cropped(painter.gl(), &uploaded, to_pixels, screen, scale, crop, if dim_hidden { 0.25 } else { 0.0 });
            } else {
                renderer.paint(painter.gl(), &uploaded, &[], to_pixels, screen, scale);
            }
        });
        painter.add(egui::PaintCallback { rect: within, callback: Arc::new(callback) });
    }
}
