//! Copying and pasting markups: measurements, clips and drawn markups, on the
//! clipboard between any windows of the app.
//!
//! What's copied is placed as it was on the sheet it came from, as the sheet
//! was seen: points across and down from its top left, whichever way it and
//! its page are turned. That, and the sheet's size, are all a paste needs to
//! put it anywhere: under the pointer with Ctrl+V, or with Ctrl+Shift+V where
//! it was -- the same place on a sheet the same size, and the same place
//! relative to the sheet on one that isn't. Either way it keeps the size it
//! had on paper, and what it measures comes from the sheet it lands on. Pasted
//! groups get fresh identities, retaining their names and visual orientation
//! without remaining linked to their originals. Pasted artwork is not a master member.
//! Cropped clips carry both the whole drawing and its visible box. UI paste
//! can also import foreign PNG/DIB images and files copied in Explorer;
//! control paste stays private.
//!
//! The Clip tool makes one of these too: a clip, placed where it was lifted.
//! Automation copies markups by id (`copied_rows`) and puts what's copied down
//! at a point it names (`put_down`).
//!
//! PATH: src/app/copying.rs
//! CONSUMED BY: the app's keys (Ctrl+C, Ctrl+V), the Clip and Cut tools
//! (src/app/clip.rs), page content control (src/app/control/content.rs), markups
//! control (src/app/control/markups/manage.rs)

use serde::{Deserialize, Serialize};

use markup_model::markup::{ClipArt, Geometry, MarkupKind as MeasureKind};
use markup_model::{MarkupId, Pt, ScaleRef};

use super::*;
use crate::domain::{DrawStyle, MeasureMarkup};
use crate::image_import::ImageSource;

/// What's on the clipboard: markups, placed on a sheet `sheet` points across
/// and down as they were on the one they came from.
#[derive(Clone, Debug)]
pub(super) struct Copied {
    pub(super) sheet: [f32; 2],
    pub(super) items: Vec<Item>,
}

/// One markup copied, its points in the sheet's space: from its top left, y
/// down.
#[derive(Clone, Debug)]
pub(super) enum Item {
    /// A measurement or a clip, with what a clip draws.
    Measure(Box<MeasureMarkup>),
    Drawing(Drawing),
}

/// A drawn markup, as much of it as another sheet needs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Drawing {
    kind: MarkupKind,
    points: Vec<[f32; 2]>,
    color: Rgb,
    width: f32,
    style: DrawStyle,
    name: String,
    comment: String,
}

/// A sheet's user space and the space things are copied in: points across
/// and down the sheet as it's seen.
struct SheetSpace {
    g: PageGeometry,
    across: f32,
    down: f32,
}

impl SheetSpace {
    fn of(doc: &Doc, sheet: usize) -> Option<SheetSpace> {
        let g = doc.sheet_geometry(sheet)?;
        let (across, down) = if g.rotation % 2 == 1 { (g.bounds.height(), g.bounds.width()) } else { (g.bounds.width(), g.bounds.height()) };
        Some(SheetSpace { g, across, down })
    }

    fn seen(&self, (x, y): (f32, f32)) -> [f32; 2] {
        let (fx, fy) = self.g.to_view(x, y);
        [fx * self.across, fy * self.down]
    }

    fn user(&self, [x, y]: [f32; 2]) -> (f32, f32) {
        self.g.from_view(x / self.across.max(f32::EPSILON), y / self.down.max(f32::EPSILON))
    }

    /// `/Rotate` is clockwise. Clipboard angles are counterclockwise from
    /// the displayed sheet's right, unlike its downwards point coordinates.
    fn clockwise_turn(&self) -> f64 {
        f64::from(self.g.rotation % 4) * std::f64::consts::FRAC_PI_2
    }
}

impl Copied {
    /// The box round everything copied, in the sheet's space.
    fn bounds(&self) -> Option<[f32; 4]> {
        let mut points: Vec<[f32; 2]> = Vec::new();
        for item in &self.items {
            match item {
                Item::Measure(m) => {
                    if let Some(bounds) = m.placement_bounds() {
                        points.extend([bounds.min, bounds.max].map(|p| [p.x as f32, p.y as f32]));
                    }
                }
                Item::Drawing(d) => points.extend(&d.points),
            }
        }
        let first = *points.first()?;
        Some(points.iter().fold([first[0], first[1], first[0], first[1]], |[l, t, r, b], &[x, y]| [l.min(x), t.min(y), r.max(x), b.max(y)]))
    }

    /// A clip lifted from a sheet `sheet` points across and down, with its
    /// corners there, the drawing's bottom left first.
    pub(super) fn clip(art: ClipArt, sheet: [f32; 2], corners: [[f32; 2]; 4]) -> Copied {
        let pts = corners.iter().map(|&[x, y]| Pt::new(f64::from(x), f64::from(y))).collect();
        let mut markup = MeasureMarkup::new(0, MeasureKind::Clip, Geometry::Polygon { pts, holes: Vec::new() });
        markup.extras.clip = Some(art);
        Copied { sheet, items: vec![Item::Measure(Box::new(markup))] }
    }
}

/* ------------------------------------------------------------------ *
 * On the clipboard
 *
 * What's copied goes in a format of its own, which only this app asks for:
 * the markups as JSON, then the PDF each clip carries, after it as it is.
 * ------------------------------------------------------------------ */

/// What the clipboard's bytes start with, and the version of what follows.
const MAGIC: &[u8; 8] = b"KPDFCPY1";

#[derive(Serialize, Deserialize)]
struct Wire {
    sheet: [f32; 2],
    items: Vec<WireItem>,
}

#[derive(Serialize, Deserialize)]
enum WireItem {
    /// `art` is the PDF index and source size. Keep that tuple readable by
    /// older builds, which ignore the separate crop and paste the whole source.
    Measure {
        markup: Box<MeasureMarkup>,
        art: Option<(usize, [f64; 2])>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop: Option<[f64; 4]>,
    },
    Drawing(Drawing),
}

impl Copied {
    fn to_bytes(&self) -> Vec<u8> {
        let mut blobs: Vec<std::sync::Arc<Vec<u8>>> = Vec::new();
        let items = self
            .items
            .iter()
            .map(|item| match item {
                Item::Measure(markup) => {
                    let art = markup.extras.clip.as_ref().map(|art| {
                        blobs.push(std::sync::Arc::clone(&art.pdf));
                        (blobs.len() - 1, art.size)
                    });
                    let crop = markup.extras.clip.as_ref().filter(|art| art.is_cropped()).map(|art| art.crop);
                    WireItem::Measure { markup: markup.clone(), art, crop }
                }
                Item::Drawing(drawing) => WireItem::Drawing(drawing.clone()),
            })
            .collect();
        let json = serde_json::to_vec(&Wire { sheet: self.sheet, items }).unwrap_or_default();
        let mut out = Vec::with_capacity(json.len() + blobs.iter().map(|b| b.len() + 8).sum::<usize>() + 16);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(json.len() as u64).to_le_bytes());
        out.extend_from_slice(&json);
        for blob in blobs {
            out.extend_from_slice(&(blob.len() as u64).to_le_bytes());
            out.extend_from_slice(&blob);
        }
        out
    }

    fn from_bytes(bytes: &[u8]) -> Option<Copied> {
        let mut rest = bytes.strip_prefix(MAGIC)?;
        let take = |rest: &mut &[u8]| -> Option<Vec<u8>> {
            let (length, after) = rest.split_first_chunk::<8>()?;
            let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
            let (taken, after) = (after.get(..length)?, after.get(length..)?);
            *rest = after;
            Some(taken.to_vec())
        };
        let wire: Wire = serde_json::from_slice(&take(&mut rest)?).ok()?;
        let mut blobs = Vec::new();
        while !rest.is_empty() {
            blobs.push(take(&mut rest)?);
        }
        let items = wire
            .items
            .into_iter()
            .map(|item| match item {
                WireItem::Measure { mut markup, art, crop } => {
                    markup.extras.clip = art.and_then(|(blob, size)| {
                        if !size.into_iter().all(|side| side.is_finite() && side > 0.0) {
                            return None;
                        }
                        let art = ClipArt::new(blobs.get(blob)?.clone(), size);
                        Some(if let Some(crop) = crop { art.with_crop(crop) } else { art })
                    });
                    Item::Measure(markup)
                }
                WireItem::Drawing(drawing) => Item::Drawing(drawing),
            })
            .collect();
        Some(Copied { sheet: wire.sheet, items })
    }
}

/// What's copied here, for when the clipboard can't be read, and the V key
/// as it last stood.
#[derive(Default)]
pub(super) struct Copying {
    held: Option<(u32, Copied)>,
    v_down: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum PasteSource { Private, Held, Image, Files, Nothing }

enum ClipboardPaste { Markups(Copied), Image(ImageSource), Files(FileDrop) }

struct FileDrop {
    paths: Vec<std::path::PathBuf>,
    total: usize,
}

fn paste_source(private: bool, sequence_changed: bool, image: bool, held: bool, files: bool) -> PasteSource {
    if private { PasteSource::Private }
    else if held && !sequence_changed { PasteSource::Held }
    else if image { PasteSource::Image }
    else if files { PasteSource::Files }
    else { PasteSource::Nothing }
}

/// The virtual key code of V.
#[cfg(not(test))]
const VK_V: i32 = 0x56;

impl App {
    /// Puts `copied` on the clipboard, and keeps it here too.
    pub(super) fn hold(&mut self, copied: Copied) {
        if !clipboard::write(&copied.to_bytes()) {
            crate::worker::trace(format_args!("copy: couldn't put it on the clipboard"));
        }
        self.copying.held = Some((clipboard::sequence(), copied));
    }

    /// Ctrl+C, Ctrl+V and Ctrl+Shift+V on markups, once a frame, unless
    /// something is being typed or a dialog is up.
    pub(super) fn copy_paste_keys(&mut self, ctx: &egui::Context) {
        // Ctrl+V never reaches egui as a key: egui-winit turns it into a
        // paste of text, and only when there is text to paste. So the key is
        // read as the window's thread last saw it, and taken as pressed the
        // frame it goes down with Ctrl held.
        #[cfg(not(test))]
        let v_down = clipboard::key_is_down(VK_V);
        // Headless frames receive key events directly, without egui-winit or a Win32 window.
        #[cfg(test)]
        let v_down = ctx.input(|i| i.key_down(Key::V));
        let pressed = v_down && !self.copying.v_down;
        self.copying.v_down = v_down;
        let typing = ctx.memory(|m| m.focused().is_some());
        let dialog = self.insert_sheet.is_some() || self.tool_creator.is_some() || self.palette.open || self.popup.is_some() || self.discarding.is_some();
        if typing || self.text_editing.is_some() || dialog || self.doc.is_none() || self.sheet_mode() || self.compare.is_some() {
            return;
        }
        let (command, shift) = ctx.input(|i| (i.modifiers.command, i.modifiers.shift));
        if pressed && command {
            self.paste(shift);
        }
        if self.image_ui_ready() && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::I)) {
            self.pick_image_file(None);
        }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            self.copy_picked();
        }
    }

    /// Copies what's picked out on the page the first of it is on:
    /// measurements and clips, and markups drawn since the last save --
    /// those saved are drawn by the page, and have no points of their own to
    /// copy. Says whether anything was.
    pub(super) fn copy_picked(&mut self) -> bool {
        let Some(copied) = self.copied_rows(&self.picked_rows()) else { return false };
        let count = copied.items.len();
        self.hold(copied);
        self.toast(if count == 1 { "Copied".to_owned() } else { format!("Copied {count}") });
        true
    }

    /// What copying `picked` takes: those on the page the first of them is on
    /// that have points of their own. `None` when that is nothing.
    pub(super) fn copied_rows(&self, picked: &[RowId]) -> Option<Copied> {
        let doc = self.doc.as_ref()?;
        let page_of = |row: &RowId| match *row {
            RowId::Measure(id) => doc.session.measures().get(id).map(|m| m.page as usize),
            RowId::Drawing(uid) => doc.session.markup(uid).map(|e| e.markup.page),
            RowId::Note(_) => None,
        };
        let page = picked.iter().find_map(page_of)?;
        let space = doc.first_sheet_showing(page).and_then(|sheet| SheetSpace::of(doc, sheet))?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in picked {
            match *row {
                RowId::Measure(id) => {
                    if !seen.insert(id) { continue; }
                    let Some(markup) = doc.session.measures().get(id).filter(|m| m.page as usize == page) else { continue };
                    let mut copied = markup.clone();
                    if copied.group_id.is_some() {
                        copied.group_angle -= space.clockwise_turn();
                    }
                    copied.for_each_place_mut(|p| {
                        let [x, y] = space.seen((p.x as f32, p.y as f32));
                        *p = Pt::new(f64::from(x), f64::from(y));
                    });
                    items.push(Item::Measure(Box::new(copied)));
                }
                RowId::Drawing(uid) => {
                    let Some(m) = doc.session.markup(uid).map(|e| &e.markup).filter(|m| m.page == page && !m.points.is_empty()) else { continue };
                    let points = m.points.iter().map(|&[x, y]| space.seen((x, y))).collect();
                    items.push(Item::Drawing(Drawing { kind: m.kind, points, color: m.color, width: m.width, style: m.style.clone(), name: m.name.clone(), comment: m.comment.clone() }));
                }
                RowId::Note(_) => {}
            }
        }
        if items.is_empty() {
            return None;
        }
        Some(Copied { sheet: [space.across, space.down], items })
    }

    /// Puts down what's on the clipboard, as new markups picked out
    /// together: under the pointer if it's over a sheet, else in the middle
    /// of the sheet in view -- or `in_place`, where it was on the sheet it
    /// came from, as far across and down that sheet as it was.
    pub(super) fn paste(&mut self, in_place: bool) {
        if self.text_editing.is_some() || self.sheet_mode() || self.compare.is_some()
            || !self.doc.as_ref().is_some_and(|doc| doc.session.can_edit()) { return; }
        let Some(data) = self.read_clipboard(self.image_ui_ready()) else {
            self.toast("Nothing to paste: copy markups or an image first.".to_owned());
            return;
        };
        let pointer = self.ctx.pointer_latest_pos().and_then(|pos| self.page_rects.keys().copied().find(|&s| self.drawing_area(s).is_some_and(|r| r.contains(pos))).map(|sheet| (sheet, pos)));
        let sheet = pointer.map_or(self.current_page, |(sheet, _)| sheet);
        let Some(doc) = self.doc.as_ref() else { return };
        let (Some(space), Some(&rect)) = (SheetSpace::of(doc, sheet), self.page_rects.get(&sheet)) else { return };
        let to = match (in_place, pointer) {
            (true, _) => None,
            (false, Some((_, pos))) => Some([(pos.x - rect.min.x) / rect.width() * space.across, (pos.y - rect.min.y) / rect.height() * space.down]),
            (false, None) => {
                let seen = rect.intersect(self.viewer_rect).center();
                Some([(seen.x - rect.min.x) / rect.width() * space.across, (seen.y - rect.min.y) / rect.height() * space.down])
            }
        };
        match data {
            ClipboardPaste::Markups(copied) => { self.put_down(copied, sheet, to); }
            ClipboardPaste::Image(image) => self.paste_image(image, sheet, to),
            ClipboardPaste::Files(files) => self.paste_image_files(files.paths, files.total, sheet, to),
        }
    }

    /// Kinetic markups only (also used by control paste). A held copy falls
    /// back only as long as the system clipboard hasn't changed since then.
    pub(super) fn clipboard_contents(&self) -> Option<Copied> {
        match self.read_clipboard(false)? {
            ClipboardPaste::Markups(copied) => Some(copied),
            ClipboardPaste::Image(_) | ClipboardPaste::Files(_) => None,
        }
    }

    fn read_clipboard(&self, allow_images: bool) -> Option<ClipboardPaste> {
        let private = clipboard::read().and_then(|bytes| Copied::from_bytes(&bytes));
        let held = self.copying.held.as_ref();
        let changed = held.is_some_and(|(sequence, _)| *sequence == 0 || *sequence != clipboard::sequence());
        // Prefer an explicitly copied image to file references: the latter
        // require filesystem I/O and may have moved since they were copied.
        let external = allow_images && private.is_none() && (held.is_none() || changed);
        let image = external.then(clipboard::read_image).flatten();
        let files = (external && image.is_none()).then(clipboard::read_files).flatten();
        match paste_source(private.is_some(), changed, image.is_some(), held.is_some(), files.is_some()) {
            PasteSource::Private => private.map(ClipboardPaste::Markups),
            PasteSource::Held => held.map(|(_, copied)| ClipboardPaste::Markups(copied.clone())),
            PasteSource::Image => image.map(ClipboardPaste::Image),
            PasteSource::Files => files.map(ClipboardPaste::Files),
            PasteSource::Nothing => None,
        }
    }

    /// Puts `copied` down on sheet `sheet` as new markups picked out
    /// together, its middle at `to` (points across and down the sheet as
    /// seen), or with `None` where it was on the sheet it came from, as far
    /// across and down. Gives the new rows; none if `sheet` can't take them.
    pub(super) fn put_down(&mut self, copied: Copied, sheet: usize, to: Option<[f32; 2]>) -> Vec<RowId> {
        self.put_down_with_corners(copied, sheet, to, None)
    }

    /// For a single transformed assistant clip the four corners are already in destination PDF space.
    pub(super) fn put_down_with_corners(&mut self, copied: Copied, sheet: usize, to: Option<[f32; 2]>, clip_corners: Option<[Pt; 4]>) -> Vec<RowId> {
        let Some([left, top, right, bottom]) = copied.bounds() else { return Vec::new() };
        let Some(doc) = self.doc.as_ref() else { return Vec::new() };
        let (Some(page), Some(space)) = (doc.sheet_page(sheet), SheetSpace::of(doc, sheet)) else { return Vec::new() };
        let middle = [(left + right) / 2.0, (top + bottom) / 2.0];
        let to = to.unwrap_or([middle[0] / copied.sheet[0].max(1.0) * space.across, middle[1] / copied.sheet[1].max(1.0) * space.down]);
        let place = |[x, y]: [f32; 2]| space.user([x - middle[0] + to[0], y - middle[1] + to[1]]);

        let author = self.author_name();
        let now = chrono::Utc::now().timestamp_millis();
        let mut commands = Vec::new();
        let mut measures = Vec::new();
        let mut groups: HashMap<_, Option<markup_model::MarkupGroupId>> = HashMap::new();
        for item in &copied.items {
            if let Item::Measure(m) = item {
                if let Some(id) = m.group_id {
                    groups.entry((m.page, id)).and_modify(|fresh| {
                        fresh.get_or_insert_with(markup_model::MarkupGroupId::new);
                    }).or_insert(None);
                }
            }
        }
        for item in copied.items {
            match item {
                Item::Measure(mut markup) => {
                    if let Some(corners) = clip_corners {
                        debug_assert_eq!(markup.kind, MeasureKind::Clip);
                        markup.geometry = Geometry::Polygon { pts: corners.to_vec(), holes: Vec::new() };
                    } else { markup.for_each_place_mut(|p| {
                        let (x, y) = place([p.x as f32, p.y as f32]);
                        *p = Pt::new(f64::from(x), f64::from(y));
                    }); }
                    // A new markup of the sheet it lands on, measured by its
                    // scale.
                    markup.id = MarkupId::new();
                    markup_model::automation::set_master(&mut markup, None);
                    if markup_model::frames::names(&markup).next().is_some() { markup_model::frames::detach(&mut markup); }
                    if let Some(words) = &mut markup.extras.text { words.link = None; }
                    markup.group_id = markup.group_id.and_then(|id| groups[&(markup.page, id)]);
                    if markup.group_id.is_some() {
                        markup.group_angle += space.clockwise_turn();
                    } else {
                        markup.group_name.clear();
                        markup.group_angle = 0.0;
                    }
                    markup.page = page as u32;
                    markup.scale_ref = ScaleRef::Page;
                    markup.extras.foreign_nm = None;
                    markup.extras.changed_externally = false;
                    markup.meta.author.clone_from(&author);
                    markup.meta.created_ms = Some(now);
                    markup.meta.modified_ms = Some(now);
                    measures.push(markup.id);
                    commands.push(Command::AddMeasure(markup));
                }
                Item::Drawing(d) => {
                    let points: Vec<[f32; 2]> = d.points.iter().map(|&p| place(p).into()).collect();
                    let bounds = crate::markup::bounds(d.kind, &points, d.width);
                    commands.push(Command::AddMarkup(Markup {
                        key: None,
                        page,
                        kind: d.kind,
                        points,
                        bounds,
                        color: d.color,
                        width: d.width,
                        style: d.style,
                        name: d.name,
                        comment: d.comment,
                        author: author.clone(),
                    }));
                }
            }
        }
        let Some(doc) = self.doc.as_mut() else { return Vec::new() };
        let drawn = doc.session.apply(Command::Batch(commands));
        let rows: Vec<RowId> = measures.into_iter().map(RowId::Measure).chain(drawn.into_iter().map(RowId::Drawing)).collect();
        self.take_up_select();
        self.pick(&rows);
        self.want_measurements();
        rows
    }

    /// Points across and down sheet `sheet` as seen, of `point` in the user
    /// space of the page it shows: where `put_down` takes a middle.
    pub(super) fn seen_on(&self, sheet: usize, point: (f32, f32)) -> Option<[f32; 2]> {
        SheetSpace::of(self.doc.as_ref()?, sheet).map(|space| space.seen(point))
    }
}

/// Decode packed Windows BITMAPINFOHEADER or newer DIBs (without a BMP file
/// header). Bounds are checked before allocating the unpacked straight RGBA.
#[cfg(any(windows, test))]
fn decode_dib(bytes: &[u8]) -> Option<ImageSource> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?));
    let u32_at = |i: usize| Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?));
    let header = u32_at(0)? as usize;
    if header < 40 || header > bytes.len() || u16_at(12)? != 1 { return None; }
    let width = u32::try_from(u32_at(4)? as i32).ok()?;
    let signed_height = u32_at(8)? as i32;
    let height = signed_height.unsigned_abs();
    let count = u64::from(width) * u64::from(height);
    use crate::image_import::{MAX_PIXELS, MAX_RASTER_SIDE};
    if count == 0 || count > MAX_PIXELS || width > MAX_RASTER_SIDE || height > MAX_RASTER_SIDE { return None; }
    let bits = u16_at(14)?;
    let compression = u32_at(16)?;
    if !matches!((compression, bits), (0, 24 | 32) | (3 | 6, 16 | 32)) { return None; }

    let (masks, extra) = if compression == 0 {
        ([0x00ff_0000, 0x0000_ff00, 0x0000_00ff, if bits == 32 { 0xff00_0000 } else { 0 }], 0)
    } else {
        // BITMAPINFOHEADER carries masks immediately after the header;
        // V2/V3/V4/V5 have them in the header itself.
        let alpha = if header >= 56 || (header == 40 && compression == 6) { u32_at(52)? } else { 0 };
        if (header != 40 && header < 52) || (compression == 6 && alpha == 0) { return None; }
        ([u32_at(40)?, u32_at(44)?, u32_at(48)?, alpha], if header == 40 { if compression == 6 { 16 } else { 12 } } else { 0 })
    };
    let mut used = 0;
    for (i, mask) in masks.into_iter().enumerate() {
        if mask == 0 && i == 3 { continue; }
        if mask == 0 || mask & used != 0 || mask.leading_zeros() < u32::from(32 - bits) { return None; }
        let run = mask >> mask.trailing_zeros();
        if run & run.wrapping_add(1) != 0 { return None; }
        used |= mask;
    }
    let palette = (u32_at(32)? as usize).checked_mul(4)?;
    let base = header.checked_add(extra)?.checked_add(palette)?;
    let bytes_per_pixel = usize::from(bits / 8);
    let row = (width as usize * bytes_per_pixel + 3) & !3;
    let packed = bytes.get(base..base.checked_add(row * height as usize)?)?;
    let channels = masks.map(|mask| (mask, mask.trailing_zeros(), mask.checked_shr(mask.trailing_zeros()).unwrap_or(0)));
    let mut pixels = Vec::with_capacity(count as usize * 4);
    let mut any_alpha = false;
    for y in 0..height as usize {
        let src_y = if signed_height < 0 { y } else { height as usize - 1 - y };
        for bytes in packed[src_y * row..][..width as usize * bytes_per_pixel].chunks_exact(bytes_per_pixel) {
            let mut word = [0; 4];
            word[..bytes_per_pixel].copy_from_slice(bytes);
            let word = u32::from_le_bytes(word);
            let rgba = channels.map(|(mask, shift, max)| {
                if max == 0 { 255 } else { ((u64::from((word & mask) >> shift) * 255 + u64::from(max) / 2) / u64::from(max)) as u8 }
            });
            any_alpha |= rgba[3] != 0;
            pixels.extend(rgba);
        }
    }
    // Screenshots often set the unused alpha byte to zero in every pixel.
    if bits == 32 && !any_alpha {
        pixels[3..].iter_mut().step_by(4).for_each(|alpha| *alpha = 255);
    }
    Some(ImageSource::Rgba { width, height, pixels })
}

/// Validates the packed DROPFILES list before giving the handle to the shell.
/// The visitor sees raw path bytes (UTF-16LE or ANSI); DragQueryFileW does
/// the real Windows code-page conversion for ANSI data.
#[cfg(any(windows, test))]
fn dropfiles_paths(bytes: &[u8], mut path: impl FnMut(bool, &[u8])) -> Option<usize> {
    let header = bytes.get(..20)?;
    let offset = u32::from_le_bytes(header[..4].try_into().ok()?) as usize;
    let wide = u32::from_le_bytes(header[16..20].try_into().ok()?) != 0;
    let unit = if wide { 2 } else { 1 };
    if offset < 20 || offset % unit != 0 { return None; }
    let mut tail = bytes.get(offset..)?;
    let mut count = 0;
    loop {
        let end = tail.chunks_exact(unit).position(|c| c.iter().all(|&b| b == 0))? * unit;
        if end == 0 {
            if count == 0 && !tail.get(unit..2 * unit)?.iter().all(|&b| b == 0) { return None; }
            return Some(count);
        }
        path(wide, &tail[..end]);
        count += 1;
        tail = &tail[end + unit..];
    }
}

#[cfg(all(windows, not(test)))]
mod clipboard {
    use crate::image_import::{ImageSource, MAX_ENCODED_BYTES, MAX_PIXELS};
    use std::os::windows::ffi::OsStringExt;
    use super::FileDrop;

    // The regular build does not enable windows-sys's UI Shell feature.
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn DragQueryFileW(drop: *mut std::ffi::c_void, index: u32, path: *mut u16, capacity: u32) -> u32;
    }
    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetKeyState};

    // A private payload can contain several images. Larger copies can still
    // be held locally, without handing a huge allocation to another process.
    const MAX_PRIVATE: usize = MAX_ENCODED_BYTES * 8;

    /// The clipboard format clips go in, registered once.
    fn format() -> u32 {
        static FORMAT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *FORMAT.get_or_init(|| registered("Kinetic PDF markups"))
    }

    fn registered(name: &str) -> u32 {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a null-terminated UTF-16 string that outlives the call.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    pub(super) fn sequence() -> u32 {
        // SAFETY: no pointers.
        unsafe { GetClipboardSequenceNumber() }
    }

    /// Opens the clipboard for the window in front, which is this app's while
    /// its keys are being read. A clipboard opened with no window can't be
    /// written to once it's emptied.
    fn open() -> bool {
        // SAFETY: plain Win32 calls with no pointers of ours.
        unsafe {
            let window: HWND = GetActiveWindow();
            (0..5).any(|attempt| {
                // Another program may have it open for a moment.
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                OpenClipboard(window) != 0
            })
        }
    }

    pub(super) fn write(bytes: &[u8]) -> bool {
        let format = format();
        // With no window of ours in front -- a clip lifted after the user
        // moved to another program, automation, a test -- the clipboard would
        // be emptied for nobody and not written: what someone else copied
        // stays, and the copy held here is pasted instead.
        // SAFETY: no pointers.
        if bytes.len() > MAX_PRIVATE || format == 0 || unsafe { GetActiveWindow() }.is_null() || !open() {
            return false;
        }
        // SAFETY: the memory is ours until SetClipboardData takes it, is
        // locked while it's written, and is written within its size.
        unsafe {
            let written = (|| {
                if EmptyClipboard() == 0 {
                    return false;
                }
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if memory.is_null() {
                    return false;
                }
                let into = GlobalLock(memory) as *mut u8;
                if into.is_null() {
                    GlobalFree(memory);
                    return false;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), into, bytes.len());
                GlobalUnlock(memory);
                if SetClipboardData(format, memory).is_null() {
                    GlobalFree(memory);
                    return false;
                }
                true
            })();
            CloseClipboard();
            written
        }
    }

    fn read_format(format: u32, max: usize) -> Option<Vec<u8>> {
        // SAFETY: only use the clipboard-owned handle while the clipboard is
        // open, and copy only within the locked allocation and the limit.
        unsafe {
            if format == 0 || IsClipboardFormatAvailable(format) == 0 || !open() { return None; }
            let read = (|| {
                let memory = GetClipboardData(format);
                if memory.is_null() { return None; }
                let size = GlobalSize(memory);
                if size == 0 || size > max { return None; }
                let from = GlobalLock(memory) as *const u8;
                if from.is_null() { return None; }
                let bytes = std::slice::from_raw_parts(from, size).to_vec();
                GlobalUnlock(memory);
                Some(bytes)
            })();
            CloseClipboard();
            read
        }
    }

    pub(super) fn read() -> Option<Vec<u8>> {
        read_format(format(), MAX_PRIVATE)
    }

    pub(super) fn read_image() -> Option<ImageSource> {
        static PNG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        const CF_DIBV5: u32 = 17;
        const CF_DIB: u32 = 8;
        // At most four bytes per pixel plus headers, palette and row padding.
        const MAX_DIB: usize = MAX_PIXELS as usize * 4 + 1024 * 1024;
        if let Some(bytes) = read_format(*PNG.get_or_init(|| registered("PNG")), MAX_ENCODED_BYTES) {
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return Some(ImageSource::Png(bytes)); }
        }
        [CF_DIBV5, CF_DIB].into_iter().find_map(|format| super::decode_dib(&read_format(format, MAX_DIB)?))
    }

    pub(super) fn read_files() -> Option<FileDrop> {
        const CF_HDROP: u32 = 15;
        const MAX_DROP_BYTES: usize = 4 * 1024 * 1024;
        const MAX_PATH_UNITS: u32 = 32_767;
        // SAFETY: validate the bounded HGLOBAL while locked. The clipboard
        // owns the HDROP; query it only while open and never call DragFinish.
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 || !open() { return None; }
            let read = (|| {
                let drop = GetClipboardData(CF_HDROP);
                if drop.is_null() { return None; }
                let size = GlobalSize(drop);
                if !(20..=MAX_DROP_BYTES).contains(&size) { return None; }
                let data = GlobalLock(drop) as *const u8;
                if data.is_null() { return None; }
                let count = super::dropfiles_paths(std::slice::from_raw_parts(data, size), |_, _| {});
                GlobalUnlock(drop);
                let count = count?;
                let total = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0) as usize;
                if total == 0 || total != count { return None; }
                let paths = (0..total.min(crate::app::insert_image::MAX_PASTED_FILES) as u32).filter_map(|index| {
                    let len = DragQueryFileW(drop, index, std::ptr::null_mut(), 0);
                    if !(1..=MAX_PATH_UNITS).contains(&len) { return None; }
                    let mut path = vec![0; len as usize + 1];
                    let copied = DragQueryFileW(drop, index, path.as_mut_ptr(), len + 1);
                    (copied == len).then(|| std::ffi::OsString::from_wide(&path[..len as usize]).into())
                }).collect();
                Some(FileDrop { paths, total })
            })();
            CloseClipboard();
            read
        }
    }

    pub(super) fn key_is_down(key: i32) -> bool {
        // SAFETY: no pointers.
        unsafe { GetKeyState(key) < 0 }
    }
}

// Unit tests must not replace the user's clipboard or read a clip from another window.
#[cfg(any(not(windows), test))]
mod clipboard {
    pub(super) fn write(_: &[u8]) -> bool {
        false
    }

    pub(super) fn read() -> Option<Vec<u8>> {
        None
    }

    pub(super) fn read_image() -> Option<super::ImageSource> { None }
    pub(super) fn read_files() -> Option<super::FileDrop> { None }
    pub(super) fn sequence() -> u32 { 1 }

    #[cfg(not(test))]
    pub(super) fn key_is_down(_: i32) -> bool {
        false
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn dib(header: usize, width: i32, height: i32, bits: u16, compression: u32) -> Vec<u8> {
        let mut data = vec![0_u8; header];
        data[..4].copy_from_slice(&(header as u32).to_le_bytes());
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12..14].copy_from_slice(&1_u16.to_le_bytes());
        data[14..16].copy_from_slice(&bits.to_le_bytes());
        data[16..20].copy_from_slice(&compression.to_le_bytes());
        data
    }

    fn rgba(data: &[u8]) -> (u32, u32, Vec<u8>) {
        let Some(ImageSource::Rgba { width, height, pixels }) = decode_dib(data) else { panic!("valid DIB") };
        (width, height, pixels)
    }

    #[test]
    fn dib_rgb_reads_padded_bottom_up_bgr_and_top_down_bgra() {
        let mut bottom_up = dib(40, 1, 2, 24, 0);
        bottom_up.extend([255, 0, 0, 9, 0, 0, 255, 9]); // Blue bottom, red top.
        assert_eq!(rgba(&bottom_up), (1, 2, vec![255, 0, 0, 255, 0, 0, 255, 255]));
        let mut top_down = dib(40, 1, -2, 32, 0);
        top_down.extend([0, 0, 255, 0, 0, 255, 0, 128]);
        assert_eq!(rgba(&top_down), (1, 2, vec![255, 0, 0, 0, 0, 255, 0, 128]));
        top_down[47] = 0;
        assert_eq!(rgba(&top_down), (1, 2, vec![255, 0, 0, 255, 0, 255, 0, 255]));
    }

    #[test]
    fn dib_bitfields_read_explicit_channels_and_reject_bad_bounds() {
        let mut v5 = dib(124, 1, -1, 32, 3);
        for (at, mask) in [0xff_u32, 0xff00, 0xff0000, 0xff000000].into_iter().enumerate() {
            v5[40 + 4 * at..44 + 4 * at].copy_from_slice(&mask.to_le_bytes());
        }
        v5.extend([1, 2, 3, 4]);
        assert_eq!(rgba(&v5), (1, 1, vec![1, 2, 3, 4]));
        assert!(decode_dib(&v5[..127]).is_none());
        v5[44] = 1; // The green mask now overlaps the red mask.
        assert!(decode_dib(&v5).is_none());
        assert!(decode_dib(&dib(40, 10, i32::MIN, 32, 0)).is_none());

        let mut packed16 = dib(40, 1, 1, 16, 3);
        for bits in [0xf800_u32, 0x07e0, 0x001f] { packed16.extend(bits.to_le_bytes()); }
        packed16.extend([0x1f, 0x80, 0, 0]);
        assert_eq!(rgba(&packed16), (1, 1, vec![132, 0, 255, 255]));
    }

    #[test]
    fn dropfiles_parses_wide_and_ansi_lists_without_reading_past_the_buffer() {
        let paths = [r"C:\images\rose.png", r"D:\photos\pine.jpg"];
        for wide in [false, true] {
            let mut drop = vec![0; 24]; // DROPFILES plus padding before pFiles.
            drop[..4].copy_from_slice(&24_u32.to_le_bytes());
            drop[16] = u8::from(wide);
            let expected: Vec<Vec<u8>> = paths.iter().map(|p| {
                if wide { p.encode_utf16().flat_map(u16::to_le_bytes).collect() } else { p.as_bytes().to_vec() }
            }).collect();
            let nul = if wide { &[0, 0][..] } else { &[0][..] };
            for path in &expected {
                drop.extend(path);
                drop.extend(nul);
            }
            drop.extend(nul);
            let mut parsed = Vec::new();
            assert_eq!(dropfiles_paths(&drop, |flag, path| {
                assert_eq!(flag, wide);
                parsed.push(path.to_vec());
            }), Some(2));
            assert_eq!(parsed, expected);
            for end in 0..drop.len() {
                assert!(dropfiles_paths(&drop[..end], |_, _| {}).is_none(), "accepted truncated length {end}");
            }
            for offset in [19_u32, u32::MAX] {
                drop[..4].copy_from_slice(&offset.to_le_bytes());
                assert!(dropfiles_paths(&drop, |_, _| {}).is_none());
            }
        }
    }

    #[test]
    fn paste_prefers_private_markups_then_unchanged_held_copy_then_pixels_then_files() {
        use PasteSource::*;
        assert_eq!(paste_source(true, true, true, true, true), Private);
        assert_eq!(paste_source(false, false, true, true, true), Held);
        assert_eq!(paste_source(false, true, true, true, true), Image);
        assert_eq!(paste_source(false, true, false, true, true), Files);
        assert_eq!(paste_source(false, true, false, true, false), Nothing);
        assert_eq!(paste_source(false, false, true, false, false), Image);
        assert_eq!(paste_source(false, false, false, false, true), Files);
        assert_eq!(paste_source(false, false, false, false, false), Nothing);
    }

    #[test]
    fn paste_centres_the_visible_curve_not_its_chord_or_control() {
        let path = Geometry::CurvedPath {
            anchors: vec![Pt::new(10.0, 0.0), Pt::new(110.0, 0.0)], controls: vec![Some(Pt::new(60.0, 100.0))],
        };
        let markup = MeasureMarkup::new(0, MeasureKind::Length, path);
        let copy = Copied { sheet: [300.0, 300.0], items: vec![Item::Measure(Box::new(markup))] };
        assert_eq!(copy.bounds(), Some([10.0, 0.0, 110.0, 50.0]));
    }

    #[test]
    fn what_is_copied_goes_on_the_clipboard_and_comes_back_the_same() {
        let art = ClipArt::new(b"%PDF-1.7 the drawing".to_vec(), [120.5, 80.25]).with_crop([10.5, 20.25, 110.5, 70.25]);
        let mut copied = Copied::clip(art, [841.0, 594.0], [[10.0, 90.0], [110.0, 90.0], [110.0, 40.0], [10.0, 40.0]]);
        let length = MeasureMarkup::new(3, MeasureKind::Length, Geometry::Line { a: Pt::new(1.0, 2.0), b: Pt::new(3.0, 4.0) });
        copied.items.push(Item::Measure(Box::new(length.clone())));
        copied.items.push(Item::Drawing(Drawing {
            kind: MarkupKind::Arrow,
            points: vec![[5.0, 5.0], [50.0, 60.0]],
            color: [1.0, 0.0, 0.0],
            width: 2.0,
            style: DrawStyle::default(),
            name: "Up".into(),
            comment: "this way".into(),
        }));
        let back = Copied::from_bytes(&copied.to_bytes()).expect("it reads back");
        assert_eq!(back.sheet, [841.0, 594.0]);
        let Item::Measure(clip) = &back.items[0] else { panic!("the clip first") };
        let art = clip.extras.clip.as_ref().expect("with its drawing");
        assert_eq!((art.size, art.pdf.as_slice()), ([120.5, 80.25], b"%PDF-1.7 the drawing".as_slice()));
        assert_eq!(art.crop, [10.5, 20.25, 110.5, 70.25]);
        let Item::Measure(original) = &copied.items[0] else { panic!("original clip") };
        assert_eq!(clip.geometry, original.geometry);
        let Item::Measure(back_length) = &back.items[1] else { panic!("then the length") };
        assert_eq!(back_length.geometry, length.geometry);
        let Item::Drawing(arrow) = &back.items[2] else { panic!("then the arrow") };
        assert_eq!((arrow.kind, arrow.points.clone(), arrow.comment.as_str()), (MarkupKind::Arrow, vec![[5.0, 5.0], [50.0, 60.0]], "this way"));
        assert!(Copied::from_bytes(b"KPDFCPY1 but nothing after").is_none());
        assert!(Copied::from_bytes(b"something else entirely").is_none());
    }

    #[test]
    fn legacy_clipboard_clip_defaults_to_its_whole_drawing() {
        let art = ClipArt::new(b"%PDF-1.7 the drawing".to_vec(), [120.5, 80.25]);
        let copied = Copied::clip(art, [841.0, 594.0], [[10.0, 90.0], [130.5, 90.0], [130.5, 9.75], [10.0, 9.75]]);
        let bytes = copied.to_bytes();
        let length = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[16..16 + length]).unwrap();
        assert!(json.contains("\"art\":[0,[120.5,80.25]]"));
        assert!(!json.contains("\"crop\""));
        let back = Copied::from_bytes(&bytes).unwrap();
        let [Item::Measure(clip)] = back.items.as_slice() else { panic!("one copied clip") };
        let art = clip.extras.clip.as_ref().unwrap();
        assert_eq!(art.crop, [0.0, 0.0, 120.5, 80.25]);
    }

    #[test]
    fn legacy_clipboard_markup_defaults_to_an_unnamed_unrotated_group() {
        let mut m = MeasureMarkup::new(0, MeasureKind::Line, Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(50.0, 0.0) });
        m.group_id = Some(markup_model::MarkupGroupId::new());
        let ids = (m.id, m.group_id);
        let copied = Copied { sheet: [612.0, 792.0], items: vec![Item::Measure(Box::new(m))] };
        let bytes = copied.to_bytes();
        // This payload has no PDF blobs. Inspect the JSON without going through
        // serde_json::Value, which can't represent these u128 IDs.
        let json = std::str::from_utf8(&bytes[MAGIC.len() + 8..]).unwrap();
        assert!(json.contains("\"group_id\""));
        assert!(!json.contains("\"group_name\"") && !json.contains("\"group_angle\""));
        let back = Copied::from_bytes(&bytes).unwrap();
        let [Item::Measure(back)] = back.items.as_slice() else { panic!("one copied markup") };
        assert_eq!((back.id, back.group_id), ids);
        assert!(back.group_name.is_empty());
        assert_eq!(back.group_angle, 0.0);
    }

    #[test]
    fn pasted_group_is_independent_of_its_source_and_other_pastes() {
        let (mut app, _) = super::super::tests::app_with_a_document();
        let doc = app.doc.as_mut().unwrap();
        let bounds = PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 };
        doc.geometry[0] = Some(PageGeometry { rotation: 1, bounds });
        let source = markup_model::MarkupGroupId::new();
        let rows = [20.0, 40.0].map(|y| {
            let mut m = MeasureMarkup::new(0, MeasureKind::Line, Geometry::Line { a: Pt::new(0.0, y), b: Pt::new(60.0, y) });
            let id = m.id;
            m.group_id = Some(source);
            m.group_name = "Rails".into();
            m.group_angle = 0.25;
            doc.session.apply(Command::AddMeasure(Box::new(m)));
            RowId::Measure(id)
        });
        let copied = app.copied_rows(&rows).unwrap();
        let copied = Copied::from_bytes(&copied.to_bytes()).unwrap();
        app.doc.as_mut().unwrap().geometry[0] = Some(PageGeometry { rotation: 2, bounds });
        let expected_angle = 0.25 + std::f64::consts::FRAC_PI_2;
        for _ in 0..2 {
            let pasted = app.put_down(copied.clone(), 0, None);
            let [RowId::Measure(a), RowId::Measure(b)] = pasted[..] else { panic!("expected two pasted lines") };
            let session = &app.doc.as_ref().unwrap().session;
            assert_ne!(session.measures().get(a).unwrap().group_id, Some(source));
            for id in [a, b] {
                let m = session.measures().get(id).unwrap();
                assert_eq!(m.group_name, "Rails");
                assert!((m.group_angle - expected_angle).abs() < 1e-12);
            }
            let members = session.group_members(a);
            assert!(members.len() == 2 && members.contains(&a) && members.contains(&b));
        }
        let one = app.copied_rows(&[rows[0], rows[0]]).unwrap();
        let pasted = app.put_down(one, 0, None);
        let [RowId::Measure(id)] = pasted[..] else { panic!("expected one pasted line") };
        let session = &app.doc.as_ref().unwrap().session;
        assert!(session.group_members(id).is_empty());
        let m = session.measures().get(id).unwrap();
        assert!(m.group_name.is_empty());
        assert_eq!(m.group_angle, 0.0);
    }

    #[test]
    fn a_sheet_s_space_runs_across_and_down_it_as_it_is_seen() {
        // A portrait page turned a quarter: its left edge along the top.
        let g = PageGeometry { rotation: 1, bounds: crate::domain::PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 } };
        let space = SheetSpace { g, across: 800.0, down: 600.0 };
        assert_eq!(space.seen((0.0, 0.0)), [0.0, 0.0], "the page's bottom left is the sheet's top left");
        assert_eq!(space.seen((0.0, 100.0)), [100.0, 0.0], "up the page is across the sheet");
        let (x, y) = space.user([100.0, 50.0]);
        assert!((x - 50.0).abs() < 1e-3 && (y - 100.0).abs() < 1e-3, "{x}, {y}");
    }
}
