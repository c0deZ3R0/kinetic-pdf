//! Native PDF text for page content and FreeText annotations, drawn from the
//! same layout the app draws them with, in the fonts they're set in,
//! embedded so every viewer shows the same thing. A curved leader is drawn
//! in /AP with a straight /CL fallback. /KPDF keeps the formatted words and
//! exact leader control, and /Contents keeps the plain text. Markdown boxes
//! also supply a non-painting page text layer for search and selection.
//!
//! Each font is embedded once a file: a save looks for the program in the
//! file before putting it in again, so boxes written on later saves share it.
//!
//! PATH: crates/pdf-io/src/text.rs
//! CONSUMED BY: the incremental annotation writer and structured page authoring

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use markup_model::text::CurvedCallout;
use markup_model::{callout_start, quantities, Frame, Geometry, Markup, Pt, Rect, TextBox};
use pdf_content::lopdf::{dictionary, Dictionary, IncrementalDocument, Object, ObjectId, Stream};
use text_layout::{catalogue, layout, Face};

use crate::values::{name, pdf_date, real, reals, text};
use crate::Error;

/// Font programs in the file, by the font file they came from: put in by
/// this save, or found from an earlier one.
#[derive(Default)]
pub(crate) struct Embedded {
    programs: HashMap<PathBuf, ObjectId>,
    /// The file's own, by their tag, looked for once a save.
    in_file: Option<HashMap<Vec<u8>, ObjectId>>,
}

/// What each embedded program is tagged with, to find it again.
const TAG: &[u8] = b"KPDFFont";

/// A text box as a FreeText annotation, on page `page`.
pub(crate) fn text_annotation(update: &mut IncrementalDocument, embedded: &mut Embedded, m: &Markup, page: ObjectId, now_ms: i64, pages: usize, search: &mut Vec<(String, ObjectId)>) -> Result<Dictionary, Error> {
    let words = m.extras.text.as_ref().ok_or_else(|| Error::Invalid("a text box without its text".into()))?;
    let Geometry::Polygon { pts: corners, .. } = &m.geometry else {
        return Err(Error::Invalid("a text box whose geometry isn't its corners".into()));
    };
    let frame = Frame::of(corners).ok_or_else(|| Error::Invalid("a text box with no size".into()))?;
    let resolved = markup_model::automation::resolve(m, words, m.page as usize, pages);
    let display = resolved.as_ref().unwrap_or(words);
    let mut drawings = Dictionary::new();
    let drawn = drawing(display, m, &frame, update, &mut drawings)?;

    // Each face's font, as the appearance names it.
    let mut fonts = Dictionary::new();
    for (at, used) in drawn.faces.iter().enumerate() {
        let font = font(update, embedded, used)?;
        fonts.set(format!("F{at}"), font);
    }
    let mut resources = dictionary! { "ExtGState" => drawn.states.clone() };
    if !drawings.is_empty() { resources.set("XObject", drawings); }
    if !fonts.is_empty() {
        resources.set("Font", fonts);
    }
    let inner = Rect::around(corners).ok_or_else(|| Error::Invalid("a text box with no size".into()))?;
    let (bbox, matrix, content, rect) = if let Some(leader) = drawn.leader_bounds {
        // Bound the actual curve in user space. Transforming a local bounding
        // rectangle would overestimate the extent of a rotated curve. Match
        // /Rect to the form's /BBox so PDF viewers don't rescale the appearance.
        let rect = inner.union(leader).expand(0.001); // allowance for rounded path operands
        let transform = frame.matrix().map(|v| format!("{v:.12}")).join(" ");
        ([rect.min.x, rect.min.y, rect.max.x, rect.max.y], [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            format!("q {transform} cm\n{}Q\n", drawn.content), rect)
    } else {
        let [left, bottom, right, top] = drawn.bbox;
        let placed = [(left, bottom), (right, bottom), (right, top), (left, top)].map(|(x, y)| frame.to_user(x, y));
        let rect = Rect::around(&placed).ok_or_else(|| Error::Invalid("a text box with no size".into()))?;
        (drawn.bbox, frame.matrix(), drawn.content, rect)
    };
    if let Some(index) = drawn.search.filter(|s| !s.is_empty()) {
        let nm = m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm());
        let mut form = Stream::new(dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => reals(drawn.bbox),
            "Matrix" => reals(frame.matrix()), "Resources" => resources.clone(), "KPDFSearchOwner" => text(&nm),
        }, index.into_bytes());
        let _ = form.compress();
        search.push((nm, update.new_document.add_object(form)));
    }
    let mut form = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => reals(bbox),
            "Matrix" => reals(matrix),
            "Resources" => resources,
        },
        content.into_bytes(),
    );
    let _ = form.compress();
    let form = update.new_document.add_object(form);
    let created = m.meta.created_ms.unwrap_or(now_ms);
    let mut d = dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => reals([rect.min.x, rect.min.y, rect.max.x, rect.max.y]),
        "P" => page,
        "NM" => text(&m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm())),
        "T" => text(&m.meta.author),
        "Subj" => text(if m.meta.subject.is_empty() { "Text box" } else { &m.meta.subject }),
        "Contents" => text(&display.text()),
        "CreationDate" => pdf_date(created),
        "M" => pdf_date(m.meta.modified_ms.unwrap_or(now_ms)),
        // Printed.
        "F" => 4,
        "C" => reals(m.style.stroke.map(f64::from)),
        "CA" => real(f64::from(m.style.opacity)),
        // What a viewer that draws the box itself sets new text in.
        "DA" => Object::string_literal(format!("0 g /Helv {} Tf", n(words.format().size))),
        "AP" => dictionary! { "N" => form },
        // How far the box is inside /Rect: left, top, right, bottom.
        "RD" => reals([inner.min.x - rect.min.x, rect.max.y - inner.max.y, rect.max.x - inner.max.x, inner.min.y - rect.min.y]),
    };
    if let Some(fill) = m.style.fill {
        d.set("IC", reals(fill.map(f64::from)));
    }
    let mut border = dictionary! { "Type" => "Border", "W" => real(m.style.width) };
    if m.style.dash.is_empty() {
        border.set("S", name("S"));
    } else {
        border.set("S", name("D"));
        border.set("D", reals(m.style.dash.iter().copied()));
    }
    d.set("BS", border);
    if let (Some(tip), Some((x, y))) = (words.callout, drawn.callout_from) {
        let from = frame.to_user(x, y);
        d.set("IT", name("FreeTextCallout"));
        // FreeText /CL supports only straight segments. Keep the arrow tip
        // first and the box attachment last, as with legacy callouts.
        d.set("CL", reals([tip.x, tip.y, from.x, from.y]));
        d.set("LE", name("ClosedArrow"));
    }
    let result = quantities(m, None);
    let mut kpdf = crate::write::kpdf(m, &result, None, None);
    kpdf.set("Corners", crate::values::points(corners));
    // A cheap integrity check for structural saves, without parsing source or fonts.
    if let Some(link) = &words.link {
        kpdf.set("Story", Object::string_literal(link.head.as_bytes()));
        kpdf.set("Frame", link.index as i64);
    }
    let json = serde_json::to_string(words).map_err(|e| Error::Invalid(format!("the text: {e}")))?;
    kpdf.set("Text", text(&json));
    d.set("KPDF", kpdf);
    for (key, value) in &m.extras.raw {
        if !d.has(key) {
            d.set(key.clone(), crate::values::from_raw(value));
        }
    }
    Ok(d)
}

/// A face used in a box, and the glyphs used of it: each one's width in
/// ems, and the character it stands for.
struct Used {
    face: Arc<Face>,
    glyphs: BTreeMap<u16, (f32, char)>,
}

/// What a box's appearance draws, in the box's own space: its content, the
/// faces and graphics states it names, its box, and where its arrow leaves
/// it.
struct Drawn {
    content: String,
    search: Option<String>,
    faces: Vec<Used>,
    states: Dictionary,
    bbox: [f64; 4],
    callout_from: Option<(f64, f64)>,
    /// User-space painted bounds of a curved leader, if drawn.
    leader_bounds: Option<Rect>,
}

/// The appearance of box `words`, styled as `m`, in the box's own space.
fn drawing(words: &TextBox, m: &Markup, frame: &Frame, update: &mut IncrementalDocument, drawings: &mut Dictionary) -> Result<Drawn, Error> {
    let (w, h) = (frame.width, frame.height);
    let style = &m.style;
    let mut ops = String::new();
    let mut states = Dictionary::new();
    states.set("GSline", dictionary! { "Type" => "ExtGState", "CA" => real(f64::from(style.opacity)), "ca" => real(f64::from(style.opacity)) });
    states.set("GSfill", dictionary! { "Type" => "ExtGState", "ca" => real(f64::from(style.fill_opacity)) });

    // The background, under everything.
    if let Some([r, g, b]) = style.fill {
        let _ = writeln!(ops, "q /GSfill gs {} {} {} rg 0 0 {} {} re f Q", n(r.into()), n(g.into()), n(b.into()), n(w), n(h));
    }

    // The text, set as the app sets it, and kept within the box.
    let pad = words.padding.max(0.0);
    let laid = layout(words, (w - 2.0 * pad).max(1.0) as f32, (h - 2.0 * pad).max(1.0) as f32, catalogue());
    let _ = writeln!(ops, "q 0 0 {} {} re W n", n(w), n(h));
    let mut search = words.markdown.then(String::new);
    // Readers which extract annotations as well as page content must not
    // report this text twice. Only the selectable page layer owns the words.
    if words.markdown { ops.push_str("/Span << /ActualText () >> BDC\n"); }
    for (index, slot) in laid.drawings.iter().enumerate() {
        if let Some(art) = m.extras.embedded_frames.as_ref().and_then(|arts| arts.get(&slot.name)) {
            let [x, y, scale] = slot.fit(art.size);
            let placement = [scale, 0., 0., scale, pad + x, h - pad - y - f64::from(laid.top)];
            let form = crate::write::drawing_form(update, art, placement)?;
            drawings.set(format!("View{index}"), Object::Reference(form));
            let _ = writeln!(ops, "q /View{index} Do Q");
        } else {
            let bottom = h - pad - f64::from(laid.top + slot.top + slot.height);
            let _ = writeln!(ops, "q 0.8 0.2 0.1 RG 1 w {} {} {} {} re S Q", n(pad), n(bottom), n(slot.width.into()), n(slot.height.into()));
        }
    }
    let faces = write_lines(&mut ops, &laid, pad, h - pad, search.as_mut());
    if words.markdown { ops.push_str("EMC\n"); }
    ops.push_str("Q\n");
    Ok(finish_drawing(words, m, frame, ops, faces, states, search))
}

/// Both paths consume the measured glyphs, never a second line-breaking pass.
fn write_lines(ops: &mut String, laid: &text_layout::Laid, left: f64, top: f64, mut search: Option<&mut String>) -> Vec<Used> {
    if !laid.cells.is_empty() {
        ops.push_str("q 0.5 w 0.608 0.667 0.745 RG 0.898 0.929 0.969 rg\n");
        for cell in &laid.cells {
            let x = left + f64::from(cell.left);
            let y = top - f64::from(laid.top + cell.top + cell.height);
            let paint = if cell.row == 0 { "B" } else { "S" };
            ops.push_str(&format!("{} {} {} {} re {paint}\n", n(x), n(y), n(cell.width.into()), n(cell.height.into())));
        }
        ops.push_str("Q\n");
    }
    let mut faces: Vec<Used> = Vec::new();
    for line in &laid.lines {
        for word in &line.words {
            let at = match faces.iter().position(|u| Arc::ptr_eq(&u.face, &word.face)) {
                Some(at) => at,
                None => {
                    faces.push(Used { face: Arc::clone(&word.face), glyphs: BTreeMap::new() });
                    faces.len() - 1
                }
            };
            let mut codes = String::new();
            for ((glyph, advance), ch) in word.glyphs.iter().zip(word.text.chars()) {
                let _ = write!(codes, "{glyph:04X}");
                faces[at].glyphs.entry(*glyph).or_insert((*advance / word.size.max(f32::EPSILON), ch));
            }
            let (x, y) = (left + f64::from(word.x), top - f64::from(line.baseline));
            let [r, g, b] = word.colour.map(f64::from);
            let colour = format!("{} {} {}", n(r), n(g), n(b));
            // A face's bold or italic that isn't installed is made up: the
            // outline stroked as well as filled, the letters leant over.
            let bold = if word.fake_bold { format!(" 2 Tr {} w {colour} RG", n(f64::from(word.size) * 0.03)) } else { " 0 Tr".into() };
            let lean = if word.fake_italic { 0.21 } else { 0.0 };
            let _ = writeln!(ops, "BT /F{at} {} Tf {} Tc {colour} rg{bold} 1 0 {lean} 1 {} {} Tm <{codes}> Tj ET", n(word.size.into()), n(word.tracking.into()), n(x), n(y));
            if let Some(index) = search.as_deref_mut().filter(|_| y >= 0.0) {
                let _ = writeln!(index, "BT /F{at} {} Tf {} Tc 3 Tr 1 0 {lean} 1 {} {} Tm <{codes}> Tj ET", n(word.size.into()), n(word.tracking.into()), n(x), n(y));
            }
            if word.underline {
                let face = &word.face;
                let (offset, thickness) = (f64::from(face.underline_offset * word.size), f64::from(face.underline_thickness * word.size));
                let _ = writeln!(ops, "{colour} rg {} {} {} {} re f", n(x), n(y + offset - thickness / 2.0), n(f64::from(word.width)), n(thickness));
            }
        }
    }
    faces
}

/// A standalone page's content and private resource dictionary, not an annotation.
/// The caller owns the page: these font names must not replace existing resources.
pub(crate) fn page_text(update: &mut IncrementalDocument, laid: &text_layout::Laid, left: f64, top: f64) -> Result<(Stream, Dictionary), Error> {
    let mut ops = String::from("q\n");
    let faces = write_lines(&mut ops, laid, left, top, None);
    ops.push_str("Q\n");
    let mut embedded = Embedded::default();
    let mut fonts = Dictionary::new();
    for (at, used) in faces.iter().enumerate() {
        fonts.set(format!("F{at}"), font(update, &mut embedded, used)?);
    }
    let mut stream = Stream::new(Dictionary::new(), ops.into_bytes());
    let _ = stream.compress();
    Ok((stream, dictionary! { "Font" => fonts }))
}

fn finish_drawing(words: &TextBox, m: &Markup, frame: &Frame, mut ops: String, faces: Vec<Used>, states: Dictionary, search: Option<String>) -> Drawn {
    let (w, h) = (frame.width, frame.height);
    let style = &m.style;
    // The border, inside the box's edge, and the arrow out of it.
    let [r, g, b] = style.stroke.map(f64::from);
    let line_colour = format!("{} {} {}", n(r), n(g), n(b));
    let dash = if style.dash.is_empty() { String::new() } else { format!(" [{}] 0 d", style.dash.iter().map(|&d| n(d)).collect::<Vec<_>>().join(" ")) };
    if style.width > 0.0 {
        let half = style.width / 2.0;
        let _ = writeln!(ops, "q /GSline gs {line_colour} RG {} w{dash} {} {} {} {} re S Q", n(style.width), n(half), n(half), n(w - style.width), n(h - style.width));
    }
    let mut bbox = [0.0, 0.0, w, h];
    let mut callout_from = None;
    let mut leader_bounds = None;
    if let Some(tip) = words.callout {
        let (tx, ty) = frame.to_box(tip);
        let (sx, sy) = callout_start(w, h, (tx, ty));
        callout_from = Some((sx, sy));
        let width = style.width.max(0.75);
        let head = (width * 4.0).max(6.0);
        let curve = words.callout_control.filter(|c| c.is_finite()).and_then(|c| {
            let (cx, cy) = frame.to_box(c);
            CurvedCallout::new(Pt::new(sx, sy), Pt::new(cx, cy), Pt::new(tx, ty), head)
        });
        let _ = write!(ops, "q /GSline gs {line_colour} RG {line_colour} rg {} w 1 J {} {} m ", n(width), n(sx), n(sy));
        if let Some(curve) = curve {
            // Degree elevation preserves the quadratic exactly; PDF uses a
            // cubic operator. The subcurve stops under its tangent head.
            let c1 = curve.from + (curve.control - curve.from) * (2.0 / 3.0);
            let c2 = curve.end + (curve.control - curve.end) * (2.0 / 3.0);
            let [tip, left, right] = curve.head;
            let _ = writeln!(ops, "{} {} {} {} {} {} c S", n(c1.x), n(c1.y), n(c2.x), n(c2.y), n(curve.end.x), n(curve.end.y));
            let _ = writeln!(ops, "{} {} m {} {} l {} {} l h f Q", n(tip.x), n(tip.y), n(left.x), n(left.y), n(right.x), n(right.y));
            leader_bounds = Some(curve.bounds(width, |p| frame.to_user(p.x, p.y)));
        } else {
            let (dx, dy) = (tx - sx, ty - sy);
            let length = dx.hypot(dy).max(f64::EPSILON);
            let (ux, uy) = (dx / length, dy / length);
            let (bx, by) = (tx - ux * head, ty - uy * head);
            let (px, py) = (-uy * head * 0.4, ux * head * 0.4);
            let _ = writeln!(ops, "{} {} l S", n(bx), n(by));
            let _ = writeln!(ops, "{} {} m {} {} l {} {} l h f Q", n(tx), n(ty), n(bx + px), n(by + py), n(bx - px), n(by - py));
            let reach = head + width;
            bbox = [bbox[0].min(tx - reach), bbox[1].min(ty - reach), bbox[2].max(tx + reach), bbox[3].max(ty + reach)];
        }
    }
    Drawn { content: ops, search, faces, states, bbox, callout_from, leader_bounds }
}

/// A Type 0 font for the glyphs of `used`, its program embedded -- once a
/// file -- with the widths of the glyphs used and what characters they are.
fn font(update: &mut IncrementalDocument, embedded: &mut Embedded, used: &Used) -> Result<ObjectId, Error> {
    let face = &used.face;
    let program = program(update, embedded, face);
    let em = |v: f32| real(f64::from(v * 1000.0));
    let postscript = Object::Name(face.entry.postscript.replace(' ', "").into_bytes());
    let mut flags = 32;
    if face.entry.italic {
        flags += 64;
    }
    let mut descriptor = dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => postscript.clone(),
        "Flags" => flags,
        "FontBBox" => Object::Array(vec![em(-0.5), em(face.descent), em(1.5), em(face.ascent)]),
        "ItalicAngle" => if face.entry.italic { -12 } else { 0 },
        "Ascent" => em(face.ascent),
        "Descent" => em(face.descent),
        "CapHeight" => em(face.ascent * 0.9),
        "StemV" => 80,
        // Which family and face it is, so a machine without it can set the
        // box in this copy: see `read::text_box_fonts`.
        "FontFamily" => text(&face.entry.family),
        "FontWeight" => if face.entry.bold { 700 } else { 400 },
    };
    descriptor.set(if face.entry.cff { "FontFile3" } else { "FontFile2" }, program);
    let descriptor = update.new_document.add_object(descriptor);

    // Each glyph's width, in thousandths of an em, by glyph: CIDs are glyphs.
    let widths: Vec<Object> = used.glyphs.iter().flat_map(|(&glyph, &(width, _))| [Object::Integer(i64::from(glyph)), Object::Array(vec![em(width)])]).collect();
    let mut cid_font = dictionary! {
        "Type" => "Font",
        "Subtype" => if face.entry.cff { "CIDFontType0" } else { "CIDFontType2" },
        "BaseFont" => postscript.clone(),
        "CIDSystemInfo" => dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 },
        "FontDescriptor" => descriptor,
        "DW" => 1000,
        "W" => widths,
    };
    if !face.entry.cff {
        cid_font.set("CIDToGIDMap", name("Identity"));
    }
    let cid_font = update.new_document.add_object(cid_font);
    let mut to_unicode = Stream::new(Dictionary::new(), to_unicode(&used.glyphs).into_bytes());
    let _ = to_unicode.compress();
    let to_unicode = update.new_document.add_object(to_unicode);
    Ok(update.new_document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => postscript,
        "Encoding" => name("Identity-H"),
        "DescendantFonts" => vec![Object::Reference(cid_font)],
        "ToUnicode" => to_unicode,
    }))
}

/// The font program of `face`, as an object of the file: one this save put
/// in, or an earlier save did, or else put in now.
fn program(update: &mut IncrementalDocument, embedded: &mut Embedded, face: &Face) -> ObjectId {
    if let Some(&found) = embedded.programs.get(&face.entry.path) {
        return found;
    }
    let tag = format!("{} {}", face.entry.postscript, face.data.len()).into_bytes();
    let in_file = embedded.in_file.get_or_insert_with(|| {
        update
            .get_prev_documents()
            .objects
            .iter()
            .filter_map(|(&id, object)| {
                let tag = object.as_stream().ok()?.dict.get(TAG).ok()?.as_str().ok()?;
                Some((tag.to_vec(), id))
            })
            .collect()
    });
    let id = match in_file.get(&tag) {
        Some(&id) => id,
        None => {
            let mut dict = dictionary! { TAG => Object::string_literal(tag.clone()) };
            if face.entry.cff {
                dict.set("Subtype", name("OpenType"));
            } else {
                dict.set("Length1", face.data.len() as i64);
            }
            let mut stream = Stream::new(dict, face.data.to_vec());
            let _ = stream.compress();
            let id = update.new_document.add_object(stream);
            in_file.insert(tag, id);
            id
        }
    };
    embedded.programs.insert(face.entry.path.clone(), id);
    id
}

/// A ToUnicode CMap saying which character each glyph used stands for, so
/// the text copies and searches as the words it is.
fn to_unicode(glyphs: &BTreeMap<u16, (f32, char)>) -> String {
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<(&u16, &(f32, char))> = glyphs.iter().collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
        for (glyph, (_, ch)) in chunk {
            let units: String = ch.encode_utf16(&mut [0; 2]).iter().map(|u| format!("{u:04X}")).collect();
            let _ = writeln!(cmap, "<{glyph:04X}> <{units}>");
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    cmap
}

/// A number in a content stream, to a thousandth.
fn n(v: f64) -> String {
    let fixed = format!("{v:.3}");
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() { "0".to_owned() } else { trimmed.to_owned() }
}
