//! An overlay written out as a PDF: two drawing sets, sheet by sheet, each
//! in a colour of its own and laid over the other.
//!
//! Every sheet of each set is drawn as it is -- vectors that print and zoom,
//! not a picture of a drawing -- with its colours rewritten: each colour the
//! content sets is followed by its tint, as much of the set's colour as the
//! original is dark, and every graphics state is made to multiply. So where
//! both sets draw comes out dark, and where only one does keeps its colour,
//! as Kinetic Compare's preview shows it. A luminosity soft mask would tint a
//! page without rewriting anything, but the GPU renderer can't draw those,
//! and an overlay drawn by pdfium is too slow to be worth having.
//!
//! Each set is an optional content group -- a layer -- of its own, so either
//! can be turned off in any viewer. And the catalogue says, under `/KPDFCompare`,
//! which layer is which, so this app can fade from one set to the other
//! (`compare_layers`).
//!
//! Images have no colour operators to rewrite. An isolated luminosity/screen
//! form tints each image as it is drawn, sharing the original sample stream.
//! The GPU recognises that form and fades it like any other layer content.
//! Inline images with unverified lengths stay in place. Stencils and knockout
//! groups keep their existing paints. Shadings and patterns remain follow-up work.
//!
//! Page and form streams are inflated and scanned in parallel. Images are
//! resolved by actual Do calls; sharing resources doesn't copy them per form.
//!
//! PATH: src/overlay.rs
//! CONSUMED BY: app comparison export and overlay tests. Output uses conservative
//! destination inspection and atomic publication; neither input may be replaced.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::ops::Range;
use std::path::Path;

use gpu_lines::lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use gpu_lines::{page_size, Tint};
use pdf_content::lexer::{each_operation_with_inline_length, Operand};

/// Placement of the compared sheet relative to the original. Offsets are
/// fractions of the original's width and height, so a document alignment
/// also works for sheets of different paper sizes. Resizing and turning keep
/// the centre. `rotation` is in degrees, clockwise as the sheet is seen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Alignment {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
    pub rotation: f32,
}

impl Default for Alignment {
    fn default() -> Self {
        Self { scale: [1.0; 2], offset: [0.0; 2], rotation: 0.0 }
    }
}

/// Common top-down placement used by the live comparison and PDF export.
/// `origins` are the top-left corners of the scaled sheets before the
/// compared one is turned about its centre by `rotation` degrees.
pub(crate) struct OverlayLayout {
    pub size: [f32; 2],
    pub origins: [[f32; 2]; 2],
    pub scales: [[f32; 2]; 2],
    pub rotation: f32,
}

impl OverlayLayout {
    /// The affine map `[a, b, c, d, e, f]` taking a point of sheet `side`
    /// (`size` points, x across and y down from its top-left corner) to the
    /// overlay, top-down as well: `x' = a x + c y + e`, `y' = b x + d y + f`.
    pub fn matrix(&self, side: usize, size: [f32; 2]) -> [f32; 6] {
        let [sx, sy] = self.scales[side];
        let [x, y] = self.origins[side];
        if side == 0 || self.rotation == 0.0 {
            return [sx, 0.0, 0.0, sy, x, y];
        }
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let half = [size[0] * sx * 0.5, size[1] * sy * 0.5];
        [
            cos * sx, sin * sx, -sin * sy, cos * sy,
            x + half[0] - cos * half[0] + sin * half[1],
            y + half[1] - sin * half[0] - cos * half[1],
        ]
    }
}

pub(crate) fn overlay_layout(sizes: [[f32; 2]; 2], alignment: Option<Alignment>) -> OverlayLayout {
    let [a, b] = sizes;
    let alignment = alignment.filter(|_| a[0] > 0.0 && b[0] > 0.0);
    let scale = alignment.map_or([1.0; 2], |v| v.scale);
    // Whole turns are upright; the sign is kept, so a hair's turn anticlockwise
    // doesn't round up to a whole one clockwise.
    let rotation = alignment.map_or(0.0, |v| v.rotation) % 360.0;
    let rotation = if rotation.is_finite() { rotation } else { 0.0 };
    let origin = alignment.map_or([0.0; 2], |v| [
        (a[0] - b[0] * scale[0]) * 0.5 + v.offset[0] * a[0],
        (a[1] - b[1] * scale[1]) * 0.5 + v.offset[1] * a[1],
    ]);
    // What the compared sheet covers: upright, exactly its scaled box, as it
    // always was; turned, as far as its corners reach about its centre.
    let (low, high) = if rotation == 0.0 {
        (origin, [origin[0] + b[0] * scale[0], origin[1] + b[1] * scale[1]])
    } else {
        let (sin, cos) = rotation.to_radians().sin_cos();
        let half = [b[0] * scale[0] * 0.5, b[1] * scale[1] * 0.5];
        let reach = [cos.abs() * half[0] + sin.abs() * half[1], sin.abs() * half[0] + cos.abs() * half[1]];
        let centre = [origin[0] + half[0], origin[1] + half[1]];
        ([centre[0] - reach[0], centre[1] - reach[1]], [centre[0] + reach[0], centre[1] + reach[1]])
    };
    let min = [low[0].min(0.0), low[1].min(0.0)];
    OverlayLayout {
        size: [a[0].max(high[0]) - min[0], a[1].max(high[1]) - min[1]],
        origins: [[-min[0], -min[1]], [origin[0] - min[0], origin[1] - min[1]]],
        scales: [[1.0; 2], scale],
        rotation,
    }
}

/// Where the catalogue says which layer is which set.
pub const MARKER: &[u8] = b"KPDFCompare";

/// The layers of an overlay written here, by object number and generation:
/// the original's, then the compared set's. `None` for any other PDF.
pub fn compare_layers(doc: &Document) -> Option<[(u32, u16); 2]> {
    let catalog = doc.catalog().ok()?;
    let marker = doc.dereference(catalog.get(MARKER).ok()?).ok()?.1.as_dict().ok()?;
    let layers = doc.dereference(marker.get(b"Layers").ok()?).ok()?.1.as_array().ok()?;
    match layers.as_slice() {
        [Object::Reference(a), Object::Reference(b)] => Some([*a, *b]),
        _ => None,
    }
}

/// The colour a shape of colour `rgb` is drawn in, in `tint`: multiplied onto
/// white paper, the tint where the shape was black and nothing where it was
/// white, as the GPU overlay's shader works it out.
fn tinted(rgb: [f32; 3], tint: [f32; 3]) -> [f32; 3] {
    let luminance = 0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2];
    let ink = (1.0 - luminance).clamp(0.0, 1.0);
    [0, 1, 2].map(|c| 1.0 - ink * (1.0 - tint[c]))
}

/// What a colour operator's operands mean, as RGB. `None` for a pattern, or
/// a space it can't read, which are left alone.
fn colour_of(op: &[u8], operands: &[f32], named: bool) -> Option<[f32; 3]> {
    if named {
        return None;
    }
    match (op, operands.len()) {
        (b"g" | b"G", 1) => Some([operands[0]; 3]),
        (b"rg" | b"RG", 3) => Some([operands[0], operands[1], operands[2]]),
        (b"k" | b"K", 4) | (b"sc" | b"SC" | b"scn" | b"SCN", 4) => {
            let (c, m, y, k) = (operands[0], operands[1], operands[2], operands[3]);
            Some([(1.0 - (c + k)).max(0.0), (1.0 - (m + k)).max(0.0), (1.0 - (y + k)).max(0.0)])
        }
        (b"sc" | b"SC" | b"scn" | b"SCN", 1) => Some([operands[0]; 3]),
        (b"sc" | b"SC" | b"scn" | b"SCN", 3) => Some([operands[0], operands[1], operands[2]]),
        _ => None,
    }
}

enum Edit {
    Text(String),
    Draw(Vec<u8>),
    FormState(String),
    Inline,
}

/// Plan the HEAD colour insertions and note image candidates in stream order.
/// Until a Do is resolved in its drawing scope it could just as well be a form.
fn recolour(content: &[u8], tint: [f32; 3], named_space: impl Fn(&[u8]) -> Option<usize>) -> Vec<(Range<usize>, Edit)> {
    let stroking = |op: &[u8]| op.iter().all(|b| b.is_ascii_uppercase());
    let mut edits = Vec::new();
    let mut inline = None;
    each_operation_with_inline_length(content, |items, bytes| inline_length(items, bytes, &named_space), |op, operands, range, verified| {
        match op {
            b"BI" => inline = Some((range.start, false)),
            b"ID" => if let Some((_, lift)) = &mut inline { *lift = verified && inline_is_tintable(operands); },
            b"EI" => if let Some((start, true)) = inline.take() { edits.push((start..range.end, Edit::Inline)); },
            b"Do" => if let [Operand::Name(raw)] = operands {
                // The name is a subslice immediately after the slash.
                let start = raw.as_ptr() as usize - content.as_ptr() as usize - 1;
                edits.push((start..range.end, Edit::Draw(unescape_name(raw).into_owned())));
            },
            _ => (),
        }
        // Choosing a colour space sets its default colour, black, which would
        // wipe a tint written before it: so that's tinted too.
        let rgb = if matches!(op, b"cs" | b"CS") {
            Some([0.0; 3])
        } else if matches!(op, b"g" | b"G" | b"rg" | b"RG" | b"k" | b"K" | b"sc" | b"SC" | b"scn" | b"SCN") {
            let named = operands.last().is_some_and(|o| o.name().is_some());
            let numbers: Vec<f32> = operands.iter().filter_map(|o| o.number()).collect();
            colour_of(op, &numbers, named)
        } else {
            None
        };
        if let Some(rgb) = rgb {
            let [r, g, b] = tinted(rgb, tint);
            let set = if stroking(op) { "RG" } else { "rg" };
            edits.push((range.end..range.end, Edit::Text(format!(" {r:.4} {g:.4} {b:.4} {set}"))));
        }
        true
    });
    edits
}

fn unescape_name(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.contains(&b'#') { return Cow::Borrowed(raw); }
    let mut name = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while let [b, tail @ ..] = rest {
        if let (b'#', [hi, lo, tail @ ..]) = (b, tail) {
            if let (Some(hi), Some(lo)) = ((*hi as char).to_digit(16), (*lo as char).to_digit(16)) {
                name.push((hi * 16 + lo) as u8);
                rest = tail;
                continue;
            }
        }
        name.push(*b);
        rest = tail;
    }
    Cow::Owned(name)
}

fn inline_item<'a, 'b>(items: &'b [Operand<'a>], short: &[u8], full: &[u8]) -> Option<&'b Operand<'a>> {
    items.chunks_exact(2).rev().find_map(|pair| {
        let key = unescape_name(pair[0].name()?);
        (key.as_ref() == short || key.as_ref() == full).then_some(&pair[1])
    })
}

fn inline_space<'a>(item: &Operand<'a>) -> Option<Cow<'a, [u8]>> {
    let item = match item { Operand::Array(items) => items.first()?, one => one };
    Some(unescape_name(item.name()?))
}

fn components(space: &[u8]) -> Option<usize> {
    match space {
        b"G" | b"DeviceGray" | b"I" | b"Indexed" => Some(1),
        b"RGB" | b"DeviceRGB" => Some(3),
        b"CMYK" | b"DeviceCMYK" => Some(4),
        _ => None,
    }
}

fn inline_is_tintable(items: &[Operand<'_>]) -> bool {
    inline_item(items, b"IM", b"ImageMask") != Some(&Operand::Bool(true))
        && (inline_item(items, b"F", b"Filter").is_some()
            || inline_item(items, b"CS", b"ColorSpace").and_then(inline_space).is_some_and(|s| components(&s).is_some()))
}

fn inline_length(items: &[Operand<'_>], bytes: &[u8], named_space: &impl Fn(&[u8]) -> Option<usize>) -> Option<usize> {
    if let Some(filter) = inline_item(items, b"F", b"Filter") {
        if !matches!(inline_space(filter)?.as_ref(), b"Fl" | b"FlateDecode") { return None; }
        // Find the zlib endpoint without keeping or re-encoding its samples.
        let mut decoder = flate2::Decompress::new(true);
        let mut scratch = [0; 8192];
        loop {
            let (input, output) = (decoder.total_in(), decoder.total_out());
            match decoder.decompress(bytes.get(input as usize..)?, &mut scratch, flate2::FlushDecompress::None).ok()? {
                flate2::Status::StreamEnd => return Some(decoder.total_in() as usize),
                _ if (input, output) == (decoder.total_in(), decoder.total_out()) || decoder.total_out() > 128 << 20 => return None,
                _ => (),
            }
        }
    }
    let integer = |short: &[u8], full: &[u8]| -> Option<usize> {
        let Operand::Number(raw) = inline_item(items, short, full)? else { return None };
        std::str::from_utf8(raw).ok()?.parse().ok()
    };
    let (count, bits) = if inline_item(items, b"IM", b"ImageMask") == Some(&Operand::Bool(true)) {
        (1, 1)
    } else {
        let space = inline_space(inline_item(items, b"CS", b"ColorSpace")?)?;
        let bits = integer(b"BPC", b"BitsPerComponent")?;
        if !matches!(bits, 1 | 2 | 4 | 8 | 16) { return None; }
        (components(&space).or_else(|| named_space(&space))?, bits)
    };
    let (w, h) = (integer(b"W", b"Width")?, integer(b"H", b"Height")?);
    if w == 0 || h == 0 { return None; }
    w.checked_mul(count)?.checked_mul(bits)?.div_ceil(8).checked_mul(h)
}

/// Copies `object` and everything it refers to into `to`, noting the forms
/// met on the way to recolour after, and making every graphics state
/// multiply: a drawing's own say `/BM /Normal`, which would switch the
/// multiply back off partway through a sheet. Ids are reserved before
/// contents are copied, so what refers back to itself doesn't go round for
/// ever.
fn import(from: &Document, to: &mut Document, object: &Object, done: &mut HashMap<ObjectId, ObjectId>, forms: &mut Vec<ObjectId>) -> Object {
    match object {
        Object::Reference(id) => {
            if let Some(&already) = done.get(id) {
                return Object::Reference(already);
            }
            let new_id = to.new_object_id();
            done.insert(*id, new_id);
            let copied = match from.get_object(*id) {
                Ok(target) => import(from, to, target, done, forms),
                Err(_) => Object::Null,
            };
            if matches!(&copied, Object::Stream(s) if s.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Form")) {
                forms.push(new_id);
            }
            to.objects.insert(new_id, copied);
            Object::Reference(new_id)
        }
        Object::Array(items) => Object::Array(items.iter().map(|i| import(from, to, i, done, forms)).collect()),
        Object::Dictionary(d) => Object::Dictionary(import_dict(from, to, d, done, forms)),
        Object::Stream(stream) => {
            let mut copied = stream.clone();
            copied.dict = import_dict(from, to, &stream.dict, done, forms);
            Object::Stream(copied)
        }
        other => other.clone(),
    }
}

fn import_dict(from: &Document, to: &mut Document, d: &Dictionary, done: &mut HashMap<ObjectId, ObjectId>, forms: &mut Vec<ObjectId>) -> Dictionary {
    let mut out = Dictionary::new();
    for (key, value) in d.iter() {
        out.set(key.to_vec(), import(from, to, value, done, forms));
    }
    if out.get(b"Type").and_then(Object::as_name).is_ok_and(|t| t == b"ExtGState") {
        out.set(b"BM".to_vec(), Object::Name(b"Multiply".to_vec()));
    }
    out
}

fn inherited<'a>(doc: &'a Document, mut at: ObjectId, key: &[u8]) -> Option<&'a Object> {
    for _ in 0..32 {
        let page = doc.get_dictionary(at).ok()?;
        if let Ok(value) = page.get(key) { return Some(value); }
        at = page.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn lookup<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    Some(doc.dereference(dict.get(key).ok()?).ok()?.1)
}

/// The box a page shows, and the quarter turns it's shown through, as
/// `page_shapes` takes them: both inherited up the page tree.
fn placed(doc: &Document, page_id: ObjectId) -> ([f32; 4], i32) {
    let inherited = |key: &[u8]| doc.dereference(inherited(doc, page_id, key)?).ok().map(|(_, value)| value);
    let boxed = |key: &[u8]| {
        let numbers: Vec<f32> = inherited(key)?.as_array().ok()?.iter().filter_map(|n| n.as_float().ok().or_else(|| n.as_i64().ok().map(|i| i as f32))).collect();
        let [a, b, c, d] = numbers[..] else { return None };
        Some([a.min(c), b.min(d), a.max(c), b.max(d)])
    };
    let area = match (boxed(b"MediaBox"), boxed(b"CropBox")) {
        (Some(m), Some(c)) => [m[0].max(c[0]), m[1].max(c[1]), m[2].min(c[2]), m[3].min(c[3])],
        (m, c) => c.or(m).unwrap_or([0.0, 0.0, 612.0, 792.0]),
    };
    let turns = inherited(b"Rotate").and_then(|r| r.as_i64().ok()).map_or(0, |r| ((r / 90) % 4) as i32);
    (area, turns.rem_euclid(4))
}

/// A form's matrix: the page's own space moved so its visible corner is the
/// origin, turned by `/Rotate` -- which is where `page_shapes` puts it -- and
/// then raised `up`, to put its top where a taller sheet's is.
fn matrix_for(area: [f32; 4], turns: i32, up: f32) -> Vec<Object> {
    let (across, tall) = (area[2] - area[0], area[3] - area[1]);
    let (left, bottom) = (area[0], area[1]);
    // /Rotate turns the page clockwise to be shown, content and all: 90
    // takes (x, y) to (y, across - x).
    let m: [f32; 6] = match turns {
        1 => [0.0, -1.0, 1.0, 0.0, -bottom, across + left],
        2 => [-1.0, 0.0, 0.0, -1.0, across + left, tall + bottom],
        3 => [0.0, 1.0, -1.0, 0.0, tall + bottom, -left],
        _ => [1.0, 0.0, 0.0, 1.0, -left, -bottom],
    };
    [m[0], m[1], m[2], m[3], m[4], m[5] + up].iter().map(|&v| Object::Real(v)).collect()
}

/// Actual dictionary locations, so aliases can be added in place even when
/// 1,250 forms share one /Resources or /XObject dictionary.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Scope {
    Ref(ObjectId),
    Direct(ObjectId), // /Resources in the stream dictionary
}

impl Scope {
    fn of(doc: &Document, id: ObjectId, stream: &Stream) -> Option<Self> {
        match doc.dereference(stream.dict.get(b"Resources").ok()?).ok()? {
            (Some(id), Object::Dictionary(_)) => Some(Self::Ref(id)),
            (None, Object::Dictionary(_)) => Some(Self::Direct(id)),
            _ => None,
        }
    }

    fn get(self, doc: &Document) -> Option<&Dictionary> {
        match self {
            Self::Ref(id) => doc.get_dictionary(id).ok(),
            Self::Direct(id) => doc.get_object(id).ok()?.as_stream().ok()?.dict.get(b"Resources").ok()?.as_dict().ok(),
        }
    }

    fn get_mut(self, doc: &mut Document) -> Option<&mut Dictionary> {
        match self {
            Self::Ref(id) => doc.objects.get_mut(&id)?.as_dict_mut().ok(),
            Self::Direct(id) => doc.objects.get_mut(&id)?.as_stream_mut().ok()?.dict.get_mut(b"Resources").ok()?.as_dict_mut().ok(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum ResourceMap {
    Ref(ObjectId),
    Direct(Scope, &'static str),
}

impl ResourceMap {
    fn of(doc: &Document, scope: Scope, key: &'static str) -> Option<Self> {
        match scope.get(doc)?.get(key.as_bytes()) {
            Ok(entry) => match doc.dereference(entry).ok()? {
                (Some(id), Object::Dictionary(_)) => Some(Self::Ref(id)),
                (None, Object::Dictionary(_)) => Some(Self::Direct(scope, key)),
                _ => None,
            },
            Err(_) => Some(Self::Direct(scope, key)),
        }
    }

    fn get(self, doc: &Document) -> Option<&Dictionary> {
        match self {
            Self::Ref(id) => doc.get_dictionary(id).ok(),
            Self::Direct(scope, key) => scope.get(doc)?.get(key.as_bytes()).ok()?.as_dict().ok(),
        }
    }

    fn as_object(self, doc: &Document) -> Option<Object> {
        match self {
            Self::Ref(id) => Some(id.into()),
            _ => Some(self.get(doc)?.clone().into()),
        }
    }

    fn insert(self, doc: &mut Document, name: &str, id: ObjectId) {
        let dict = match self {
            Self::Ref(id) => doc.objects.get_mut(&id).unwrap().as_dict_mut().unwrap(),
            Self::Direct(scope, key) => {
                let resources = scope.get_mut(doc).unwrap();
                if !resources.has(key.as_bytes()) { resources.set(key, Dictionary::new()); }
                resources.get_mut(key.as_bytes()).unwrap().as_dict_mut().unwrap()
            }
        };
        dict.set(name, id);
    }
}

struct Recoloured {
    content: Vec<u8>,
    edits: Vec<(Range<usize>, Edit)>,
    own: Option<Scope>,
    group: bool,
    knockout: bool,
    side: usize,
}

#[derive(Default)]
struct DrawScopes {
    scopes: Vec<Scope>,
    callers: Vec<ObjectId>,
    // The wrapper has rectangular shape, even for transparent pixels. Keep
    // HEAD's image paints in knockout groups, including shared descendants.
    knockout: bool,
}

fn drawn_scopes(doc: &Document, plans: &HashMap<ObjectId, Recoloured>, sheets: Vec<ObjectId>) -> HashMap<ObjectId, DrawScopes> {
    let mut pending: Vec<_> = sheets.into_iter().map(|id| (id, None, false, None)).collect();
    let mut seen = HashSet::new();
    let mut draws: HashMap<_, DrawScopes> = HashMap::new();
    while let Some((id, inherited, knockout, caller)) = pending.pop() {
        let Some(plan) = plans.get(&id) else { continue };
        let scope = plan.own.or(inherited);
        let knockout = knockout || plan.knockout;
        let draw = draws.entry(id).or_default();
        if let Some(caller) = caller { draw.callers.push(caller); }
        if !seen.insert((id, scope, knockout)) { continue; }
        draw.knockout |= knockout;
        let Some(scope) = scope else { continue };
        if !knockout { draw.scopes.push(scope); }
        let Some(xobjects) = ResourceMap::of(doc, scope, "XObject").and_then(|r| r.get(doc)) else { continue };
        // Follow only Do edges, never resource membership. Explicitly scoped
        // siblings sharing a dictionary are each scanned just once.
        for (_, edit) in &plan.edits {
            if let Edit::Draw(name) = edit {
                if let Some(child) = xobjects.get(name).ok().and_then(|r| r.as_reference().ok()).filter(|id| plans.contains_key(id)) {
                    pending.push((child, Some(scope), knockout, Some(id)));
                }
            }
        }
    }
    draws
}

const UNIT_BOX: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn form_dict(bounds: [f32; 4], resources: Dictionary) -> Dictionary {
    dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "FormType" => 1,
        "BBox" => bounds.map(Object::Real).to_vec(), "Resources" => resources,
    }
}

#[derive(Default)]
struct ImagePaints {
    blends: Option<[ObjectId; 4]>,
    images: HashMap<(usize, ObjectId, Option<ResourceMap>), ObjectId>,
    aliases: HashMap<Vec<(ResourceMap, ObjectId)>, String>,
    draw_names: HashSet<Vec<u8>>,
    serial: usize,
}

impl ImagePaints {
    fn blends(&mut self, doc: &mut Document) -> [ObjectId; 4] {
        *self.blends.get_or_insert_with(|| ["Luminosity", "Screen", "Multiply", "Normal"].map(|mode| {
            doc.add_object(dictionary! { "Type" => "ExtGState", "BM" => mode })
        }))
    }

    /// Over white, Luminosity produces alpha * lum + (1 - alpha). Screen
    /// with the tint maps this to paper or ink, while Multiply at the call
    /// site leaves white neutral. Neither the samples nor their masks move.
    fn wrap(&mut self, doc: &mut Document, side: usize, mut resources: Dictionary, mut paint: Vec<u8>, gpu: bool) -> ObjectId {
        if resources.has(b"ColorSpace") {
            // Default colour spaces apply to the source paint, not our tint.
            let inner = doc.add_object(Stream::new(form_dict(UNIT_BOX, resources), paint));
            resources = dictionary! { "XObject" => dictionary! { "Paint" => inner } };
            paint = b"/Paint Do".to_vec();
        }
        let [lum, screen, ..] = self.blends(doc);
        resources.set("ExtGState", dictionary! { "KLum" => lum, "KScreen" => screen });
        let [r, g, b] = Tint::nth(side).colour;
        let mut content = b"1 1 1 rg 0 0 1 1 re f\n/KLum gs\n".to_vec();
        content.extend(paint);
        content.extend(format!("\n/KScreen gs {r} {g} {b} rg 0 0 1 1 re f\n").bytes());
        let mut dict = form_dict(UNIT_BOX, resources);
        dict.set("Group", dictionary! { "S" => "Transparency", "I" => true, "CS" => "DeviceRGB" });
        if gpu { dict.set("KPDFImageTint", [r, g, b].map(Object::Real).to_vec()); }
        doc.add_object(Stream::new(dict, content))
    }

    fn image(&mut self, doc: &mut Document, side: usize, id: ObjectId, spaces: Option<ResourceMap>) -> ObjectId {
        let key = (side, id, spaces);
        if let Some(&wrapper) = self.images.get(&key) { return wrapper; }
        let mut resources = dictionary! { "XObject" => dictionary! { "Paint" => id } };
        if let Some(spaces) = spaces.and_then(|s| s.as_object(doc)) { resources.set("ColorSpace", spaces); }
        let wrapper = self.wrap(doc, side, resources, b"/Paint Do".to_vec(), spaces.is_none());
        self.images.insert(key, wrapper);
        wrapper
    }

    fn alias(&mut self, doc: &mut Document, mut bindings: Vec<(ResourceMap, ObjectId)>) -> Option<String> {
        // Resource-less forms can run in multiple scopes. They must use one
        // operand spelling; each dictionary must agree on what it denotes.
        bindings.sort_unstable();
        bindings.dedup();
        if bindings.windows(2).any(|p| p[0].0 == p[1].0) { return None; }
        if let Some(name) = self.aliases.get(&bindings) { return Some(name.clone()); }
        let name = loop {
            let name = format!("KPDFPaint{}", self.serial);
            self.serial += 1;
            if !self.draw_names.contains(name.as_bytes())
                && !bindings.iter().any(|(map, _)| map.get(doc).is_some_and(|d| d.has(name.as_bytes()))) { break name; }
        };
        for &(map, id) in &bindings { map.insert(doc, &name, id); }
        self.aliases.insert(bindings, name.clone());
        Some(name)
    }

    fn state(&mut self, doc: &mut Document, scopes: &[Scope], mode: usize) -> Option<String> {
        let id = self.blends(doc)[mode];
        let bindings = scopes.iter().map(|&scope| Some((ResourceMap::of(doc, scope, "ExtGState")?, id)))
            .collect::<Option<Vec<_>>>()?;
        self.alias(doc, bindings)
    }

    fn draw(&mut self, doc: &mut Document, side: usize, scopes: &[Scope], name: Option<&[u8]>, bytes: &[u8]) -> Option<String> {
        if scopes.is_empty() { return None; }
        // Don't rewrite a shared, resource-less form if the same operand is
        // a stencil, a form, or unresolved in another drawing scope.
        let mut jobs = Vec::with_capacity(scopes.len());
        for &scope in scopes {
            let map = ResourceMap::of(doc, scope, "XObject")?;
            let spaces = ResourceMap::of(doc, scope, "ColorSpace").filter(|s| s.get(doc).is_some());
            let mut scoped = spaces.is_some();
            let id = if let Some(name) = name {
                let (id, image) = doc.dereference(map.get(doc)?.get(name).ok()?).ok()?;
                let image = image.as_stream().ok()?;
                if lookup(doc, &image.dict, b"Subtype")?.as_name().ok()? != b"Image"
                    || lookup(doc, &image.dict, b"ImageMask").and_then(|o| o.as_bool().ok()) == Some(true) { return None; }
                // Most images are independent of their drawing scope. Named
                // spaces and device-space overrides need the original map.
                scoped &= lookup(doc, &image.dict, b"ColorSpace").and_then(|o| o.as_name().ok())
                    .is_some_and(|n| !matches!(n, b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK"))
                    || spaces.and_then(|s| s.get(doc)).is_some_and(|d| {
                        [b"DefaultGray".as_slice(), b"DefaultRGB", b"DefaultCMYK"].into_iter().any(|key| d.has(key))
                    });
                Some(id?)
            } else { None };
            jobs.push((map, id, spaces.filter(|_| scoped)));
        }
        let mut inline = HashMap::new();
        let mut paints = Vec::with_capacity(jobs.len());
        for (map, id, spaces) in jobs {
            let wrapper = match id {
                Some(id) => self.image(doc, side, id, spaces),
                None => *inline.entry(spaces).or_insert_with(|| {
                    let mut resources = Dictionary::new();
                    if let Some(spaces) = spaces.and_then(|s| s.as_object(doc)) { resources.set("ColorSpace", spaces); }
                    self.wrap(doc, side, resources, bytes.to_vec(), false)
                }),
            };
            paints.push((map, wrapper));
        }
        let paint = self.alias(doc, paints)?;
        // Some producers omit /Type on graphics states. Override only BM at
        // the image call, leaving the caller's alpha, soft mask and other state.
        let state = self.state(doc, scopes, 2)?;
        Some(format!(" q /{state} gs /{paint} Do Q "))
    }
}

/// One of the two sets.
struct Source {
    doc: Document,
    ocg: ObjectId,
    /// Objects already brought across, so what its sheets share comes once.
    done: HashMap<ObjectId, ObjectId>,
}

/// Writes the overlay of `original` and `compared` to `out`: a page for each
/// of `rows`, each naming the page -- from 0 -- of either set drawn on it, or
/// none. Each page is as big as the larger of its two, the two laid top left
/// to top left.
pub fn write(original: &Path, compared: &Path, rows: &[[Option<usize>; 2]], out: &Path) -> Result<(), String> {
    write_aligned(original, compared, rows, &vec![None; rows.len()], out)
}

/// Writes exactly the placements shown in the comparison; neither source is changed.
pub fn write_aligned(original: &Path, compared: &Path, rows: &[[Option<usize>; 2]], alignments: &[Option<Alignment>], out: &Path) -> Result<(), String> {
    if alignments.len() != rows.len() || alignments.iter().flatten().any(|a| a.scale.iter().any(|v| !v.is_finite() || *v <= 0.0) || a.offset.iter().any(|v| !v.is_finite())) {
        return Err("Invalid comparison alignment".into());
    }
    if alignments.iter().flatten().any(|a| !a.rotation.is_finite()) {
        return Err("an alignment's angle is not a number".into());
    }
    let destination = crate::output_safety::inspect_destination(out, &[original, compared])?;
    let mut written = Document::with_version("1.7");
    let pages_id = written.new_object_id();
    let mut sources = Vec::new();
    for (path, which) in [(original, "Original"), (compared, "Compared")] {
        let doc = Document::load(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_name().map_or_else(|| path.display().to_string(), |f| f.to_string_lossy().into_owned());
        let ocg = written.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal(format!("{which}: {name}")) });
        sources.push(Source { doc, ocg, done: HashMap::new() });
    }

    let pages = [sources[0].doc.get_pages(), sources[1].doc.get_pages()];
    let blend = written.add_object(dictionary! { "Type" => "ExtGState", "BM" => "Multiply", "CA" => 1, "ca" => 1 });
    let mut forms_to_tint = Vec::new();
    let mut sheets = Vec::new();
    let mut page_calls = Vec::new();
    let mut kids: Vec<Object> = Vec::new();
    for (row, alignment) in rows.iter().zip(alignments) {
        let sizes: Vec<Option<[f32; 2]>> = (0..2).map(|side| row[side].and_then(|page| page_size(&sources[side].doc, page as u32 + 1).ok())).collect();
        let layout = overlay_layout([sizes[0].unwrap_or([0.0; 2]), sizes[1].unwrap_or([0.0; 2])], *alignment);
        let [width, height] = layout.size;
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        let (mut xobjects, mut properties, mut content) = (Dictionary::new(), Dictionary::new(), String::new());
        let mut calls = [None; 2];
        for side in 0..2 {
            let (Some(page), Some(size)) = (row[side], sizes[side]) else { continue };
            let source = &mut sources[side];
            let Some(&page_id) = pages[side].get(&(page as u32 + 1)) else { continue };
            let (area, turns) = placed(&source.doc, page_id);
            let mut brought = Vec::new();
            let resources = match inherited(&source.doc, page_id, b"Resources") {
                Some(r) => import(&source.doc, &mut written, r, &mut source.done, &mut brought),
                None => Object::Dictionary(Dictionary::new()),
            };
            forms_to_tint.extend(brought.into_iter().map(|id| (id, side, None)));
            let form = written.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "FormType" => 1,
                    "BBox" => area.iter().map(|&v| Object::Real(v)).collect::<Vec<_>>(),
                    "Matrix" => matrix_for(area, turns, 0.0),
                    "Resources" => resources,
                },
                Vec::new(),
            ));
            forms_to_tint.push((form, side, Some(page_id)));
            sheets.push(form);
            calls[side] = Some(form);
            let (name, oc) = (format!("Fm{side}"), format!("OC{side}"));
            xobjects.set(name.as_bytes().to_vec(), Object::Reference(form));
            properties.set(oc.as_bytes().to_vec(), Object::Reference(source.ocg));
            // The layout runs top-down; the page, and the sheet's form, bottom-up.
            // An upright sheet is written exactly as it was before sheets could turn.
            let placement = if side == 0 || layout.rotation == 0.0 {
                let [sx, sy] = layout.scales[side];
                let [x, top] = layout.origins[side];
                let y = height - top - size[1] * sy;
                format!("{sx} 0 0 {sy} {x} {y}")
            } else {
                let [a, b, c, d, e, f] = layout.matrix(side, size);
                format!("{a} {} {} {d} {} {}", -b, -c, c * size[1] + e, height - d * size[1] - f)
            };
            content += &format!("/OC /{oc} BDC q {placement} cm /GSm gs /{name} Do Q EMC\n");
        }
        let contents = written.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
        page_calls.push((contents, calls));
        kids.push(Object::Reference(written.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![Object::Real(0.0), Object::Real(0.0), Object::Real(width), Object::Real(height)],
            "Resources" => dictionary! {
                "XObject" => xobjects,
                "Properties" => properties,
                "ExtGState" => dictionary! { "GSm" => Object::Reference(blend) },
            },
            "Contents" => Object::Reference(contents),
        })));
    }
    if kids.is_empty() {
        return Err("there are no sheets to lay over each other".into());
    }
    let normal = retint_forms(&mut written, &sources, forms_to_tint, sheets);
    for (id, calls) in page_calls {
        if !calls.iter().flatten().any(|form| normal.contains(form)) { continue; }
        let stream = written.objects.get_mut(&id).unwrap().as_stream_mut().unwrap();
        let mut content = String::from_utf8(std::mem::take(&mut stream.content)).unwrap();
        for (side, form) in calls.into_iter().enumerate() {
            if form.is_some_and(|id| normal.contains(&id)) {
                content = content.replace(&format!("/GSm gs /Fm{side}"), &format!("/Fm{side}"));
            }
        }
        stream.set_content(content.into_bytes());
    }

    let count = kids.len() as i64;
    written.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }));
    let groups: Vec<Object> = sources.iter().map(|s| Object::Reference(s.ocg)).collect();
    let catalog = written.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => Object::Reference(pages_id),
        "OCProperties" => dictionary! {
            "OCGs" => groups.clone(),
            "D" => dictionary! { "Order" => groups.clone(), "ON" => groups.clone() },
        },
        MARKER => dictionary! { "Layers" => groups },
    });
    written.trailer.set("Root", Object::Reference(catalog));
    deflate_streams(&mut written);
    let mut bytes = Vec::new();
    written.save_to(&mut bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    destination.commit(&bytes, || Ok(()))
}

/// Inflates and scans the imported forms and sheet contents in parallel.
/// Collect the drawing scopes before publishing edits and shared wrappers.
fn retint_forms(out: &mut Document, sources: &[Source], jobs: Vec<(ObjectId, usize, Option<ObjectId>)>, sheets: Vec<ObjectId>) -> HashSet<ObjectId> {
    let ids: Vec<_> = jobs.iter().map(|&(id, _, _)| id).collect();
    let mut plans: HashMap<_, _> = in_parallel(jobs, |(id, side, page_id)| {
        let stream = out.get_object(id).ok()?.as_stream().ok()?;
        let source = &sources[side].doc;
        let (content, knockout) = if let Some(page_id) = page_id {
            let page = source.get_dictionary(page_id).ok()?;
            (source.get_page_content(page_id), is_knockout(source, page))
        } else {
            (stream.decompressed_content().ok()?, is_knockout(out, &stream.dict))
        };
        let own = Scope::of(out, id, stream);
        let spaces = own.and_then(|scope| lookup(out, scope.get(out)?, b"ColorSpace"))
            .and_then(|o| o.as_dict().ok());
        let edits = recolour(&content, Tint::nth(side).colour, |name| {
            // A known named space lets scanning continue after the image;
            // those inline bytes are still never moved based on the alias.
            components(lookup(out, spaces?, name)?.as_name().ok()?)
        });
        Some((id, Recoloured { content, edits, own, group: stream.dict.has(b"Group"), knockout, side }))
    }).into_iter().flatten().collect();
    let draws = drawn_scopes(out, &plans, sheets);
    let draw_names = plans.values().flat_map(|p| p.edits.iter()).filter_map(|(_, edit)| match edit {
        Edit::Draw(name) => Some(name.clone()),
        _ => None,
    }).collect();
    let mut images = ImagePaints { draw_names, ..ImagePaints::default() };
    let mut changed = Vec::new();
    for id in &ids {
        let Some(draw) = draws.get(id).filter(|d| !d.knockout) else { continue };
        let Some(plan) = plans.get_mut(id) else { continue };
        let mut wrapped = false;
        for (span, edit) in &mut plan.edits {
            let replacement = match edit {
                Edit::Draw(name) => images.draw(out, plan.side, &draw.scopes, Some(name), &[]),
                Edit::Inline => images.draw(out, plan.side, &draw.scopes, None, &plan.content[span.clone()]),
                _ => None,
            };
            if let Some(bytes) = replacement {
                *edit = Edit::Text(bytes);
                wrapped = true;
            }
        }
        if wrapped { changed.push(*id); }
    }
    // PDFium applies Multiply again at the boundary of a plain form that
    // contains a transparency group. Move it from those form calls to the
    // paints inside instead. Do not change vector-only call paths.
    let mut affected = HashSet::new();
    while let Some(id) = changed.pop() {
        if affected.insert(id) { changed.extend(&draws[&id].callers); }
    }
    let normal: HashSet<_> = affected.into_iter().filter(|id| !plans[id].group).collect();
    let mut jobs = Vec::new();
    for id in ids {
        let Some(mut plan) = plans.remove(&id) else { continue };
        let scopes = draws.get(&id).map_or(&[][..], |d| d.scopes.as_slice());
        let multiply = normal.contains(&id).then(|| images.state(out, scopes, 2)).flatten();
        if !normal.is_empty() && !scopes.is_empty() {
            for (_, edit) in &mut plan.edits {
                let Edit::Draw(name) = edit else { continue };
                if scopes.iter().all(|&scope| {
                    ResourceMap::of(out, scope, "XObject").and_then(|map| map.get(out)?.get(name).ok()?.as_reference().ok())
                        .is_some_and(|child| normal.contains(&child))
                }) {
                    if let Some(state) = images.state(out, scopes, 3) { *edit = Edit::FormState(state); }
                }
            }
        }
        jobs.push((id, plan, multiply));
    }
    for (id, content) in in_parallel(jobs, |(id, plan, multiply)| {
        let mut content = Vec::with_capacity(plan.content.len());
        if let Some(name) = multiply { content.extend(format!("/{name} gs\n").bytes()); }
        apply_edits(plan, &mut content);
        (id, content)
    }) {
        if let Some(Object::Stream(stream)) = out.objects.get_mut(&id) {
            stream.dict.remove(b"Filter");
            stream.dict.remove(b"DecodeParms");
            stream.set_content(content);
        }
    }
    normal
}

fn is_knockout(doc: &Document, dict: &Dictionary) -> bool {
    lookup(doc, dict, b"Group").and_then(|group| lookup(doc, group.as_dict().ok()?, b"K"))
        .and_then(|k| k.as_bool().ok()) == Some(true)
}

fn apply_edits(plan: Recoloured, out: &mut Vec<u8>) {
    let mut from = 0;
    for (span, edit) in plan.edits {
        match edit {
            Edit::Text(bytes) => {
                out.extend_from_slice(&plan.content[from..span.start]);
                out.extend_from_slice(bytes.as_bytes());
            }
            Edit::FormState(state) => {
                out.extend_from_slice(&plan.content[from..span.start]);
                out.extend(format!(" q /{state} gs ").bytes());
                out.extend_from_slice(&plan.content[span.clone()]);
                out.extend(b" Q ");
            }
            _ => continue,
        }
        from = span.end;
    }
    out.extend_from_slice(&plan.content[from..]);
}

/// Deflates unfiltered streams across the threads, including image samples.
/// Streams with an existing filter keep it and their original bytes.
fn deflate_streams(out: &mut Document) {
    let mut jobs: Vec<(ObjectId, Vec<u8>)> = Vec::new();
    for (id, object) in out.objects.iter_mut() {
        if let Object::Stream(stream) = object {
            if stream.dict.get(b"Filter").is_err() && stream.content.len() > 512 {
                jobs.push((*id, std::mem::take(&mut stream.content)));
            }
        }
    }
    for (id, content, deflated) in in_parallel(jobs, |(id, content)| {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
        match encoder.write_all(&content).and_then(|_| encoder.finish()) {
            Ok(squeezed) if squeezed.len() < content.len() => (id, squeezed, true),
            _ => (id, content, false),
        }
    }) {
        if let Some(Object::Stream(stream)) = out.objects.get_mut(&id) {
            stream.set_content(content);
            if deflated {
                stream.dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
            }
        }
    }
}

/// `work` over `items` on every thread the machine has, each taking the next
/// one free rather than a fixed share -- a few sheets of a set are many
/// times the rest -- and the results in the order of `items`.
fn in_parallel<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    let count = items.len();
    let slots: Vec<Mutex<Option<T>>> = items.into_iter().map(|item| Mutex::new(Some(item))).collect();
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(count.max(1));
    let mut got: Vec<(usize, R)> = Vec::with_capacity(count);
    std::thread::scope(|scope| {
        let running: Vec<_> = (0..threads)
            .map(|_| {
                let (slots, next, work) = (&slots, &next, &work);
                scope.spawn(move || {
                    let mut mine = Vec::new();
                    loop {
                        let n = next.fetch_add(1, Ordering::Relaxed);
                        if n >= count {
                            break;
                        }
                        let Some(item) = slots[n].lock().ok().and_then(|mut slot| slot.take()) else { continue };
                        mine.push((n, work(item)));
                    }
                    mine
                })
            })
            .collect();
        for thread in running {
            got.extend(thread.join().unwrap_or_default());
        }
    });
    got.sort_by_key(|(n, _)| *n);
    got.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centred_alignment_keeps_both_sheets_inside_the_output() {
        let sizes = [[100.0, 200.0], [200.0, 400.0]];
        let aligned = overlay_layout(sizes, Some(Alignment { scale: [0.5; 2], offset: [-0.25, 0.1], rotation: 0.0 }));
        assert_eq!(aligned.size, [125.0, 220.0]);
        assert_eq!(aligned.origins, [[25.0, 0.0], [0.0, 20.0]]);
        assert_eq!(aligned.scales, [[1.0; 2], [0.5; 2]]);
        let plain = overlay_layout(sizes, None);
        assert_eq!(plain.size, [200.0, 400.0]);
        assert_eq!(plain.origins, [[0.0; 2]; 2]);
        let alone = overlay_layout([[0.0; 2], sizes[1]], Some(Alignment { scale: [0.5; 2], offset: [-0.25, 0.1], rotation: 0.0 }));
        assert_eq!(alone.size, sizes[1], "a missing partner must not shrink or move a sheet");
    }

    #[test]
    fn a_turned_sheet_keeps_its_centre_and_the_output_holds_its_corners() {
        let sizes = [[100.0, 100.0], [200.0, 100.0]];
        let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3;
        let at = |m: [f32; 6], [x, y]: [f32; 2]| [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
        let quarter = overlay_layout(sizes, Some(Alignment { rotation: 90.0, ..Alignment::default() }));
        assert!(close(quarter.size, [100.0, 200.0]), "{:?}", quarter.size);
        let m = quarter.matrix(1, sizes[1]);
        assert!(close(at(m, [100.0, 50.0]), [50.0, 100.0]), "the centre stays on the original's");
        assert!(close(at(m, [0.0, 0.0]), [100.0, 0.0]), "clockwise: the top-left corner goes to the top right");
        assert!(close(at(quarter.matrix(0, sizes[0]), [0.0, 0.0]), [0.0, 50.0]), "the original makes room above");
        let slanted = overlay_layout(sizes, Some(Alignment { scale: [0.5, 2.0], offset: [0.3, -0.1], rotation: -30.0 }));
        let m = slanted.matrix(1, sizes[1]);
        for corner in [[0.0, 0.0], [200.0, 0.0], [200.0, 100.0], [0.0, 100.0]] {
            let [x, y] = at(m, corner);
            assert!(x > -1e-3 && y > -1e-3 && x < slanted.size[0] + 1e-3 && y < slanted.size[1] + 1e-3, "{corner:?} -> {x}, {y}");
        }
        let whole = overlay_layout(sizes, Some(Alignment { rotation: 360.0, ..Alignment::default() }));
        assert_eq!(whole.matrix(1, sizes[1]), overlay_layout(sizes, Some(Alignment::default())).matrix(1, sizes[1]));
    }

    #[test]
    fn document_offsets_follow_the_reference_paper_size() {
        let alignment = Some(Alignment { scale: [0.75; 2], offset: [0.1, -0.2], rotation: 0.0 });
        let sizes = [[100.0, 200.0], [120.0, 240.0]];
        let first = overlay_layout(sizes, alignment);
        let double = overlay_layout(sizes.map(|s| s.map(|v| v * 2.0)), alignment);
        assert_eq!(double.size, first.size.map(|v| v * 2.0));
        assert_eq!(double.origins, first.origins.map(|s| s.map(|v| v * 2.0)));
    }

    #[test]
    fn flate_inline_samples_are_kept_byte_for_byte_and_unknown_filters_are_not_split() {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        encoder.write_all(b" EI 0 g ").unwrap();
        let mut content = b"BI /W 8 /H 1 /CS /G /BPC 8 /F /F#6c ID\n".to_vec();
        content.extend(encoder.finish().unwrap());
        content.extend(b"\nEI");
        let end = content.len();
        content.extend_from_slice(b" 0 g");
        let edits = recolour(&content, Tint::nth(0).colour, |_| None);
        assert!(matches!(&edits[..], [(image, Edit::Inline), (_, Edit::Text(_))] if image == &(0..end)));
        let unverified = b"BI /W 1 /H 1 /CS /G /BPC 8 /F /AHx ID 80> EI 0 g".to_vec();
        let edits = recolour(&unverified, Tint::nth(0).colour, |_| None);
        assert!(matches!(&edits[..], [(span, Edit::Text(_))] if span == &(unverified.len()..unverified.len())));
        let mut out = Vec::new();
        apply_edits(Recoloured { content: unverified.clone(), edits, own: None, group: false, knockout: false, side: 0 }, &mut out);
        assert_eq!(&out[..unverified.len()], unverified.as_slice());
        assert_eq!(&out[unverified.len()..], b" 0.8500 0.1500 0.1500 rg");
    }

    #[test]
    fn a_colour_is_tinted_as_much_as_it_is_dark_and_follows_the_one_it_replaces() {
        let red = Tint::nth(0).colour;
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        assert!(close(tinted([0.0; 3], red), red), "black takes the tint whole");
        assert_eq!(tinted([1.0; 3], red), [1.0; 3], "white stays paper");
        let content = b"0 0 0 RG 1 w 0.5 g".to_vec();
        let edits = recolour(&content, [0.0, 0.0, 1.0], |_| None);
        let mut out = Vec::new();
        apply_edits(Recoloured { content, edits, own: None, group: false, knockout: false, side: 0 }, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("0 0 0 RG 0.0000 0.0000 1.0000 RG 1 w 0.5 g"), "{out}");
        assert!(out.ends_with(" rg"), "the fill tinted as well: {out}");
    }
}

#[cfg(test)]
mod written {
    use super::*;

    fn single_page(doc: &mut Document, resources: impl Into<Object>, content: Vec<u8>) {
        let pages = doc.new_object_id();
        let contents = doc.add_object(Stream::new(Dictionary::new(), content));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => contents, "Resources" => resources.into(),
            "MediaBox" => vec![0.into(), 0.into(), 64.into(), 16.into()],
        });
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into());
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
    }

    fn object_in<'a>(doc: &'a Document, owner: &'a Dictionary, name: &[u8]) -> &'a Stream {
        let resources = lookup(doc, owner, b"Resources").unwrap().as_dict().unwrap();
        let xobjects = lookup(doc, resources, b"XObject").unwrap().as_dict().unwrap();
        lookup(doc, xobjects, name).unwrap().as_stream().unwrap()
    }

    fn sheet(doc: &Document) -> &Stream {
        object_in(doc, doc.get_dictionary(doc.get_pages()[&1]).unwrap(), b"Fm0")
    }

    fn exported(doc: &mut Document, dir: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
        let input = dir.path().join("input.pdf");
        let output = dir.path().join("compare.pdf");
        doc.save(&input).unwrap();
        write(&input, &input, &[[Some(0), None]], &output).unwrap();
        (input, output)
    }

    fn pixels(path: &Path) -> Vec<u8> {
        let pdfium = crate::worker::bind().unwrap();
        let doc = pdfium.load_pdf_from_file(path, None).unwrap();
        let page = doc.pages().get(0).unwrap();
        let config = pdfium_render::prelude::PdfRenderConfig::new().set_fixed_size(page.width().value as i32, page.height().value as i32);
        let bitmap = page.render_with_config(&config).unwrap();
        bitmap.as_rgba_bytes()
    }

    #[test]
    fn shared_resource_scopes_stay_small_with_1250_drawn_sibling_forms() {
        for explicit in [false, true] {
            let mut doc = Document::with_version("1.7");
            let resources = doc.new_object_id();
            let image_dict = dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 1024, "Height" => 1,
                "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            };
            let image = doc.add_object(Stream::new(image_dict.clone(), vec![0; 1024]));
            let unused = doc.add_object(Stream::new(image_dict, vec![255; 1024]));
            let mut xobjects = dictionary! { "Im" => image, "Unused" => unused };
            let mut content = String::new();
            for n in 0..1250 {
                let mut dict = form_dict(UNIT_BOX, Dictionary::new());
                if explicit { dict.set("Resources", resources); } else { dict.remove(b"Resources"); }
                let form = doc.add_object(Stream::new(dict, b"/Im Do".to_vec()));
                let name = format!("F{n}");
                xobjects.set(name.as_str(), form);
                if n == 1 { content += "1 0 0 1 32 0 cm\n"; }
                content += &format!("/{name} Do\n");
            }
            doc.objects.insert(resources, dictionary! { "XObject" => xobjects }.into());
            single_page(&mut doc, Object::Reference(resources), content.into_bytes());
            let dir = tempfile::tempdir().unwrap();
            let (input, output) = exported(&mut doc, &dir);
            let input_bytes = input.metadata().unwrap().len();
            let output_bytes = output.metadata().unwrap().len();
            // Each sibling gets a few extra operators, not a copy of the dictionary.
            assert!(output_bytes < input_bytes * 4 / 3, "explicit={explicit}: {input_bytes} grew to {output_bytes}");
            let saved = Document::load(&output).unwrap();
            let wrappers: Vec<_> = saved.objects.values().filter_map(|o| o.as_stream().ok())
                .filter(|s| s.dict.has(b"KPDFImageTint")).collect();
            assert_eq!(wrappers.len(), 1, "only the drawn image gets a wrapper, shared by all forms");
            let original = object_in(&saved, &wrappers[0].dict, b"Paint");
            assert_eq!(original.get_plain_content().unwrap(), [0; 1024]);
            assert_eq!(original.dict.get(b"Filter").unwrap().as_name().unwrap(), b"FlateDecode");
            let gpu = gpu_lines::page_shapes(&saved, 1, 0.05, 1.0).unwrap();
            assert!(gpu.not_drawn.is_empty(), "explicit={explicit}: {:?}", gpu.not_drawn);
            assert_eq!(gpu.layers.as_slice(), &compare_layers(&saved).unwrap()[..1]);
            let rgba = pixels(&output);
            let at = (15 * 64) * 4;
            assert!(rgba[at] > rgba[at + 1], "explicit={explicit}: no raster tint at first pixel: {:?}", &rgba[at..at + 4]);
        }
    }

    #[test]
    fn named_inline_colour_space_keeps_ei_inside_its_samples() {
        let mut doc = Document::with_version("1.7");
        let inline = b"q 16 0 0 16 0 0 cm BI /W 5 /H 1 /CS /Alias /BPC 8 ID  EI x\nEI Q\n";
        let mut content = inline.to_vec();
        content.extend(b"0 g 16 0 16 16 re f");
        single_page(&mut doc, dictionary! { "ColorSpace" => dictionary! { "Alias" => "DeviceGray" } }, content);
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = exported(&mut doc, &dir);
        let saved = Document::load(&output).unwrap();
        assert!(sheet(&saved).get_plain_content().unwrap().starts_with(inline));
        let before = pixels(&input);
        let after = pixels(&output);
        let row = (8 * 64) * 4;
        assert!(before[row..row + 16 * 4].chunks_exact(4).any(|rgba| rgba[0] < 200));
        assert_eq!(&after[row..row + 16 * 4], &before[row..row + 16 * 4]);
        assert!(after[row + 20 * 4] > after[row + 20 * 4 + 1], "keep recolouring after the verified inline image");
    }

    #[test]
    fn vectors_after_an_ascii_hex_inline_image_are_tinted_as_on_head() {
        let mut doc = Document::with_version("1.7");
        let content = b"0 g 0 0 16 16 re f q 16 0 0 16 16 0 cm BI /W 1 /H 1 /CS /G /BPC 8 /F /AHx ID 80> EI Q 0 g 48 0 16 16 re f";
        single_page(&mut doc, Dictionary::new(), content.to_vec());
        let page = doc.get_pages()[&1];
        doc.get_dictionary_mut(page).unwrap().set("MediaBox", vec![Object::Integer(0), 0.into(), 128.into(), 16.into()]);
        let dir = tempfile::tempdir().unwrap();
        let (_, output) = exported(&mut doc, &dir);
        let rgba = pixels(&output);
        for (x, expected) in [(8, [217, 38, 38]), (24, [128; 3]), (56, [217, 38, 38])] {
            let at = (8 * 128 + x) * 4;
            assert_eq!(&rgba[at..at + 3], &expected, "pixel at x={x}");
        }
    }

    #[test]
    fn vector_only_export_keeps_heads_form_and_graphics_state_rewrites() {
        let mut doc = Document::with_version("1.7");
        let mut nested = form_dict(UNIT_BOX, Dictionary::new());
        nested.remove(b"Resources");
        let child = doc.add_object(Stream::new(nested, b"0 g 0 0 1 1 re f".to_vec()));
        single_page(&mut doc, dictionary! {
            "XObject" => dictionary! { "Child" => child },
            "ExtGState" => dictionary! { "Half" => dictionary! { "Type" => "ExtGState", "BM" => "Normal", "ca" => 0.5_f32 } },
        }, b"/Half gs 0 G 0 0 m 1 1 l S /Child Do".to_vec());
        let dir = tempfile::tempdir().unwrap();
        let (_, output) = exported(&mut doc, &dir);
        let saved = Document::load(&output).unwrap();
        let page_id = saved.get_pages()[&1];
        let page_content = saved.get_object(saved.get_page_contents(page_id)[0]).unwrap().as_stream().unwrap();
        assert_eq!(page_content.content, b"/OC /OC0 BDC q 1 0 0 1 -0 0 cm /GSm gs /Fm0 Do Q EMC\n");
        let outer = sheet(&saved);
        assert_eq!(outer.content, b"/Half gs 0 G 0.8500 0.1500 0.1500 RG 0 0 m 1 1 l S /Child Do\n");
        let child = object_in(&saved, &outer.dict, b"Child");
        assert_eq!(child.content, b"0 g 0.8500 0.1500 0.1500 rg 0 0 1 1 re f");
        assert!(!child.dict.has(b"Resources"));
        let states = outer.dict.get(b"Resources").unwrap().as_dict().unwrap().get(b"ExtGState").unwrap().as_dict().unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(states.get(b"Half").unwrap().as_dict().unwrap(), &dictionary! { "Type" => "ExtGState", "BM" => "Multiply", "ca" => 0.5_f32 });
    }

    #[test]
    fn tiling_pattern_stays_on_the_gpu() {
        let mut doc = Document::with_version("1.7");
        let cell = doc.add_object(Stream::new(dictionary! {
            "Type" => "Pattern", "PatternType" => 1, "PaintType" => 1, "TilingType" => 1,
            "BBox" => vec![0.into(), 0.into(), 4.into(), 4.into()], "XStep" => 4, "YStep" => 4,
            "Resources" => Dictionary::new(),
        }, b"0.5 g 0 0 3 3 re f".to_vec()));
        single_page(&mut doc, dictionary! { "Pattern" => dictionary! { "P" => cell } }, b"/Pattern cs /P scn 0 0 16 16 re f".to_vec());
        let dir = tempfile::tempdir().unwrap();
        let (_, output) = exported(&mut doc, &dir);
        let saved = Document::load(&output).unwrap();
        let shapes = gpu_lines::page_shapes(&saved, 1, 0.05, 1.0).unwrap();
        assert!(shapes.not_drawn.is_empty(), "{:?}", shapes.not_drawn);
        assert!(shapes.runs.iter().any(|run| run.layer == 1 && run.len > 0));
    }

    #[test]
    fn white_images_still_knock_out_their_backdrop_inside_a_knockout_group() {
        let mut doc = Document::with_version("1.7");
        let white = doc.add_object(Stream::new(dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        }, vec![255]));
        let mut group = form_dict(UNIT_BOX, dictionary! { "XObject" => dictionary! { "Im" => white } });
        group.set("Group", dictionary! { "S" => "Transparency", "I" => true, "K" => true, "CS" => "DeviceRGB" });
        let group = doc.add_object(Stream::new(group, b"0 g 0 0 1 1 re f /Im Do".to_vec()));
        single_page(&mut doc, dictionary! { "XObject" => dictionary! { "Group" => group } }, b"16 0 0 16 0 0 cm /Group Do".to_vec());
        let dir = tempfile::tempdir().unwrap();
        let (_, output) = exported(&mut doc, &dir);
        let at = (8 * 64 + 8) * 4;
        assert_eq!(&pixels(&output)[at..at + 3], &[255; 3]);
        let saved = Document::load(&output).unwrap();
        let group = object_in(&saved, &sheet(&saved).dict, b"Group");
        assert_eq!(object_in(&saved, &group.dict, b"Im").dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Image");
    }

    #[test]
    fn pdfium_tints_image_samples_and_preserves_coverage() {
        use pdfium_render::prelude::PdfRenderConfig;

        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("raster.pdf");
        let output = dir.path().join("comparison.pdf");
        let mut doc = Document::with_version("1.7");
        let image = |space: Object, width: i32| dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => width, "Height" => 1,
            "ColorSpace" => space, "BitsPerComponent" => 8,
        };
        let rgb = doc.add_object(Stream::new(image("DeviceRGB".into(), 1), vec![255, 0, 0]));
        let cmyk = doc.add_object(Stream::new(image("DeviceCMYK".into(), 1), vec![128, 40, 10, 140]));
        let indexed = Object::Array(vec!["Indexed".into(), "DeviceRGB".into(), 1.into(), Object::string_literal(vec![0, 0, 255, 0, 0, 0])]);
        let mut keyed = image(indexed, 2);
        keyed.set("Mask", vec![Object::Integer(1), Object::Integer(1)]);
        let keyed = doc.add_object(Stream::new(keyed, vec![0, 1]));
        let stencil = doc.add_object(Stream::new(dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 1,
            "ImageMask" => true, "BitsPerComponent" => 1,
        }, vec![0b0100_0000]));
        let shading = doc.add_object(dictionary! {
            "ShadingType" => 2, "ColorSpace" => "DeviceRGB", "Coords" => vec![0.into(), 0.into(), 1.into(), 0.into()],
            "Function" => dictionary! {
                "FunctionType" => 2, "Domain" => vec![0.into(), 1.into()], "N" => 1,
                "C0" => vec![0.into(), 0.into(), 0.into()], "C1" => vec![0.into(), 1.into(), 0.into()],
            },
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Extend" => vec![Object::Boolean(false); 2],
        });
        let pattern = doc.add_object(Stream::new(form_dict([0.0, 0.0, 16.0, 16.0], dictionary! {
            "Pattern" => dictionary! { "P" => dictionary! {
                "Type" => "Pattern", "PatternType" => 2, "Shading" => shading,
                "Matrix" => vec![16.into(), 0.into(), 0.into(), 16.into(), 0.into(), 0.into()],
            } },
        }), b"/Pattern cs /P scn 0 0 8 16 re f".to_vec()));
        let mut content = b"q 16 0 0 16 0 0 cm /Half gs /RGB Do Q\n\
            q 16 0 0 16 16 0 cm /CMYK Do Q\n\
            q 16 0 0 16 32 0 cm /Keyed Do Q\n\
            q 0 g 16 0 0 16 48 0 cm /Stencil Do Q\n\
            q 16 0 0 16 64 0 cm 0 0 0.5 1 re W n /Sh#61de sh Q\n\
            q 1 0 0 1 80 0 cm /PatternForm Do Q\n\
            q 16 0 0 16 96 0 cm BI /W 1 /H 1 /CS /G /BPC 8 ID\n".to_vec();
        content.extend_from_slice(b"\x80\nEI Q\n");
        let contents = doc.add_object(Stream::new(Dictionary::new(), content));
        // Inherited resources are valid and must survive conversion to forms.
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => contents });
        let rgb_only = doc.add_object(Stream::new(Dictionary::new(), b"16 0 0 16 0 0 cm /RGB Do".to_vec()));
        let second = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => rgb_only,
            "Resources" => dictionary! { "XObject" => dictionary! { "RGB" => rgb } },
        });
        doc.objects.insert(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into(), second.into()], "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 112.into(), 16.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "RGB" => rgb, "CMYK" => cmyk, "Keyed" => keyed, "Stencil" => stencil, "PatternForm" => pattern },
                "ExtGState" => dictionary! { "Half" => dictionary! { "BM" => "Normal", "ca" => 0.5_f32 } },
                "Shading" => dictionary! { "Shade" => shading },
            },
        }.into());
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
        doc.save(&input).unwrap();
        write(&input, &input, &[[Some(0), None], [Some(1); 2]], &output).unwrap();
        let comparison = Document::load(&output).unwrap();
        let gpu = gpu_lines::page_shapes(&comparison, 2, 0.05, 1.0).unwrap();
        assert!(gpu.not_drawn.is_empty(), "the GPU can still fade ordinary image layers: {:?}", gpu.not_drawn);
        assert_eq!(gpu.layers.as_slice(), &compare_layers(&comparison).unwrap());
        let pdfium = crate::worker::bind().unwrap();
        let render = |path: &Path, index| {
            let doc = pdfium.load_pdf_from_file(path, None).unwrap();
            let page = doc.pages().get(index).unwrap();
            let bitmap = page.render_with_config(&PdfRenderConfig::new().set_fixed_size(112, 16)).unwrap();
            bitmap.as_rgba_bytes()
        };
        let source = render(&input, 0);
        let overlay = render(&output, 0);
        for x in [4, 20, 36, 44, 52, 60, 68, 76, 84, 92, 100] {
            let at = (8 * 112 + x) * 4;
            let rgb = [0, 1, 2].map(|c| f32::from(source[at + c]) / 255.0);
            assert_eq!(rgb == [1.0; 3], matches!(x, 44 | 60 | 76 | 92), "source coverage at x={x}");
            // Shading and shading patterns are deliberately not recoloured here.
            if matches!(x, 68 | 76 | 84 | 92) { continue; }
            let expected = tinted(rgb, Tint::nth(0).colour).map(|c| (255.0 * c).round() as u8);
            let actual = &overlay[at..at + 3];
            assert!(actual.iter().zip(expected).all(|(&a, e)| a.abs_diff(e) <= 4), "x={x}, source={rgb:?}: {actual:?} != {expected:?}");
        }
        let overlap = render(&output, 1);
        let layers = [0, 1].map(|side| tinted([1.0, 0.0, 0.0], Tint::nth(side).colour));
        let expected = [0, 1, 2].map(|c| (255.0 * layers[0][c] * layers[1][c]).round() as u8);
        let actual = &overlap[(8 * 112 + 4) * 4..][..3];
        assert!(actual.iter().zip(expected).all(|(&a, e)| a.abs_diff(e) <= 4), "overlap: {actual:?} != {expected:?}");
    }

    #[test]
    fn aligned_export_matches_preview_geometry_for_a_rotated_cropped_sheet() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        let out = dir.path().join("aligned.pdf");
        let mut source = Document::with_version("1.7");
        let pages = source.new_object_id();
        let content = source.add_object(Stream::new(Dictionary::new(), b"0 0 0 RG 2 w 50 50 m 100 80 l S".to_vec()));
        let page = source.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![10.into(), 20.into(), 210.into(), 120.into()],
            "CropBox" => vec![30.into(), 30.into(), 190.into(), 110.into()],
            "Rotate" => 90, "Resources" => Dictionary::new(), "Contents" => content,
        });
        source.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
        let root = source.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        source.trailer.set("Root", root);
        source.save(&a).unwrap();
        std::fs::copy(&a, &b).unwrap();
        let size = page_size(&source, 1).unwrap();
        let alignment = Alignment { scale: [1.5, 0.75], offset: [-0.7, 0.8], rotation: 25.0 };
        let layout = overlay_layout([size; 2], Some(alignment));
        write_aligned(&a, &b, &[[Some(0), Some(0)]], &[Some(alignment)], &out).unwrap();
        let written = Document::load(&out).unwrap();
        assert_eq!(page_size(&written, 1).unwrap(), layout.size);
        let raw = gpu_lines::page_shapes(&source, 1, 0.05, 1.0).unwrap();
        let exported = gpu_lines::page_shapes(&written, 1, 0.05, 1.0).unwrap();
        for side in 0..2 {
            let primitives: Vec<_> = exported.runs.iter().filter(|r| r.layer == side as u16 + 1)
                .flat_map(|r| &exported.primitives[r.start..r.start + r.len]).collect();
            assert_eq!(primitives.len(), raw.primitives.len());
            for (actual, original) in primitives.iter().zip(&raw.primitives) {
                for (actual, point) in actual.points.iter().zip(original.points) {
                    let m = layout.matrix(side, size);
                    let down = size[1] - point[1];
                    let expected = [m[0] * point[0] + m[2] * down + m[4], layout.size[1] - (m[1] * point[0] + m[3] * down + m[5])];
                    assert!((actual[0] - expected[0]).abs() < 0.01 && (actual[1] - expected[1]).abs() < 0.01,
                        "side {side}: {actual:?} != {expected:?}");
                }
            }
        }
        assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), "the source PDFs are unchanged");
        assert!(write_aligned(&a, &b, &[[Some(0), Some(0)]], &[], &out).is_err());
        assert!(write_aligned(&a, &b, &[[Some(0), Some(0)]], &[Some(Alignment { scale: [f32::NAN; 2], offset: [0.0; 2], rotation: 0.0 })], &out).is_err());
        assert!(write_aligned(&a, &b, &[[Some(0), Some(0)]], &[Some(Alignment { rotation: f32::NAN, ..Alignment::default() })], &out).is_err());
    }

    #[test]
    fn output_refuses_both_inputs_hard_links_and_protected_or_malformed_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        let out = dir.path().join("out.pdf");
        let original = pdf_content::fixtures::stamped_pdf();
        std::fs::write(&a, &original).unwrap();
        std::fs::write(&b, &original).unwrap();
        for input in [&a, &b] {
            assert!(write(&a, &b, &[[Some(0), Some(0)]], input).is_err());
            std::fs::hard_link(input, &out).unwrap();
            assert!(write(&a, &b, &[[Some(0), Some(0)]], &out).is_err());
            std::fs::remove_file(&out).unwrap();
        }
        let mut signed = Document::load_mem(&original).unwrap();
        let signature = signed.add_object(dictionary! { "Type" => "Sig", "Contents" => Object::string_literal("") });
        signed.catalog_mut().unwrap().set("Perms", dictionary! { "DocMDP" => signature });
        let mut protected = Vec::new(); signed.save_to(&mut protected).unwrap();
        for bytes in [protected, b"not a readable PDF".to_vec()] {
            std::fs::write(&out, &bytes).unwrap();
            assert!(write(&a, &b, &[[Some(0), Some(0)]], &out).is_err());
            assert_eq!(std::fs::read(&out).unwrap(), bytes);
        }
        assert_eq!(std::fs::read(&a).unwrap(), original);
        assert_eq!(std::fs::read(&b).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3, "no temporary files remain");
    }

    #[test]
    fn output_replaces_plain_destination_atomically_and_leaves_nothing_on_build_error() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        let out = dir.path().join("out.pdf");
        let original = pdf_content::fixtures::stamped_pdf();
        std::fs::write(&a, &original).unwrap();
        std::fs::write(&b, &original).unwrap();
        assert!(write(&a, &b, &[], &out).is_err());
        assert!(!out.exists());
        std::fs::write(&out, &original).unwrap();
        assert!(write(&a, &b, &[], &out).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), original);
        write(&a, &b, &[[Some(0), Some(0)]], &out).unwrap();
        assert!(compare_layers(&Document::load(&out).unwrap()).is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn an_overlay_is_a_page_a_row_its_sets_on_layers_the_renderer_tells_apart() {
        let dir = std::env::temp_dir().join(format!("kpdf-overlay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, out) = (dir.join("a.pdf"), dir.join("b.pdf"), dir.join("over.pdf"));
        std::fs::write(&a, pdf_content::fixtures::stamped_pdf()).unwrap();
        std::fs::write(&b, pdf_content::fixtures::stamped_pdf()).unwrap();
        // Both sets on the first row; the original alone, opposite a blank,
        // on the second.
        write(&a, &b, &[[Some(0), Some(0)], [Some(0), None]], &out).unwrap();

        let doc = Document::load(&out).unwrap();
        assert_eq!(doc.get_pages().len(), 2, "a page a row");
        let [original, compared] = compare_layers(&doc).expect("marked as an overlay, its layers named");
        let both = gpu_lines::page_shapes(&doc, 1, 0.05, 1.0).unwrap();
        assert_eq!(both.layers, vec![original, compared], "each set drawn on its own layer");
        assert!(both.runs.iter().any(|r| r.layer == 1) && both.runs.iter().any(|r| r.layer == 2));
        let alone = gpu_lines::page_shapes(&doc, 2, 0.05, 1.0).unwrap();
        assert_eq!(alone.layers, vec![original], "only the original opposite a blank");
        assert!(compare_layers(&Document::load_mem(&pdf_content::fixtures::stamped_pdf()).unwrap()).is_none(), "any other PDF isn't one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sets_own_layers_fade_with_the_set() {
        // A CAD sheet draws on layers of its own: marked content inside the
        // set's. Left on those, none of it would follow the overlay's slider.
        let dir = tempfile::tempdir().unwrap();
        let (input, out) = (dir.path().join("layered.pdf"), dir.path().join("over.pdf"));
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let layer = doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Walls") });
        let image = doc.add_object(Stream::new(dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        }, vec![0]));
        let content = doc.add_object(Stream::new(Dictionary::new(),
            b"0 g 0 0 10 10 re f /OC /L BDC 20 0 10 10 re f q 10 0 0 10 40 0 cm /Im Do Q EMC".to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 60.into(), 10.into()],
            "Resources" => dictionary! { "Properties" => dictionary! { "L" => layer }, "XObject" => dictionary! { "Im" => image } },
        });
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
        let root = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages,
            "OCProperties" => dictionary! { "OCGs" => vec![layer.into()], "D" => dictionary! { "Order" => vec![layer.into()] } },
        });
        doc.trailer.set("Root", root);
        doc.save(&input).unwrap();
        write(&input, &input, &[[Some(0), Some(0)]], &out).unwrap();
        let written = Document::load(&out).unwrap();
        let sets = compare_layers(&written).unwrap();
        let shapes = gpu_lines::page_shapes(&written, 1, 0.05, 1.0).unwrap();
        assert!(shapes.not_drawn.is_empty(), "{:?}", shapes.not_drawn);
        assert_eq!(shapes.layers, sets.to_vec(), "nothing is drawn on the sheet's own layer");
        for side in 1..=2u16 {
            let on: Vec<_> = shapes.runs.iter().filter(|r| r.layer == side).flat_map(|r| &shapes.primitives[r.start..r.start + r.len]).collect();
            assert!(on.iter().any(|p| shapes.styles[p.style as usize].is_image()), "set {side}'s image fades with it");
            assert!(on.iter().filter(|p| !shapes.styles[p.style as usize].is_image()).count() >= 4, "and both its squares");
        }
        assert!(shapes.runs.iter().all(|r| r.layer == 1 || r.layer == 2));
    }
}
