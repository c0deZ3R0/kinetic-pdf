//! The PDFium thread, including sheet-order-dependent field publication.
//!
//! pdfium is not thread-safe -- pdfium-render serialises every call behind one
//! global lock -- so a pool of render threads would only queue up behind each
//! other. Instead one thread owns the library and the open document, and the
//! UI talks to it over channels. The UI thread never waits on it.
//!
//! Pages are drawn in other processes when they can be (pool.rs): a thread in
//! front of this one sends page renders to the helpers and everything else
//! here. This thread draws pages itself only if no helper could start.
//!
//! Whenever a page is loaded for its text (display, control reads, search), its
//! highlights and geometry are read from the same load and sent first, so the
//! UI never holds text positions without the page's visible box. Explicit
//! assistant renders also publish geometry here and never use view textures.
//!
//! PATH: src/worker.rs
//! CONSUMED BY: app and protocol integration tests.
//! Native signature/form hints keep pending inputs locked; PDFium-free field
//! inventory runs on a bounded latest-job service, not the rendering thread.
//! Discovery is not validation. Explicit SaveAs/extraction additionally guard
//! destination bytes and source aliases via output_safety; ordinary Save retains
//! its existing source comparison and atomic replacement without export scans.
//! Field numbering refreshed after rearrange/extract rewrites bound frames in
//! their own /Annots slots and window stacking order (`append_stacked`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use pdfium_render::prelude::*;

use crate::annots;
use crate::cache::{self, Cache, Key};
use crate::helper::Target;
use crate::pool::{self, Helpers};
use crate::domain::{Markup, Measurements, PageGeometry, PageNotes, SearchHit, TextChar};
use crate::protocol::{Reply, Request};
use crate::raster::Tile;
use crate::selection;

mod assistant;

/// A search stops collecting after this many matches; a one-letter query in
/// a long document would otherwise produce more than anyone could step through.
pub const MAX_SEARCH_HITS: usize = 5000;

/// Memory for page text kept after it is first extracted. Enough for the
/// whole text of most documents; beyond it, pages are extracted each time.
const TEXT_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Pages kept loaded after use; see `Loaded::page`.
const OPEN_PAGES: usize = 6;

/// Memory allowed for pages kept loaded. pdfium keeps the images it decoded to
/// draw a page until the page is closed: a few MB for a text page, but 150-400
/// MB for a large drawing, so on a drawing set this limit is reached long
/// before `OPEN_PAGES` is.
const OPEN_PAGE_BYTES: usize = 512 * 1024 * 1024;

/// A page kept loaded, and the memory it holds.
struct OpenPage<'a> {
    index: usize,
    page: PdfPage<'a>,
    /// Measured: the process's private memory taken by loading the page and by
    /// drawing it. Other threads allocate too, so this can overstate it, which
    /// only closes pages sooner.
    bytes: usize,
}

/// How often a page that is slow to draw sends what it has drawn so far.
const PARTIAL_EVERY: Duration = Duration::from_millis(250);

/// What the UI wants drawn. Shared rather than sent, so the worker always sees
/// the latest: work for a page scrolled past is dropped instead of done for
/// nobody, and the page the view stopped on goes first.
#[derive(Default)]
pub struct Wanted {
    pub generation: u64,
    /// Most wanted first: the pages in view from the middle out, then the
    /// pages being loaded ahead.
    pub pages: Vec<usize>,
    /// The view is moving too fast to read, or a zoom is settling, so
    /// background work waits rather than holding up the page the view stops
    /// on.
    pub moving: bool,
    /// Every page's drawing scale at the current zoom, for drawing pages
    /// ahead into the cache. Replaced only when the zoom or layout changes.
    pub render_scales: Arc<Vec<f32>>,
    /// Pages whose annotations the app draws itself, so pdfium draws them
    /// without. Replaced only when it changes.
    pub without_annotations: Arc<HashSet<usize>>,
    /// Pages the app draws whole itself, so pdfium needn't draw them ahead.
    /// Replaced only when it changes.
    pub drawn_whole: Arc<HashSet<usize>>,
    /// Whether the lines of pages being read are indexed for snapping, which
    /// a measurement tool wants and nothing else does.
    pub snapping: bool,
    /// Whether the helpers leave the rest of the document undrawn, as they do
    /// while the app draws pages itself: pages it draws need nothing from
    /// them, and which those are is only known as each is read.
    pub skip_drawing_ahead: bool,
}

impl Wanted {
    /// Whether pdfium draws `page`'s annotations.
    pub fn draws_annotations(&self, page: usize) -> bool {
        !self.without_annotations.contains(&page)
    }

    /// Where `page` comes in the order, if it is wanted at all.
    pub fn rank(&self, generation: u64, page: usize) -> Option<usize> {
        if self.generation != generation {
            return None;
        }
        self.pages.iter().position(|&p| p == page)
    }
}

struct Loaded<'a> {
    generation: u64,
    path: PathBuf,
    /// The exact revision shared with background readers and the UI.
    snapshot: crate::document::Snapshot,
    /// Private once-set inventory authority for this immutable revision.
    signatures: crate::signature_discovery::Status,
    /// Pages kept loaded, least recently used first. Declared before `doc` so
    /// they are closed before it: a page must never outlive its document.
    open_pages: Vec<OpenPage<'a>>,
    /// The copy used for display, with highlights stripped page by page as
    /// they are first rendered.
    doc: PdfDocument<'a>,
    stripped: HashSet<usize>,
    /// Whether each page's highlights have been read and sent to the UI. A
    /// page is always read before it is stripped for display, or its
    /// highlights would be gone.
    scanned: Vec<bool>,
    unscanned: usize,
    /// How far the background read of highlights has got.
    scan_next: usize,
    /// Page text already extracted; see `text`.
    text_cache: HashMap<usize, Arc<Vec<TextChar>>>,
    text_cache_bytes: usize,
    /// Whether pages loaded to read their text stay open for drawing. Not
    /// while the app draws pages itself: loading a dense drawing holds
    /// hundreds of MB that nothing would use.
    keep_open: bool,
}

impl<'a> Loaded<'a> {
    /// A page, from those kept loaded or loaded now. Loading parses the page's
    /// content -- 9 ms for a typical drawing, most of a second for a dense one
    /// -- and pdfium keeps nothing between loads, so the most recently used pages
    /// stay open: reading a page's highlights, extracting its text and
    /// rendering it come together, and zooming re-renders the same pages. They
    /// are limited by count and by estimated memory, oldest closed first; the
    /// page just asked for always stays.
    fn page(&mut self, index: usize) -> Option<&mut PdfPage<'a>> {
        match self.open_pages.iter().position(|p| p.index == index) {
            Some(position) => {
                let entry = self.open_pages.remove(position);
                self.open_pages.push(entry);
            }
            None => {
                let before = private_bytes();
                let page = self.doc.pages().get(index as PdfPageIndex).ok()?;
                let bytes = private_bytes().saturating_sub(before);
                self.open_pages.push(OpenPage { index, page, bytes });
                trace(format_args!("worker: loaded page {index}, {} MB", bytes >> 20));
                self.close_over_budget();
            }
        }
        self.open_pages.last_mut().map(|p| &mut p.page)
    }

    /// Adds memory an open page took on after loading -- the images pdfium
    /// decoded to draw it -- then closes pages over the limits.
    fn grew(&mut self, index: usize, bytes: usize) {
        if let Some(open) = self.open_pages.iter_mut().find(|p| p.index == index) {
            open.bytes += bytes;
            trace(format_args!("worker: page {index} took {} MB more to draw, {} MB in all", bytes >> 20, open.bytes >> 20));
        }
        self.close_over_budget();
    }

    /// Closes page `index`, if it's open.
    fn close(&mut self, index: usize) {
        if let Some(position) = self.open_pages.iter().position(|p| p.index == index) {
            let closed = self.open_pages.remove(position);
            trace(format_args!("worker: closed page {index} after reading its text, which held {} MB", closed.bytes >> 20));
        }
    }

    /// Closes the least recently used pages while there are more than
    /// `OPEN_PAGES` or they hold more than `OPEN_PAGE_BYTES`. The most recently
    /// used page always stays.
    fn close_over_budget(&mut self) {
        while self.open_pages.len() > 1
            && (self.open_pages.len() > OPEN_PAGES || self.open_pages.iter().map(|p| p.bytes).sum::<usize>() > OPEN_PAGE_BYTES)
        {
            let closed = self.open_pages.remove(0);
            trace(format_args!("worker: closed page {}, which held {} MB", closed.index, closed.bytes >> 20));
        }
    }

    /// A page's highlights and geometry, unless they have already been read.
    /// `keep` says whether the page is about to be used again, as when it is
    /// read just before being drawn; otherwise -- the background scan -- a page
    /// not already open is loaded just for this and closed again, rather than
    /// holding memory for a page nobody may look at.
    fn scan_page(&mut self, page: usize, keep: bool) -> Option<(PageNotes, Option<PageGeometry>)> {
        if self.scanned.get(page).copied().unwrap_or(true) {
            return None;
        }
        self.scanned[page] = true;
        self.unscanned -= 1;
        let read = if keep || self.open_pages.iter().any(|p| p.index == page) {
            self.page(page).map(|loaded| annots::read_loaded_page(loaded, page))
        } else {
            let read = self.doc.pages().get(page as PdfPageIndex).ok().map(|loaded| annots::read_loaded_page(&loaded, page));
            trace(format_args!("worker: scanned page {page} for highlights, not kept"));
            read
        };
        Some(match read {
            Some((notes, geometry)) => (notes, Some(geometry)),
            None => (PageNotes::default(), None),
        })
    }

    /// Get a page ready to draw: its highlights read first, returned for
    /// sending, then deleted from this display copy the first time.
    fn prepare(&mut self, page: usize) -> Option<(PageNotes, Option<PageGeometry>)> {
        let scanned = self.scan_page(page, true);
        if self.stripped.insert(page) {
            if let Some(loaded) = self.page(page) {
                annots::strip_loaded_page(loaded);
            }
        }
        scanned
    }

    /// A page's text. Extracting it means loading the page -- tens of
    /// milliseconds for a large drawing -- so it is kept for later searches
    /// and views, while the cache has room. Saves invalidate pages whose
    /// drawing changed, including text removed by Cut and Erase.
    fn text(&mut self, page: usize) -> Arc<Vec<TextChar>> {
        if let Some(chars) = self.text_cache.get(&page) {
            return Arc::clone(chars);
        }
        let chars = Arc::new(self.page(page).and_then(|loaded| annots::chars_of(loaded).ok()).unwrap_or_default());
        if !self.keep_open {
            self.close(page);
        }
        let bytes = chars.len() * std::mem::size_of::<TextChar>();
        if self.text_cache_bytes + bytes <= TEXT_CACHE_BYTES {
            self.text_cache_bytes += bytes;
            self.text_cache.insert(page, Arc::clone(&chars));
        }
        chars
    }
}

fn highlights_reply(
    generation: u64,
    page: usize,
    notes: PageNotes,
    geometry: Option<PageGeometry>,
    done: bool,
) -> Reply {
    let geometry = geometry.map(|g| vec![(page, g)]).unwrap_or_default();
    Reply::Highlights { generation, highlights: notes.highlights, markups: notes.markups, geometry, done }
}

/// Rendered pixels as a texture, made here rather than on the UI thread: for a
/// large drawing that conversion took about 20 ms, a visible hitch per new page
/// while scrolling. Pages render opaque, so the pixels are already
/// premultiplied.
pub(crate) fn make_texture(ctx: &egui::Context, name: String, size: [usize; 2], rgba: &[u8]) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_premultiplied(size, rgba);
    ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
}

/// A drawn region of a page cut into its grid squares, each made into a
/// texture. With `keep`, the squares also go into the page cache.
pub(crate) fn make_tiles(
    ctx: &egui::Context,
    page: usize,
    full: [u32; 2],
    region: [u32; 4],
    annotations: bool,
    size: [usize; 2],
    rgba: &[u8],
    keep: Option<(&Cache, u64)>,
) -> Vec<Tile> {
    crate::raster::cut_tiles(full, region, size, rgba)
        .into_iter()
        .map(|(column, row, tile_size, pixels)| {
            let texture = make_texture(ctx, format!("page-{page}-detail-{column}-{row}"), tile_size, &pixels);
            if let Some((cache, file)) = keep {
                cache.store(Key::tile(file, page, full, column, row).annotations(annotations), tile_size, pixels);
            }
            Tile { column, row, texture }
        })
        .collect()
}

/// Every square of `region` from the page cache, as textures, if all of them
/// are there.
pub(crate) fn load_tiles(
    ctx: &egui::Context,
    cache: &Cache,
    file: u64,
    page: usize,
    full: [u32; 2],
    region: [u32; 4],
    annotations: bool,
) -> Option<Vec<Tile>> {
    crate::raster::tile_cells(full, region)
        .into_iter()
        .map(|(column, row)| {
            let (size, pixels) = cache.load(Key::tile(file, page, full, column, row).annotations(annotations))?;
            let texture = make_texture(ctx, format!("page-{page}-detail-{column}-{row}"), size, &pixels);
            Some(Tile { column, row, texture })
        })
        .collect()
}

/// A trace of loading decisions -- what the view wants, which job runs, what
/// is skipped or abandoned -- to stderr, when KINETIC_PDF_TRACE is set.
/// Otherwise it costs one check.
pub fn trace(message: std::fmt::Arguments) {
    static START: std::sync::OnceLock<Option<Instant>> = std::sync::OnceLock::new();
    if let Some(start) = START.get_or_init(|| std::env::var_os("KINETIC_PDF_TRACE").map(|_| Instant::now())) {
        eprintln!("{:>9.1} ms {:>6} MB  {message}", start.elapsed().as_secs_f64() * 1000.0, private_bytes() >> 20);
    }
}

/// This process's private memory in bytes: what it has committed for itself.
pub(crate) fn private_bytes() -> usize {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS, counters.cb)
    };
    if ok == 0 { 0 } else { counters.PrivateUsage }
}

struct SearchJob {
    erasures: Vec<crate::domain::Erasure>,
    generation: u64,
    id: u64,
    query: String,
    next_page: usize,
    found: usize,
}

/// Work on one page of the open document. Unlike opening or saving, it is only
/// worth doing while the page is still wanted, so it waits in a queue and the
/// most wanted goes first (`next_job`).
enum Job {
    Render { page: usize, scale: f32, annotations: bool },
    Region { page: usize, full: [u32; 2], region: [u32; 4], annotations: bool },
    Text { page: usize },
}

impl Job {
    fn page(&self) -> usize {
        match *self {
            Job::Render { page, .. } | Job::Region { page, .. } | Job::Text { page } => page,
        }
    }

    /// Within one page: the sharp view of the part in view first -- when it's
    /// asked for, that's what the user is looking at -- then the whole page,
    /// then its text.
    fn order(&self) -> u8 {
        match self {
            Job::Region { .. } => 0,
            Job::Render { .. } => 1,
            Job::Text { .. } => 2,
        }
    }

    /// The reply for a job dropped because its page is no longer wanted, so
    /// the UI knows to ask again if the page comes back into view.
    fn skipped(&self, generation: u64) -> Reply {
        match *self {
            Job::Render { page, .. } => Reply::RenderSkipped { generation, page },
            Job::Region { page, full, region, annotations } => Reply::RenderedRegion { generation, page, full, region, annotations, tiles: Vec::new() },
            Job::Text { page } => Reply::TextSkipped { generation, page },
        }
    }
}

/// Adds a job, replacing any older one of the same kind for the same page.
fn queue(jobs: &mut Vec<Job>, job: Job) {
    jobs.retain(|j| !(j.page() == job.page() && j.order() == job.order()));
    jobs.push(job);
}

/// Takes the most wanted job off the queue, first dropping the jobs for pages
/// no longer wanted.
fn next_job(jobs: &mut Vec<Job>, generation: u64, wanted: &Mutex<Wanted>, send: &impl Fn(Reply)) -> Option<Job> {
    let ranks: Vec<Option<usize>> = {
        let w = wanted.lock().unwrap_or_else(|e| e.into_inner());
        jobs.iter().map(|job| w.rank(generation, job.page())).collect()
    };
    let mut best: Option<(usize, (usize, u8))> = None;
    let mut kept = Vec::with_capacity(jobs.len());
    for (job, rank) in jobs.drain(..).zip(ranks) {
        match rank {
            None => {
                trace(format_args!("worker: skip job {} for page {}", job.order(), job.page()));
                send(job.skipped(generation))
            }
            Some(rank) => {
                let key = (rank, job.order());
                if best.is_none_or(|(_, b)| key < b) {
                    best = Some((kept.len(), key));
                }
                kept.push(job);
            }
        }
    }
    *jobs = kept;
    best.map(|(i, (rank, _))| {
        let job = jobs.remove(i);
        trace(format_args!("worker: start job {} for page {} (rank {rank}, {} more queued)", job.order(), job.page(), jobs.len()));
        job
    })
}

/// Does one page job on the open document.
fn do_job(
    job: Job,
    l: &mut Loaded<'_>,
    ctx: &egui::Context,
    send: &impl Fn(Reply),
    is_wanted: &impl Fn(u64, usize) -> bool,
    cache: Option<&Cache>,
) {
    let generation = l.generation;
    match job {
        Job::Text { page } => {
            // The page's highlights and geometry come with its text, from the
            // same load: when a helper draws the page, this is where they're read.
            if let Some((notes, geometry)) = l.scan_page(page, true) {
                send(highlights_reply(generation, page, notes, geometry, l.unscanned == 0));
            }
            let chars = l.text(page).as_ref().clone();
            send(Reply::Text { generation, page, chars });
        }

        Job::Render { page, scale, annotations } => {
            // The page's own highlights and geometry go first, so they are
            // there by the time its pixels are.
            if let Some((notes, geometry)) = l.prepare(page) {
                send(highlights_reply(generation, page, notes, geometry, l.unscanned == 0));
            }
            let key = Key::new(l.snapshot.file(), page, scale).annotations(annotations);
            if let Some((size, rgba)) = cache.and_then(|cache| cache.load(key)) {
                let texture = make_texture(ctx, format!("page-{page}"), size, &rgba);
                send(Reply::Rendered { generation, page, scale, texture, complete: true, slow: true, annotations });
                l.signatures.release();
                trace(format_args!("worker: page {page} came from the cache"));
                return;
            }
            let started = Instant::now();
            // Loaded first, so what drawing adds is measured on its own.
            let _ = l.page(page);
            let before = private_bytes();
            let mut shown = Instant::now();
            let rendered = match l.page(page) {
                Some(loaded) => annots::render_page_in_steps(loaded, scale, annotations, |bitmap| {
                    // A dense page shows as it draws, rather than all at once
                    // a second or more later.
                    if shown.elapsed() >= PARTIAL_EVERY {
                        let size = [bitmap.width() as usize, bitmap.height() as usize];
                        let texture = make_texture(ctx, format!("page-{page}-drawing"), size, &bitmap.as_rgba_bytes());
                        send(Reply::Rendered { generation, page, scale, texture, complete: false, slow: false, annotations });
                        trace(format_args!("worker: part-drawn page {page} sent"));
                        shown = Instant::now();
                    }
                    let wanted = is_wanted(generation, page);
                    if !wanted {
                        trace(format_args!("worker: page {page} no longer wanted, abandoning its render"));
                    }
                    wanted
                }),
                None => Err("could not load the page".to_owned()),
            };
            // Not counting the finished image, which goes to the UI.
            let image = rendered.as_ref().ok().and_then(|r| r.as_ref()).map_or(0, |(_, rgba)| rgba.len());
            l.grew(page, private_bytes().saturating_sub(before).saturating_sub(image));
            match rendered {
                Ok(Some((size, rgba))) => {
                    let took = started.elapsed().as_millis();
                    let slow = took >= u128::from(cache::SLOW_MS);
                    let texture = make_texture(ctx, format!("page-{page}"), size, &rgba);
                    // A thumbnail of the page, if none is kept; see
                    // `pool::keep_thumbnail`. Kept before the page is sent, so
                    // the UI, hearing of the page, finds it in the cache.
                    if let Some(cache) = cache {
                        if annotations && !cache.has_image(Key::thumbnail(l.snapshot.file(), page)) {
                            if let Some((size, pixels)) = crate::raster::thumbnail(size, &rgba, crate::raster::THUMBNAIL_WIDTH as usize) {
                                cache.store(Key::thumbnail(l.snapshot.file(), page), size, pixels);
                            }
                        }
                    }
                    send(Reply::Rendered { generation, page, scale, texture, complete: true, slow, annotations });
                    l.signatures.release();
                    trace(format_args!("worker: page {page} rendered in {took} ms"));
                    if let Some(cache) = cache {
                        if slow {
                            cache.store(key, size, rgba);
                        } else {
                            cache.mark_fast(key);
                        }
                    }
                }
                Ok(None) => send(Reply::RenderSkipped { generation, page }),
                Err(error) => {
                    trace(format_args!("worker: page {page} failed: {error}"));
                    send(Reply::RenderFailed { generation, page, error })
                }
            }
        }

        Job::Region { page, full, region, annotations } => {
            if let Some((notes, geometry)) = l.prepare(page) {
                send(highlights_reply(generation, page, notes, geometry, l.unscanned == 0));
            }
            if let Some(tiles) = cache.and_then(|cache| load_tiles(ctx, cache, l.snapshot.file(), page, full, region, annotations)) {
                send(Reply::RenderedRegion { generation, page, full, region, annotations, tiles });
                return;
            }
            let _ = l.page(page);
            let before = private_bytes();
            let rendered = l
                .page(page)
                .map(|loaded| annots::render_region_in_steps(loaded, full, region, annotations, |_| is_wanted(generation, page)));
            let image = match &rendered {
                Some(Ok(Some((_, rgba)))) => rgba.len(),
                _ => 0,
            };
            l.grew(page, private_bytes().saturating_sub(before).saturating_sub(image));
            let tiles = match rendered {
                Some(Ok(Some((size, rgba)))) => {
                    let keep = cache.map(|cache| (cache, l.snapshot.file()));
                    make_tiles(ctx, page, full, region, annotations, size, &rgba, keep)
                }
                _ => Vec::new(),
            };
            send(Reply::RenderedRegion { generation, page, full, region, annotations, tiles });
        }
    }
}

/// Starts the worker thread and, if it can, `helpers` to draw pages. With a
/// `cache`, slow pages are kept on disk and the rest of the document is drawn
/// into it ahead of time.
pub fn spawn(
    ctx: egui::Context,
    wanted: Arc<Mutex<Wanted>>,
    helpers: Helpers,
    cache: Option<Arc<Cache>>,
) -> (Sender<Request>, Receiver<Reply>) {
    let (request_tx, request_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let (work_tx, work_rx) = mpsc::channel();
    let started = pool::start(helpers, ctx.clone(), wanted.clone(), reply_tx.clone(), work_tx.clone(), cache.clone());
    let (requests, saved) = match started {
        Some(helpers) => {
            let saved = helpers.inputs.clone();
            let wanted = wanted.clone();
            std::thread::Builder::new()
                .name("requests".into())
                .spawn(move || route(request_rx, helpers, work_tx, wanted))
                .expect("could not start the request thread");
            (work_rx, Some(saved))
        }
        None => (request_rx, None),
    };
    std::thread::Builder::new()
        .name("pdfium".into())
        .spawn(move || run(requests, reply_tx, ctx, wanted, saved, cache, None))
        .expect("could not start the pdfium thread");
    (request_tx, reply_rx)
}

/// Sends page renders to the helpers and everything else to the worker, in the
/// order they came. Opening goes to both. A render for the helpers never waits
/// behind what the worker is busy with. Whether pdfium draws a page's
/// annotations is as `wanted` says when the render is asked for.
fn route(requests: Receiver<Request>, helpers: pool::Pool, work: Sender<Request>, wanted: Arc<Mutex<Wanted>>) {
    let draws_annotations = |page: usize| wanted.lock().map(|w| w.draws_annotations(page)).unwrap_or(true);
    for request in requests {
        let alive = helpers.alive.load(Ordering::Relaxed);
        match request {
            Request::Render { generation, page, scale } if alive => {
                let target = Target::Page { scale, annotations: draws_annotations(page) };
                if helpers.inputs.send(pool::Input::Render { generation, page, target }).is_err() {
                    let _ = work.send(Request::Render { generation, page, scale });
                }
            }
            Request::RenderRegion { generation, page, full, region } if alive => {
                let target = Target::Region { full, region, annotations: draws_annotations(page) };
                if helpers.inputs.send(pool::Input::Render { generation, page, target }).is_err() {
                    let _ = work.send(Request::RenderRegion { generation, page, full, region });
                }
            }
            Request::PredictPage { generation, page, scale } if alive => {
                let target = Target::Page { scale, annotations: draws_annotations(page) };
                let _ = helpers.inputs.send(pool::Input::Predict { generation, page, target });
            }
            Request::PredictRegion { generation, page, full, region } if alive => {
                let target = Target::Region { full, region, annotations: draws_annotations(page) };
                let _ = helpers.inputs.send(pool::Input::Predict { generation, page, target });
            }
            Request::Open { generation, path } => {
                let _ = helpers.inputs.send(pool::Input::Open { generation, path: path.clone() });
                let _ = work.send(Request::Open { generation, path });
            }
            other => {
                let _ = work.send(other);
            }
        }
    }
    let _ = helpers.inputs.send(pool::Input::Shutdown);
}

#[derive(Debug, PartialEq)]
enum SignatureHint {
    Known(crate::domain::SignatureDiscovery),
    Inventory { expect_signature_fields: bool },
}

fn signature_hint(count: Result<usize, ()>, form_type: impl FnOnce() -> Result<PdfFormType, ()>) -> SignatureHint {
    use crate::domain::SignatureDiscovery;
    match count {
        Err(()) => SignatureHint::Known(SignatureDiscovery::Unknown),
        Ok(count) if count > 0 => SignatureHint::Inventory { expect_signature_fields: true },
        Ok(_) => match form_type() {
            Ok(PdfFormType::None) => SignatureHint::Known(SignatureDiscovery::NoSignaturesDetected),
            Ok(PdfFormType::Acrobat) => SignatureHint::Inventory { expect_signature_fields: false },
            _ => SignatureHint::Known(SignatureDiscovery::Unknown),
        },
    }
}

fn run(
    requests: Receiver<Request>,
    replies: Sender<Reply>,
    ctx: egui::Context,
    wanted: Arc<Mutex<Wanted>>,
    helpers: Option<Sender<pool::Input>>,
    cache: Option<Arc<Cache>>,
    mut signature_service: Option<crate::signature_discovery::Service>,
) {
    let send = |reply: Reply| {
        let _ = replies.send(reply);
        ctx.request_repaint();
    };
    // Whether the UI still wants a page's pixels, or scrolled past while the
    // request sat in the queue.
    let is_wanted = |generation: u64, page: usize| wanted.lock().map(|w| w.rank(generation, page).is_some()).unwrap_or(true);
    let draws_annotations = |page: usize| wanted.lock().map(|w| w.draws_annotations(page)).unwrap_or(true);

    let pdfium = match bind() {
        Ok(pdfium) => pdfium,
        Err(message) => {
            send(Reply::Fatal(message));
            return;
        }
    };

    let mut loaded: Option<Loaded> = None;
    let mut print_copy: Option<(u64,u64,bool,Vec<u8>)> = None;
    let mut search: Option<SearchJob> = None;
    let mut jobs: Vec<Job> = Vec::new();
    let mut assistant_job: Option<Box<crate::protocol::AssistantRender>> = None;

    loop {
        let (moving, keep_open) = wanted.lock().map(|w| (w.moving, !w.skip_drawing_ahead)).unwrap_or((false, true));
        if let Some(l) = loaded.as_mut() {
            l.keep_open = keep_open;
        }
        let scanning = loaded.as_ref().is_some_and(|l| l.unscanned > 0);
        let mut batch = Vec::new();
        if jobs.is_empty() && assistant_job.is_none() && search.is_none() && !(scanning && !moving) {
            // Nothing to get on with: wait for a request -- or, if the
            // highlight scan is waiting for the view to settle, not for long.
            let request = if scanning {
                match requests.recv_timeout(Duration::from_millis(50)) {
                    Ok(request) => Some(request),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match requests.recv() {
                    Ok(request) => Some(request),
                    Err(_) => return,
                }
            };
            batch.extend(request);
        }
        batch.extend(requests.try_iter());

        for request in batch {
            let save_overwrite = !matches!(&request, Request::SaveAs { overwrite: false, .. });
            let save_target = match &request {
                Request::SaveAs { path, .. } => Some(path.clone()),
                _ => None,
            };
            match request {
                Request::Open { generation, path } => {
                    if let Some(service) = &signature_service { service.cancel(); }
                    print_copy = None;
                    loaded = None;
                    search = None;
                    jobs.clear();
                    let started = Instant::now();
                    let bytes = match std::fs::read(&path) {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            send(Reply::OpenFailed { generation, error: e.to_string() });
                            continue;
                        }
                    };
                    let read = started.elapsed();
                    let doc = match pdfium.load_pdf_from_byte_vec(bytes.clone(), None) {
                        Ok(doc) => doc,
                        Err(e) => {
                            send(Reply::OpenFailed { generation, error: e.to_string() });
                            continue;
                        }
                    };
                    // Native signature count misses nested/inherited fields.
                    // A checked form-category query protects AcroForms even at
                    // count zero; no-form documents still need no parser/service.
                    let hint = signature_hint(doc.signatures().count().map_err(|_| ()), || doc.form_type().map_err(|_| ()));
                    let parsed = started.elapsed();
                    let page_sizes = annots::page_sizes(&doc);
                    let page_labels = annots::page_labels(&doc);
                    let pages = page_sizes.len();
                    // The page cache's key for this file; see cache.rs.
                    let snapshot = crate::document::Snapshot::new(bytes);
                    let file = snapshot.file();
                    send(Reply::Opened { generation, path: path.clone(), snapshot: snapshot.clone(), page_sizes, page_labels });
                    let signatures = match hint {
                        SignatureHint::Known(discovery) => {
                            send(Reply::SignatureDiscovery { generation, file, discovery });
                            crate::signature_discovery::Status::known(discovery)
                        }
                        SignatureHint::Inventory { expect_signature_fields } => {
                            if signature_service.is_none() {
                                let (replies, ctx) = (replies.clone(), ctx.clone());
                                signature_service = crate::signature_discovery::Service::new(move |completion| {
                                    let _ = replies.send(Reply::SignatureDiscovery {
                                        generation: completion.generation, file: completion.file, discovery: completion.discovery,
                                    });
                                    ctx.request_repaint();
                                }).ok();
                            }
                            match &signature_service {
                                Some(service) => service.submit(generation, snapshot.clone(), expect_signature_fields),
                                None => {
                                    let discovery = crate::domain::SignatureDiscovery::Unknown;
                                    send(Reply::SignatureDiscovery { generation, file, discovery });
                                    crate::signature_discovery::Status::known(discovery)
                                }
                            }
                        }
                    };
                    // Highlights come afterwards: see `Reply::Highlights`.
                    if pages == 0 {
                        send(Reply::Highlights { generation, highlights: Vec::new(), markups: Vec::new(), geometry: Vec::new(), done: true });
                    }
                    let sized = started.elapsed();
                    trace(format_args!(
                        "worker: opened {pages} pages, {} MB file: read {:.1} ms, parsed {:.1} ms, sized {:.1} ms, fingerprinted {:.1} ms",
                        snapshot.bytes().len() >> 20,
                        read.as_secs_f64() * 1000.0,
                        (parsed - read).as_secs_f64() * 1000.0,
                        (sized - parsed).as_secs_f64() * 1000.0,
                        (started.elapsed() - sized).as_secs_f64() * 1000.0
                    ));
                    if let Some(helpers) = &helpers {
                        let layers = pdf_content::layers::may_hide_annotations(snapshot.bytes());
                        match snapshot.backing_file() {
                            Ok(backing) => { let _ = helpers.send(pool::Input::File { generation, fingerprint: file, layers, backing }); }
                            Err(error) => { trace(format_args!("worker: render snapshot failed, using the worker: {error}")); let _ = helpers.send(pool::Input::Shutdown); }
                        }
                    }
                    loaded = Some(Loaded {
                        generation,
                        path,
                        snapshot,
                        signatures,
                        open_pages: Vec::new(),
                        doc,
                        stripped: HashSet::new(),
                        scanned: vec![false; pages],
                        unscanned: pages,
                        scan_next: 0,
                        text_cache: HashMap::new(),
                        text_cache_bytes: 0,
                        keep_open: true,
                    });
                }

                Request::StartSignatureAnalysis { generation, file } => {
                    if let Some(l) = loaded.as_ref().filter(|l| l.generation == generation && l.snapshot.file() == file) {
                        l.signatures.release();
                    }
                }

                // Page work queues; see `next_job`.
                Request::ExtractText { generation, page } => {
                    if let Some(l) = loaded.as_mut().filter(|l| l.generation == generation) {
                        // Positions need the page's visible box as well as its
                        // text: read its highlights and geometry first, from
                        // the load the text needs anyway, so they arrive first.
                        let cached = l.text_cache.contains_key(&page);
                        if let Some((notes, geometry)) = l.scan_page(page, !cached) {
                            send(highlights_reply(generation, page, notes, geometry, l.unscanned == 0));
                        }
                        let chars = l.text(page).as_ref().clone();
                        send(Reply::Text { generation, page, chars });
                    }
                }
                Request::Text { generation, page } => {
                    if loaded.as_ref().is_some_and(|l| l.generation == generation) {
                        queue(&mut jobs, Job::Text { page });
                    }
                }

                Request::Render { generation, page, scale } => {
                    if loaded.as_ref().is_some_and(|l| l.generation == generation) {
                        queue(&mut jobs, Job::Render { page, scale, annotations: draws_annotations(page) });
                    }
                }

                Request::RenderRegion { generation, page, full, region } => {
                    if loaded.as_ref().is_some_and(|l| l.generation == generation) {
                        queue(&mut jobs, Job::Region { page, full, region, annotations: draws_annotations(page) });
                    }
                }
                Request::AssistantRender(job) => {
                    if !job.is_cancelled() {
                        if assistant_job.as_ref().is_some_and(|pending| !pending.is_cancelled()) {
                            send(Reply::AssistantRendered { id: job.id, result: Err(crate::control::Error::new(crate::control::ErrorCode::Busy, "An assistant render is pending")) });
                        } else {
                            assistant_job = Some(job);
                        }
                    }
                }

                // Scales and measurements need a pass over the whole file with
                // lopdf, which pdfium can't do: about half a second and a few
                // hundred MB on a large drawing set. So it happens on a thread
                // of its own, off the file on disk, leaving this one to draw.
                Request::ReadMeasurements { generation } => {
                    let Some(l) = loaded.as_ref().filter(|l| l.generation == generation) else { continue };
                    let (snapshot, replies, ctx) = (l.snapshot.clone(), replies.clone(), ctx.clone());
                    let file = snapshot.file();
                    let started = std::thread::Builder::new().name("measurements".into()).spawn(move || {
                        let reply = match read_measurements(snapshot.bytes()) {
                            Ok(measurements) => Reply::Measured { generation, file, measurements: Box::new(measurements) },
                            Err(error) => Reply::MeasureFailed { generation, file, error },
                        };
                        let _ = replies.send(reply);
                        ctx.request_repaint();
                    });
                    if let Err(e) = started {
                        send(Reply::MeasureFailed { generation, file, error: e.to_string() });
                    }
                }

                Request::PrintPreview { generation, snapshot, configured, pages, serial } => {
                    let Some(l) = loaded.as_ref().filter(|l| l.generation == generation) else { continue };
                    let result = (|| {
                        let bytes = print_snapshot(&mut print_copy, &pdfium, generation, l.snapshot.bytes(), &snapshot, configured.options.include_markups)?;
                        let doc = pdfium.load_pdf_from_byte_vec(bytes.to_vec(), None).map_err(|e|e.to_string())?;
                        let (image, positions) = crate::printing::preview(&doc, &pages, &configured)?;
                        let texture = ctx.load_texture(format!("print-preview-{}-{serial}",snapshot.id), image, egui::TextureOptions::LINEAR);
                        Ok((texture, positions))
                    })();
                    send(Reply::PrintPreview { generation, id: snapshot.id, serial, result });
                }
                Request::EndPrintPreview { id } => {
                    if print_copy.as_ref().is_some_and(|(_, cached, _, _)| *cached == id) { print_copy = None; }
                }
                Request::Print { generation, snapshot, job } => {
                    let Some(l) = loaded.as_ref().filter(|l| l.generation == generation) else {
                        send(Reply::Printed { generation, result: Err("The document changed before printing started".into()) });
                        continue;
                    };
                    let result = (|| {
                        if job.cancelled.load(Ordering::Relaxed) { return Ok(false); }
                        let bytes = print_snapshot(&mut print_copy, &pdfium, generation, l.snapshot.bytes(), &snapshot, job.options.include_markups)?;
                        crate::printing::spool(&pdfium, bytes, &job, |completed,total|send(Reply::PrintProgress {generation,completed,total}))
                    })();
                    print_copy = None;
                    send(Reply::Printed { generation, result });
                }
                Request::ExtractPages { generation, path, changes, sheets, new_pages } => {
                    let result = match loaded.as_ref().filter(|l| l.generation == generation) {
                        Some(l) => match l.signatures.current().read_only_reason() {
                            Some(reason) => Err(reason.into()),
                            None => extract_pages_to(&pdfium, l.snapshot.bytes(), &l.path, &path, &changes, &sheets, &new_pages),
                        },
                        None => Err("The document is no longer open. Reopen it before extracting pages.".into()),
                    };
                    send(Reply::ExtractedPages { generation, path, count: sheets.len(), result });
                }
                Request::Save { generation, changes, arrangement, new_pages }
                | Request::SaveAs { generation, changes, arrangement, new_pages, .. } => {
                    let Some(l) = loaded.as_mut().filter(|l| l.generation == generation) else {
                        send(Reply::SaveFailed { generation, error: "The document is no longer open. Reopen it before saving.".into() });
                        continue;
                    };
                    // Refuse even empty SaveAs before any preparation/temp write.
                    // Printing deliberately uses a separate transient path below.
                    if let Some(reason) = l.signatures.current().read_only_reason() {
                        send(Reply::SaveFailed { generation, error: reason.into() });
                        continue;
                    }
                    // Exact/canonical same-source SaveAs retains Save's conflict
                    // checks and fast path. Hard-link-only aliases have distinct
                    // canonical paths and must pass through the export guard,
                    // which rejects aliases by captured filesystem identity.
                    let destination = match save_target.as_deref() {
                        Some(path) if !same_canonical_path(&l.path, path) => {
                            match crate::output_safety::inspect_destination(path, &[&l.path]) {
                                Ok(guard) => Some(guard),
                                Err(error) => { send(Reply::SaveFailed { generation, error }); continue; }
                            }
                        }
                        _ => None,
                    };
                    // A no-overwrite SaveAs needs captured absence: the guard's commit
                    // then never clobbers a file created while the save is prepared.
                    if !save_overwrite && destination.as_ref().is_none_or(|guard| guard.expected_bytes().is_some()) {
                        send(Reply::SaveFailed { generation, error: "Destination exists; it was not replaced.".into() });
                        continue;
                    }
                    // New pages go in first, after the file's own, so what
                    // is drawn on them is written as onto any other page;
                    // then what was erased comes out of the pages' drawing.
                    let with_new = match with_pages_prepared(&pdfium, l.snapshot.bytes(), &new_pages, &changes.erasures) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            send(Reply::SaveFailed { generation, error });
                            continue;
                        }
                    };
                    // The annotations go in first, against the pages as the
                    // file still holds them, and the pages are moved after --
                    // which carries each page's annotations along with it, so
                    // a markup stays on the sheet it was drawn on however far
                    // that sheet has been moved.
                    let written = annots::save(&pdfium, with_new.as_deref().unwrap_or(l.snapshot.bytes()), &changes)
                        .and_then(|mut saved| {
                            // A page with part of its drawing erased draws
                            // differently now, like one whose markups changed.
                            saved.redrawn.extend(changes.erasures.iter().map(|erasure| erasure.page));
                            if let Some(sheets) = &arrangement {
                                saved.bytes = rearranged_bytes(&pdfium, &saved.bytes, sheets)?;
                            }
                            Ok(saved)
                        });
                    let saved = match written {
                        Ok(saved) => saved,
                        Err(error) => {
                            send(Reply::SaveFailed { generation, error });
                            continue;
                        }
                    };
                    // Validate the replacement before committing it. A parse
                    // failure leaves both the file and the loaded document intact.
                    let prepare = || pdfium.load_pdf_from_byte_vec(saved.bytes.clone(), None)
                        .map_err(|e| format!("the new PDF could not be read: {e}"));
                    let committed = match destination.as_ref() {
                        Some(guard) => commit_export(guard, &saved.bytes, prepare),
                        None => commit_save(&l.path, save_target.as_deref().unwrap_or(&l.path), l.snapshot.bytes(), &saved.bytes, prepare),
                    };
                    let prepared = match committed {
                        Ok(doc) => doc,
                        Err(error) => { send(Reply::SaveFailed { generation, error }); continue; }
                    };
                    // The file on disk is new. Highlights are never drawn into a
                    // page, so its cached pages move to the new fingerprint --
                    // but for pages whose markups changed, which are drawn
                    // afresh, as is the copy to draw from. The helpers, still
                    // reading the old file, reopen it.
                    let snapshot = crate::document::Snapshot::new(saved.bytes);
                    let file = snapshot.file();
                    if let Some(cache) = &cache {
                        // Rearrangement changes the meaning of page indices and
                        // rotations. Images, tiles, shapes and drawing copies
                        // under the old fingerprint cannot be reused as-is.
                        if arrangement.is_none() {
                            cache.rekey(l.snapshot.file(), file);
                            if !saved.redrawn.is_empty() {
                                cache.forget_drawn(file, &saved.redrawn);
                            }
                        }
                    }
                    if let Some(path) = save_target {
                        l.path = path.clone();
                        send(Reply::SaveTarget { generation, path: path.clone() });
                    }

                    if let Some(helpers) = &helpers {
                        match snapshot.backing_file() {
                            Ok(backing) => { let _ = helpers.send(pool::Input::Saved { generation, fingerprint: file, redrawn: arrangement.is_some() || !saved.redrawn.is_empty(), layers: pdf_content::layers::may_hide_annotations(snapshot.bytes()), backing }); }
                            Err(error) => { trace(format_args!("worker: render snapshot failed, using the worker: {error}")); let _ = helpers.send(pool::Input::Shutdown); }
                        }
                    }
                    let doc = prepared;
                    // Close the old document's pages before the old
                    // document itself goes.
                    l.open_pages.clear();
                    l.doc = doc;
                    l.snapshot = snapshot;
                    l.stripped.clear();
                    for page in &saved.redrawn {
                        if let Some(chars) = l.text_cache.remove(page) {
                            l.text_cache_bytes = l.text_cache_bytes.saturating_sub(chars.len() * std::mem::size_of::<TextChar>());
                        }
                    }
                    if arrangement.is_some() {
                        jobs.clear();
                        l.text_cache.clear();
                        l.text_cache_bytes = 0;
                        l.scanned = vec![false; l.doc.pages().len() as usize];
                        l.unscanned = l.scanned.len();
                        l.scan_next = 0;
                        // The UI reopens with a fresh generation. Do not
                        // report old annotation keys against new pages.
                        send(Reply::Saved { generation, snapshot: l.snapshot.clone(), pages: Vec::new(), highlights: Vec::new(), markups: Vec::new(), redrawn: Vec::new() });
                        continue;
                    }
                    // A save only moves annotations on the pages it
                    // changed, so only those are read again; every other
                    // highlight keeps the position it already has.
                    let changed = changes.pages();
                    let mut notes = PageNotes::default();
                    for &page in &changed {
                        if page < l.scanned.len() && !l.scanned[page] {
                            l.scanned[page] = true;
                            l.unscanned -= 1;
                        }
                        let (read, _) = annots::read_page(&l.doc, page);
                        notes.highlights.extend(read.highlights);
                        notes.markups.extend(read.markups);
                    }
                    // Markups just written keep their shapes, to show
                    // until their pages are drawn with them.
                    for (key, written) in saved.markups.iter().zip(&changes.markups) {
                        if let Some(m) = notes.markups.iter_mut().find(|m| m.key == Some(*key)) {
                            *m = Markup { key: m.key, author: std::mem::take(&mut m.author), ..written.clone() };
                        }
                    }
                    send(Reply::Saved {
                        generation, snapshot: l.snapshot.clone(),
                        pages: changed.into_iter().collect(),
                        highlights: notes.highlights,
                        markups: notes.markups,
                        redrawn: saved.redrawn.into_iter().collect(),
                    });
                    if l.unscanned == 0 {
                        send(Reply::Highlights { generation, highlights: Vec::new(), markups: Vec::new(), geometry: Vec::new(), done: true });
                    }

                }

                // Without helpers to spare, drawing ahead of a zoom isn't worth
                // holding up anything else.
                Request::PredictPage { .. } | Request::PredictRegion { .. } => {}

                Request::Search { generation, id, query, erasures } => {
                    search = (!selection::normalize_query(&query).is_empty())
                        .then_some(SearchJob { generation, id, query, erasures, next_page: 0, found: 0 });
                }
            }
        }

        // Then one page job, most wanted first, before looking at requests
        // again, so a new scroll position counts after at most one job; a
        // render in progress checks for itself. The highlight scan only runs
        // when no page is waiting.
        let foreground = if let Some(l) = loaded.as_mut() {
            if let Some(job) = next_job(&mut jobs, l.generation, &wanted, &send) {
                do_job(job, l, &ctx, &send, &is_wanted, cache.as_deref());
                true
            } else { false }
        } else {
            jobs.clear();
            false
        };
        if !foreground {
            if let Some(job) = assistant_job.take() {
                if !job.is_cancelled() {
                    let l = loaded.as_ref().filter(|l| l.generation == job.generation && l.snapshot.file() == job.file);
                    let result = match l {
                        Some(l) => assistant::render(pdfium, l.snapshot.bytes(), &job),
                        None => Err(crate::control::Error::new(crate::control::ErrorCode::StaleDocument, "The file changed before rendering")),
                    };
                    // Use the same page-geometry handoff as text extraction.
                    // These pixels came from an unstripped copy, not a notes scan.
                    if let (Some(l), Ok(image)) = (l, &result) {
                        if job.blank.is_none() && !job.is_cancelled() {
                            send(highlights_reply(job.generation, job.page, PageNotes::default(), Some(image.plan.geometry), l.unscanned == 0));
                        }
                    }
                    send(Reply::AssistantRendered { id: job.id, result });
                }
            } else if let Some(l) = loaded.as_mut().filter(|l| l.unscanned > 0 && !wanted.lock().map(|w| w.moving).unwrap_or(false)) {
                scan_step(l, &send);
            }
        }
        let finished = match (search.as_mut(), loaded.as_mut()) {
            (Some(job), Some(l)) if l.generation == job.generation => search_step(job, l, &send),
            (Some(_), _) => true,
            _ => false,
        };
        if finished {
            search = None;
        }
    }
}

/// Reads highlights for pages not yet shown, for about 20 ms, then reports
/// what it found, so the notes panel fills in without holding up renders.
fn scan_step(l: &mut Loaded<'_>, send: &impl Fn(Reply)) {
    let started = Instant::now();
    let mut found = PageNotes::default();
    let mut geometry = Vec::new();
    while l.unscanned > 0 && started.elapsed() < Duration::from_millis(20) {
        while l.scan_next < l.scanned.len() && l.scanned[l.scan_next] {
            l.scan_next += 1;
        }
        let page = l.scan_next;
        let Some((notes, page_geometry)) = l.scan_page(page, false) else {
            // Every page has been read, whatever the count said.
            l.unscanned = 0;
            break;
        };
        found.highlights.extend(notes.highlights);
        found.markups.extend(notes.markups);
        geometry.extend(page_geometry.map(|g| (page, g)));
    }
    let done = l.unscanned == 0;
    if !found.highlights.is_empty() || !found.markups.is_empty() || !geometry.is_empty() || done {
        send(Reply::Highlights { generation: l.generation, highlights: found.highlights, markups: found.markups, geometry, done });
    }
}

/// Searches pages for a few milliseconds, then reports what it found, so
/// renders and other requests keep flowing during a long search instead of
/// waiting for it. Returns true once the search is complete.
fn search_step(job: &mut SearchJob, l: &mut Loaded<'_>, send: &impl Fn(Reply)) -> bool {
    let total = l.scanned.len();
    let started = Instant::now();
    let mut hits = Vec::new();
    let mut found = PageNotes::default();
    let mut geometry = Vec::new();

    while job.next_page < total && job.found < MAX_SEARCH_HITS && started.elapsed() < Duration::from_millis(30) {
        // A page loaded for its text is scanned in the same load, so every
        // hit's page geometry reaches the UI before the hit does.
        if !l.text_cache.contains_key(&job.next_page) {
            if let Some((notes, page_geometry)) = l.scan_page(job.next_page, true) {
                found.highlights.extend(notes.highlights);
                found.markups.extend(notes.markups);
                geometry.extend(page_geometry.map(|g| (job.next_page, g)));
            }
        }
        {
            // From the cache after the first search, so a repeat search never
            // loads a page.
            let chars = l.text(job.next_page);
            let chars = selection::without_erasures(&chars, job.next_page, &job.erasures);
            for range in selection::find(&chars, &job.query) {
                let quads = selection::bands(&chars, range.clone());
                if !quads.is_empty() && job.found < MAX_SEARCH_HITS {
                    let (before, matched, after) = selection::context(&chars, range, 40, 120);
                    hits.push(SearchHit { page: job.next_page, quads, before, matched, after });
                    job.found += 1;
                }
            }
        }
        job.next_page += 1;
    }

    if !found.highlights.is_empty() || !found.markups.is_empty() || !geometry.is_empty() {
        send(Reply::Highlights { generation: l.generation, highlights: found.highlights, markups: found.markups, geometry, done: l.unscanned == 0 });
    }
    let done = job.next_page >= total || job.found >= MAX_SEARCH_HITS;
    send(Reply::Search { generation: job.generation, id: job.id, searched: job.next_page, hits, done });
    done
}

/// pdfium.dll is compiled into the exe (build.rs checks it is there), so the
/// app ships as a single file. Windows can only load a DLL from disk, so it is
/// written out once and loaded from there.
#[cfg(not(feature = "store"))]
static PDFIUM_DLL: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/pdfium.dll"));

/// pdfium-render keeps the library in a process-wide slot that can be filled
/// only once: after the first `Pdfium::new`, every later bind fails with
/// `PdfiumLibraryBindingsAlreadyInitialized`. Two workers binding at once
/// usually both get in before either fills it, which is how the tests with
/// several workers to a process passed until one started late on CI. So the
/// process binds once, and every worker shares it; the calls were already
/// serialised behind that one library whichever worker made them.
pub fn bind() -> Result<&'static Pdfium, String> {
    static PDFIUM: std::sync::OnceLock<Result<Pdfium, String>> = std::sync::OnceLock::new();
    PDFIUM.get_or_init(load).as_ref().map_err(Clone::clone)
}

#[cfg(not(feature = "store"))]
fn load() -> Result<Pdfium, String> {
    let library = unpack_pdfium().map_err(|e| format!("Could not unpack pdfium.dll: {e}"))?;
    bind_to(&library)
}

/// The Store package ships pdfium.dll beside the exe, where the package's
/// signature covers it; a copy written out at runtime wouldn't be.
#[cfg(feature = "store")]
fn load() -> Result<Pdfium, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not find the app's folder: {e}"))?;
    bind_to(&exe.with_file_name("pdfium.dll"))
}

fn bind_to(library: &Path) -> Result<Pdfium, String> {
    Pdfium::bind_to_library(library)
        .map(Pdfium::new)
        .map_err(|e| format!("Could not load {}: {e}", library.display()))
}

/// Writes the embedded DLL to %LOCALAPPDATA%\kinetic-pdf, named by a hash of
/// its contents, so a newer build never collides with an older one that is
/// still running and holding its copy open. Later launches reuse the file.
#[cfg(not(feature = "store"))]
pub fn unpack_pdfium() -> std::io::Result<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("kinetic-pdf");
    unpack_pdfium_to(&dir)
}

/// `unpack_pdfium`, into a given folder. The benchmark uses this to time a
/// first launch without disturbing the app's real copy.
#[cfg(not(feature = "store"))]
pub fn unpack_pdfium_to(dir: &Path) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("pdfium-{:016x}.dll", fnv1a(PDFIUM_DLL)));
    if std::fs::metadata(&path).is_ok_and(|m| m.len() == PDFIUM_DLL.len() as u64) {
        return Ok(path);
    }

    // Write under a name unique to this process and rename into place, so two
    // copies of the app starting together never load a half-written file.
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("pdfium-{}.tmp", std::process::id()));
    std::fs::write(&tmp, PDFIUM_DLL)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        // Fine if another instance got there first.
        if !path.exists() {
            return Err(e);
        }
    }
    Ok(path)
}

#[cfg_attr(feature = "store", allow(dead_code))]
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// Write to a temporary file beside the original, then swap it in, so a failed
/// write never leaves a half-written PDF behind.
/// The file with its pages put in the order `sheets` says: reordered, left
/// out, repeated, turned, with blanks between. Done on the bytes the
/// annotations were just written into, never on the file on disk, so the
/// original is replaced once, in one atomic write, or not at all.
/// `bytes` with blank pages of `sizes` put after its own pages
/// (`arrange::append_pages`), then `erasures` taken out of the pages' own
/// drawing (`gpu_lines::erase_page`); `None` when there is neither to do.
/// Both before any annotations are written, which then go onto the pages as
/// they will be.
fn with_pages_prepared(pdfium: &Pdfium, bytes: &[u8], sizes: &[[f32; 2]], erasures: &[crate::domain::Erasure]) -> Result<Option<Vec<u8>>, String> {
    if sizes.is_empty() && erasures.is_empty() {
        return Ok(None);
    }
    let mut doc = pdf_content::lopdf::Document::load_mem(bytes).map_err(|e| e.to_string())?;
    crate::arrange::append_pages(&mut doc, sizes)?;
    // By page and layer: an overlay's set erased alone is clipped inside its
    // own marked content, the rest round the whole page.
    let mut by_page: std::collections::BTreeMap<(usize, Option<(u32, u16)>), Vec<Vec<[f32; 2]>>> = std::collections::BTreeMap::new();
    for erasure in erasures {
        by_page.entry((erasure.page, erasure.layer)).or_default().push(erasure.region.clone());
    }
    for ((page, layer), regions) in by_page {
        gpu_lines::erase_page_with_metrics(&mut doc, page as u32 + 1, &regions, layer, &mut crate::erasure::Metrics(pdfium))?;
    }
    doc.prune_objects();
    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(Some(out))
}

fn extract_pages_to(
    pdfium: &Pdfium, source: &[u8], original: &Path, target: &Path,
    changes: &crate::domain::Changes, sheets: &[crate::arrange::Sheet], new_pages: &[[f32; 2]],
) -> Result<(), String> {
    // Capture expected destination bytes/absence and source file identity before
    // any content preparation; the same guard must survive through publication.
    let destination = crate::output_safety::inspect_destination(target, &[original])?;
    if sheets.is_empty() { return Err("Select at least one page to extract.".into()); }
    let prepared = with_pages_prepared(pdfium, source, new_pages, &changes.erasures)?;
    let saved = annots::save(pdfium, prepared.as_deref().unwrap_or(source), changes)?;
    let mut export = pdf_content::lopdf::Document::load_mem(&saved.bytes).map_err(|e| e.to_string())?;
    let selected: std::collections::BTreeSet<_> = sheets.iter().map(|s| s.page()).collect();
    let excluded: std::collections::BTreeSet<_> = export.get_pages().values().enumerate()
        .filter_map(|(page, id)| (!selected.contains(&page)).then_some(*id)).collect();
    crate::arrange::rearrange(&mut export, sheets)?;
    // Catalog destinations, bookmarks, links and form fields can retain pages
    // outside the new page tree. Sever those references before pruning again.
    fn remove_excluded(object: &mut pdf_content::lopdf::Object, excluded: &std::collections::BTreeSet<pdf_content::lopdf::ObjectId>) {
        use pdf_content::lopdf::Object;
        match object {
            Object::Reference(id) if excluded.contains(id) => *object = Object::Null,
            Object::Array(items) => items.iter_mut().for_each(|item| remove_excluded(item, excluded)),
            Object::Dictionary(dict) => dict.iter_mut().for_each(|(_, value)| remove_excluded(value, excluded)),
            Object::Stream(stream) => stream.dict.iter_mut().for_each(|(_, value)| remove_excluded(value, excluded)),
            _ => {}
        }
    }
    for object in export.objects.values_mut() { remove_excluded(object, &excluded); }
    export.prune_objects();
    let mut bytes = Vec::new();
    export.save_to(&mut bytes).map_err(|e| e.to_string())?;
    let bytes = refresh_numbering(bytes, &export)?;
    let extracted = pdfium.load_pdf_from_byte_slice(&bytes, None)
        .map_err(|e| format!("the extracted PDF could not be read: {e}"))?;
    if extracted.pages().len() as usize != sheets.len() {
        return Err("The extracted PDF has an unexpected page count.".into());
    }
    destination.commit(&bytes, || Ok(()))
}

fn rearranged_bytes(pdfium: &Pdfium, bytes: &[u8], sheets: &[crate::arrange::Sheet]) -> Result<Vec<u8>, String> {
    let mut doc = pdf_content::lopdf::Document::load_mem(bytes).map_err(|e| e.to_string())?;
    let labels = {
        let source = pdfium.load_pdf_from_byte_slice(bytes, None).map_err(|e| e.to_string())?;
        annots::page_labels(&source)
    };
    let labels: Vec<_> = sheets.iter().map(|sheet| labels.get(sheet.page()).cloned().flatten()).collect();
    crate::arrange::rearrange(&mut doc, sheets)?;
    crate::page_labels::write(&mut doc, &labels)?;
    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    refresh_numbering(out, &doc)
}

/// Physical sheet numbers only become final after rearrangement. Replace bound
/// appearances by name, leaving unrelated annotation and content streams alone.
fn refresh_numbering(bytes: Vec<u8>, doc: &pdf_content::lopdf::Document) -> Result<Vec<u8>, String> {
    use pdf_io::write::{Changes, Removal};
    if !doc.objects.values().any(|o| o.as_dict().ok().and_then(|d| d.get(b"KPDF").ok())
        .and_then(|o| o.as_dict().ok()).is_some_and(|k| k.has(markup_model::automation::FIELDS))) {
        return Ok(bytes);
    }
    let read = pdf_io::read(doc);
    let markups: Vec<_> = read.markups.iter().filter(|m| m.extras.text.is_some() && markup_model::automation::fields(m).is_some()).collect();
    if markups.is_empty() { return Ok(bytes); }
    let removed: Vec<_> = markups.iter().map(|m| Removal {
        page: m.page, nm: m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm()),
    }).collect();
    let changes = Changes { viewport_pages: &[], markups: &markups, removed: &removed, layers: None };
    // Stacked, so each rewritten frame keeps its /Annots slot and place in the stack.
    pdf_io::write::append_stacked(bytes, &read.scales, &changes, chrono::Utc::now().timestamp_millis()).map_err(|e| e.to_string())
}

#[test]
fn refreshed_numbering_keeps_frames_stacking_and_foreign_slots() {
    use markup_model::{automation, Geometry, Markup, MarkupKind, Pt, ScaleStore, TextBox};
    use pdf_content::lopdf::{dictionary, Document, Object};
    let pts = vec![Pt::new(30., 30.), Pt::new(370., 30.), Pt::new(370., 130.), Pt::new(30., 130.)];
    let mut frame = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
    frame.extras.text = Some(TextBox::markdown("{{Project}} {{page}}/{{pages}}"));
    automation::bind(&mut frame, &[("Project".into(), "Rail".into())].into()).unwrap();
    frame.extras.z = markup_model::ZOrder(0);
    let mut line = Markup::new(0, MarkupKind::Line, Geometry::Line { a: Pt::new(20., 20.), b: Pt::new(380., 140.) });
    line.extras.z = markup_model::ZOrder(1);
    let changes = pdf_io::write::Changes { markups: &[&frame, &line], ..Default::default() };
    let bytes = pdf_io::append(pdf_content::fixtures::blank_page_pdf(400, 600), &ScaleStore::default(), &changes, 1).unwrap();
    // Someone else's note between the frame (behind) and the line (in front).
    let mut doc = Document::load_mem(&bytes).unwrap();
    let page = doc.get_pages()[&1];
    let foreign = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "Rect" => vec![5.into(), 5.into(), 12.into(), 12.into()],
        "NM" => Object::string_literal("foreign"),
    });
    doc.get_dictionary_mut(page).unwrap().get_mut(b"Annots").unwrap().as_array_mut().unwrap().insert(1, Object::Reference(foreign));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let names = |doc: &Document| -> Vec<String> {
        let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
        let entries = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap();
        entries.iter().map(|e| {
            let dict = doc.dereference(e).unwrap().1.as_dict().unwrap();
            pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap()
        }).collect()
    };
    let expected = [frame.id.to_nm(), "foreign".into(), line.id.to_nm()];
    let doc = Document::load_mem(&bytes).unwrap();
    assert_eq!(names(&doc), expected);

    // Plain append would remove the frame and add it last: in front of the
    // line, with the foreign note shifted to index 0.
    let refreshed = Document::load_mem(&refresh_numbering(bytes, &doc).unwrap()).unwrap();
    assert_eq!(names(&refreshed), expected);
    let read = pdf_io::read(&refreshed);
    let frame_read = read.markups.iter().find(|m| m.id == frame.id).unwrap();
    assert!(automation::fields(frame_read).is_some(), "still bound");
}

#[test]
fn automation_refreshes_numbering_after_reorder_and_keeps_template_text() {
    use markup_model::{automation, Geometry, Markup, MarkupKind, Pt, TextBox, ScaleStore};
    use pdf_content::lopdf::Document;
    let original = pdf_io::markdown::Page::new("Cover", [400., 600.], 32.).unwrap();
    let mut doc = Document::load_mem(original.bytes()).unwrap();
    crate::arrange::append_pages(&mut doc, &[[400.,600.]]).unwrap();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let pts = vec![Pt::new(30.,30.),Pt::new(370.,30.),Pt::new(370.,130.),Pt::new(30.,130.)];
    let mut frame = Markup::new(0, MarkupKind::Text, Geometry::Polygon { pts, holes: vec![] });
    let source = "Café {{Project}} • {{page}}/{{pages}}";
    frame.extras.text = Some(TextBox::markdown(source));
    automation::bind(&mut frame, &[("Project".into(), "Rail".into())].into()).unwrap();
    automation::set_master(&mut frame, Some("Footer"));
    let changes = pdf_io::write::Changes { viewport_pages: &[], markups: &[&frame], removed: &[], layers: None };
    let bytes = pdf_io::append(bytes, &ScaleStore::default(), &changes, 1).unwrap();
    let mut doc = Document::load_mem(&bytes).unwrap();
    // lopdf's extract_text doesn't traverse the owned search Form XObjects.
    let extract = |bytes: &[u8], page| {
        let pdf = bind().unwrap().load_pdf_from_byte_slice(bytes, None).unwrap();
        let page = pdf.pages().get(page).unwrap();
        let text = page.text().unwrap();
        text.all()
    };
    let first = extract(&bytes, 0);
    assert!(first.contains("1/2"), "{first:?}");
    crate::arrange::rearrange(&mut doc, &[crate::arrange::Sheet::of_page(1), crate::arrange::Sheet::of_page(0)]).unwrap();
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    let saved_bytes = refresh_numbering(out, &doc).unwrap();
    let reopened = Document::load_mem(&saved_bytes).unwrap();
    let read = pdf_io::read(&reopened);
    assert_eq!(read.markups.len(), 1);
    let saved = &read.markups[0];
    assert_eq!(saved.extras.text.as_ref().unwrap().text(), source);
    assert_eq!(automation::master(saved), Some("Footer"));
    let text = extract(&saved_bytes, 1);
    assert!(text.contains("2/2") && !text.contains("1/2"), "{text}");
    assert_eq!(text.matches("Rail").count(), 1);
}

/// A print window freezes its document once, then reuses the prepared bytes
/// for previews and spooling. Toggling markups replaces this single cache.
fn print_snapshot<'a>(cache:&'a mut Option<(u64,u64,bool,Vec<u8>)>,pdfium:&Pdfium,generation:u64,source:&[u8],snapshot:&crate::printing::Snapshot,markups:bool)->Result<&'a [u8],String>{
    let matches=cache.as_ref().is_some_and(|(g,id,m,_)|*g==generation&&*id==snapshot.id&&*m==markups);
    if !matches {
        let prepared=with_pages_prepared(pdfium,source,&snapshot.new_pages,&snapshot.changes.erasures)?;
        let saved=annots::save(pdfium,prepared.as_deref().unwrap_or(source),&snapshot.changes)?;
        let mut bytes=rearranged_bytes(&pdfium, &saved.bytes,&snapshot.arrangement)?;
        if !markups {bytes=crate::printing::without_markups(&bytes)?;}
        *cache=Some((generation,snapshot.id,markups,bytes));
    }
    Ok(&cache.as_ref().unwrap().3)
}

fn same_canonical_path(source: &Path, target: &Path) -> bool {
    source == target || std::fs::canonicalize(source).ok()
        .zip(std::fs::canonicalize(target).ok()).is_some_and(|(a, b)| a == b)
}

/// Validate a candidate before publishing a guarded distinct-destination export.
/// SaveAs deliberately writes the immutable snapshot even if its source changed;
/// the guard protects source aliases and destination conflicts, not source edits.
fn commit_export<T>(destination: &crate::output_safety::DestinationGuard, bytes: &[u8], prepare: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    destination.recheck()?;
    let prepared = prepare()?;
    destination.commit(bytes, || Ok(()))?;
    Ok(prepared)
}

/// Prepare a usable document before replacing its file. Checking the source
/// immediately before commit prevents overwriting an externally changed PDF.
/// Ordinary Save and exact/canonical same-source SaveAs keep this path.
fn commit_save<T>(source: &Path, target: &Path, expected: &[u8], bytes: &[u8], prepare: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    commit_save_with_route(source, target, expected, bytes, || same_canonical_path(source, target), prepare)
}

/// This path requires same-source routing at entry and at the final check: an
/// alias can retarget during earlier serialization or candidate preparation.
/// The injected route probe permits a privilege-free race test.
fn commit_save_with_route<T>(source: &Path, target: &Path, expected: &[u8], bytes: &[u8], same_source: impl Fn() -> bool, prepare: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let same_file = same_source();
    let check = || -> Result<(), String> {
        if !same_file || same_source() != same_file {
            return Err("The save destination no longer refers to the same source. Choose a new destination or retry.".into());
        }
        if same_file {
            let current = match std::fs::read(source) {
                Ok(bytes) => bytes,
                // Saving has always recreated a deleted destination. There
                // is no external content to overwrite in that case.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(format!("could not check the original PDF: {error}. Use Save As to keep your changes.")),
            };
            if current != expected {
                return Err("The PDF changed in another program. Use Save As to keep your changes without replacing it.".into());
            }
        }
        Ok(())
    };
    check()?;
    let prepared = prepare()?;
    write_atomically(target, bytes, check)?;
    Ok(prepared)
}

fn write_atomically(path: &Path, bytes: &[u8], before_replace: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    use std::io::Write;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("could not create a temporary file: {e}"))?;
    tmp.write_all(bytes).map_err(|e| format!("could not write the file: {e}"))?;
    before_replace()?;
    // Rust's rename has a Windows fallback for replacing a file held open
    // by our render helpers; tempfile's persist only uses MoveFileExW.
    let tmp = tmp.into_temp_path().keep().map_err(|e| format!("could not prepare the temporary file: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace the file (is it open in another program?): {e}")
    })
}


#[cfg(test)]
fn hinted_signatures(bytes: &[u8]) -> Result<crate::domain::SignatureDiscovery, ()> {
    crate::signature_discovery::inventory(bytes, &std::sync::atomic::AtomicBool::new(false), true)
}

/// Reads a file's scales and measurements with lopdf. Costs a pass over the
/// whole file, so it runs on a thread of its own (`Request::ReadMeasurements`).
fn read_measurements(bytes: &[u8]) -> Result<Measurements, String> {
    let doc = pdf_content::lopdf::Document::load_mem(bytes).map_err(|e| e.to_string())?;
    let read = pdf_io::read(&doc);
    Ok(Measurements {
        pins: crate::pins::read(&doc)?,
        scales: read.scales,
        layers: read.layers,
        markups: read.markups,
        skipped: read.skipped.into_iter().map(|(page, why)| format!("page {}: {why}", page + 1)).collect(),
    })
}

#[cfg(test)]
mod signature_tests {
    use super::*;
    use crate::domain::{Changes, SignatureDiscovery};
    use pdf_content::lopdf::{dictionary, Document, Object};

    fn form(fields: Vec<Object>) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let fields: Vec<Object> = fields.into_iter().map(|field| Object::Reference(doc.add_object(field))).collect();
        let root = doc.add_object(dictionary! {
            "Type" => "Catalog", "AcroForm" => dictionary! { "Fields" => fields },
            "Pages" => dictionary! { "Type" => "Pages", "Kids" => Vec::<Object>::new(), "Count" => 0 },
        });
        doc.trailer.set("Root", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn page_form(fields: Vec<Object>) -> Vec<u8> {
        let mut doc = Document::load_mem(&form(fields)).unwrap();
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![Object::Integer(0), Object::Integer(0), Object::Integer(200), Object::Integer(200)] });
        doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1 }));
        doc.catalog_mut().unwrap().set("Pages", pages);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn checked_form_hint_covers_native_zero_acroforms_without_starting_plain_inventory() {
        assert_eq!(signature_hint(Ok(0), || Ok(PdfFormType::None)), SignatureHint::Known(SignatureDiscovery::NoSignaturesDetected));
        assert_eq!(signature_hint(Ok(0), || Ok(PdfFormType::Acrobat)), SignatureHint::Inventory { expect_signature_fields: false });
        assert_eq!(signature_hint(Ok(1), || panic!("positive count needs no extra form call")), SignatureHint::Inventory { expect_signature_fields: true });
        assert_eq!(signature_hint(Err(()), || panic!("count error must stay Unknown")), SignatureHint::Known(SignatureDiscovery::Unknown));
        assert_eq!(signature_hint(Ok(0), || Err(())), SignatureHint::Known(SignatureDiscovery::Unknown));
        assert_eq!(signature_hint(Ok(0), || Ok(PdfFormType::XfaFull)), SignatureHint::Known(SignatureDiscovery::Unknown));
    }

    #[test]
    fn ordinary_forms_and_positive_hint_contradictions_are_distinct() {
        use std::sync::atomic::AtomicBool;
        let ordinary = form(vec![Object::Dictionary(dictionary! { "FT" => "Tx", "V" => Object::string_literal("text") })]);
        assert_eq!(crate::signature_discovery::inventory(&ordinary, &AtomicBool::new(false), false).unwrap(), SignatureDiscovery::NoSignaturesDetected);
        assert!(crate::signature_discovery::inventory(&ordinary, &AtomicBool::new(false), true).is_err());
        let nested = page_form(vec![Object::Dictionary(dictionary! { "Kids" => vec![
            Object::Dictionary(dictionary! { "FT" => "Sig", "V" => dictionary! {} }),
        ] })]);
        let pdfium = bind().unwrap();
        let doc = pdfium.load_pdf_from_byte_slice(&nested, None).unwrap();
        assert_eq!(doc.signatures().count().unwrap(), 0, "native collection misses nested fields");
        assert_eq!(doc.form_type().unwrap(), PdfFormType::Acrobat);
        assert_eq!(crate::signature_discovery::inventory(&nested, &AtomicBool::new(false), false).unwrap(), SignatureDiscovery::Present { count: 1 });
    }

    #[test]
    fn delayed_inventory_does_not_block_open_render_and_cannot_be_forged_into_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("pending.pdf");
        let target = dir.path().join("extracted.pdf");
        let bytes = page_form(vec![Object::Dictionary(dictionary! { "FT" => "Sig" })]);
        std::fs::write(&source, &bytes).unwrap();
        let ctx = egui::Context::default();
        let wanted = Arc::new(Mutex::new(Wanted { generation: 1, pages: vec![0], ..Default::default() }));
        let (tx, requests) = mpsc::channel();
        let (replies, rx) = mpsc::channel();
        let (started, start_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let service = crate::signature_discovery::Service::with_analyzer(move |_, _, _| {
            started.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            SignatureDiscovery::NoSignaturesDetected
        }, {
            let replies = replies.clone();
            move |completion| { let _ = replies.send(Reply::SignatureDiscovery {
                generation: completion.generation, file: completion.file, discovery: completion.discovery,
            }); }
        });
        let worker = std::thread::spawn(move || run(requests, replies, ctx, wanted, None, None, Some(service)));
        tx.send(Request::Open { generation: 1, path: source.clone() }).unwrap();
        let file = loop {
            match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Reply::Opened { snapshot, .. } => break snapshot.file(),
                Reply::Fatal(error) | Reply::OpenFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        };
        // Scheduling requests never supply a result. Wrong revisions are ignored;
        // even releasing the correct revision leaves pending writes protected.
        tx.send(Request::StartSignatureAnalysis { generation: 1, file: file.wrapping_add(1) }).unwrap();
        tx.send(Request::StartSignatureAnalysis { generation: 1, file }).unwrap();
        start_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        tx.send(Request::Render { generation: 1, page: 0, scale: 1.0 }).unwrap();
        tx.send(Request::Save { generation: 1, changes: Changes::default(), arrangement: None, new_pages: vec![] }).unwrap();
        tx.send(Request::ExtractPages { generation: 1, path: target.clone(), changes: Changes::default(),
            sheets: vec![crate::arrange::Sheet::of_page(0)], new_pages: vec![] }).unwrap();
        let (mut rendered, mut refused_save, mut refused_extract) = (false, false, false);
        while !(rendered && refused_save && refused_extract) {
            match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Reply::Rendered { complete: true, .. } => rendered = true,
                Reply::SaveFailed { error, .. } => { assert!(error.contains("Read-only")); refused_save = true; }
                Reply::ExtractedPages { result, .. } => { assert!(result.is_err()); refused_extract = true; }
                Reply::SignatureDiscovery { .. } => panic!("no final result while analyzer is deliberately blocked"),
                Reply::Fatal(error) | Reply::RenderFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        assert!(!target.exists());
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        release.send(()).unwrap();
        loop {
            if let Reply::SignatureDiscovery { generation: 1, file: actual, discovery } = rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                assert_eq!(actual, file);
                assert_eq!(discovery, SignatureDiscovery::NoSignaturesDetected);
                break;
            }
        }
        tx.send(Request::Save { generation: 1, changes: Changes::default(), arrangement: None, new_pages: vec![] }).unwrap();
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Reply::Saved { .. } => break,
                Reply::SaveFailed { error, .. } => panic!("authority must be ready before UI publication: {error}"),
                _ => {}
            }
        }
        drop(tx);
        worker.join().unwrap();
    }

    #[test]
    fn hinted_signature_fields_distinguish_empty_populated_and_inherited_values() {
        let empty = Object::Dictionary(dictionary! { "FT" => "Sig" });
        let null = Object::Dictionary(dictionary! { "FT" => "Sig", "V" => Object::Null });
        let populated = Object::Dictionary(dictionary! { "FT" => "Sig", "V" => dictionary! { "Contents" => Object::string_literal("") } });
        assert_eq!(hinted_signatures(&form(vec![empty.clone(), null])).unwrap(), SignatureDiscovery::NoSignaturesDetected);
        assert_eq!(hinted_signatures(&form(vec![empty, populated.clone(), populated])).unwrap(), SignatureDiscovery::Present { count: 2 });
        let inherited = Object::Dictionary(dictionary! { "FT" => "Sig", "Kids" => vec![
            Object::Dictionary(dictionary! { "V" => dictionary! {} }),
            Object::Dictionary(dictionary! { "V" => Object::Null }),
        ] });
        assert_eq!(hinted_signatures(&form(vec![inherited])).unwrap(), SignatureDiscovery::Present { count: 1 });
        let widgets = Object::Dictionary(dictionary! { "FT" => "Sig", "V" => dictionary! {}, "Kids" => vec![
            Object::Dictionary(dictionary! { "Subtype" => "Widget" }),
            Object::Dictionary(dictionary! { "Subtype" => "Widget" }),
        ] });
        assert_eq!(hinted_signatures(&form(vec![widgets])).unwrap(), SignatureDiscovery::Present { count: 1 });
        let invalid = Object::Dictionary(dictionary! { "FT" => "Sig", "V" => Object::string_literal("") });
        assert_eq!(hinted_signatures(&form(vec![invalid])).unwrap(), SignatureDiscovery::Present { count: 1 });
    }

    #[test]
    fn hinted_signature_fields_fail_closed_on_unresolved_or_ambiguous_structure() {
        assert!(hinted_signatures(b"not a PDF").is_err());
        assert!(hinted_signatures(&form(vec![])).is_err());
        let broken = Object::Dictionary(dictionary! { "FT" => "Sig", "V" => Object::Reference((999, 0)) });
        assert!(hinted_signatures(&form(vec![broken])).is_err());
        let missing_kind = Object::Dictionary(dictionary! { "V" => dictionary! {} });
        assert!(hinted_signatures(&form(vec![missing_kind.clone()])).is_err());
        let empty_signature = Object::Dictionary(dictionary! { "FT" => "Sig" });
        assert!(hinted_signatures(&form(vec![empty_signature.clone(), missing_kind])).is_err());
        let unknown_kind = Object::Dictionary(dictionary! { "FT" => "Unsupported", "V" => dictionary! {} });
        assert!(hinted_signatures(&form(vec![empty_signature, unknown_kind])).is_err());
        let mut nested = Object::Dictionary(dictionary! { "FT" => "Sig" });
        for _ in 0..66 { nested = Object::Dictionary(dictionary! { "Kids" => vec![nested] }); }
        assert!(hinted_signatures(&form(vec![nested])).is_err());
        let mut doc = Document::load_mem(&form(vec![Object::Dictionary(dictionary! { "FT" => "Sig" })])).unwrap();
        let field = doc.objects.iter().find_map(|(&id, object)| object.as_dict().ok().filter(|d| d.has(b"FT")).map(|_| id)).unwrap();
        doc.get_dictionary_mut(field).unwrap().set("Kids", vec![Object::Reference(field)]);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert!(hinted_signatures(&bytes).is_err());
        doc.get_dictionary_mut(field).unwrap().remove(b"Kids");
        doc.catalog_mut().unwrap().set("Perms", dictionary! { "DocMDP" => Object::Null });
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert!(hinted_signatures(&bytes).is_err());
    }
}

#[cfg(test)]
mod save_tests {
    use super::*;

    #[test]
    fn saveas_route_changed_during_preparation_cannot_replace_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let target = dir.path().join("retargeted-alias.pdf");
        std::fs::write(&source, b"original").unwrap();
        std::fs::write(&target, b"protected destination").unwrap();
        // Model an initially same-source alias retargeting during prepare,
        // without requiring Windows symlink privilege. The real route probe is
        // same_canonical_path(); both probes use the identical commit pipeline.
        let same_source = std::cell::Cell::new(true);
        let result = commit_save_with_route(&source, &target, b"original", b"replacement", || same_source.get(), || {
            same_source.set(false);
            Ok(())
        });
        assert!(result.unwrap_err().contains("no longer refers"));
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        assert_eq!(std::fs::read(&target).unwrap(), b"protected destination");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "no leftover temporary output");
        // Retargeting during earlier serialization must also be refused when
        // this same-source-only helper is first entered, not cached as distinct.
        let result = commit_save_with_route(&source, &target, b"original", b"replacement", || false,
            || -> Result<(), String> { panic!("changed routing must be rejected before candidate preparation") });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"protected destination");
    }

    #[test]
    fn exact_source_deleted_during_preparation_can_still_be_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        std::fs::write(&source, b"original").unwrap();
        commit_save(&source, &source, b"original", b"replacement", || {
            std::fs::remove_file(&source).unwrap();
            Ok(())
        }).unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), b"replacement");
    }

    #[test]
    fn same_source_saveas_routing_keeps_conflict_checks_and_rejects_hardlinks() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let canonical_alias = dir.path().join(".").join("source.pdf");
        let hardlink = dir.path().join("hardlink.pdf");
        std::fs::write(&source, b"original").unwrap();
        assert!(same_canonical_path(&source, &source));
        assert!(same_canonical_path(&source, &canonical_alias));
        std::fs::hard_link(&source, &hardlink).unwrap();
        assert!(!same_canonical_path(&source, &hardlink));
        assert!(crate::output_safety::inspect_destination(&hardlink, &[&source]).is_err());
        let result = commit_save(&source, &canonical_alias, b"original", b"replacement", || {
            std::fs::write(&source, b"external edit").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"external edit");
    }

    #[test]
    fn export_preparation_failure_never_publishes_or_changes_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let target = dir.path().join("copy.pdf");
        std::fs::write(&source, b"original").unwrap();
        let destination = crate::output_safety::inspect_destination(&target, &[&source]).unwrap();
        let result = commit_export(&destination, b"replacement", || Err::<(), _>("injected reload failure".into()));
        assert!(result.is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
    }

    #[test]
    fn export_destination_created_during_preparation_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let target = dir.path().join("copy.pdf");
        std::fs::write(&source, b"original").unwrap();
        let destination = crate::output_safety::inspect_destination(&target, &[&source]).unwrap();
        let result = commit_export(&destination, b"replacement", || {
            std::fs::write(&target, b"external destination").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"external destination");
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
    }

    #[test]
    fn export_publishes_only_after_preparation_and_returns_prepared_value() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let target = dir.path().join("copy.pdf");
        std::fs::write(&source, b"original").unwrap();
        let destination = crate::output_safety::inspect_destination(&target, &[&source]).unwrap();
        let prepared = commit_export(&destination, b"replacement", || {
            assert!(!target.exists());
            Ok(42)
        }).unwrap();
        assert_eq!(prepared, 42);
        assert_eq!(std::fs::read(&target).unwrap(), b"replacement");
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
    }

    #[test]
    fn failed_preparation_keeps_original_and_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document.pdf");
        std::fs::write(&path, b"original").unwrap();
        let result = commit_save(&path, &path, b"original", b"replacement", || Err::<(), _>("injected reload failure".into()));
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        commit_save(&path, &path, b"original", b"replacement", || Ok(())).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    fn external_change_during_preparation_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document.pdf");
        std::fs::write(&path, b"original").unwrap();
        let result = commit_save(&path, &path, b"original", b"replacement", || {
            std::fs::write(&path, b"external edit").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
    }
}
