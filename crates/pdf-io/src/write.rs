//! Append markups, viewports, scales and layers as a PDF incremental update.
//! Original bytes stay untouched; replacement clips and measurements keep their annotation slots.
//! `append_stacked` keeps every replacement's slot and orders Kinetic's own annotations on
//! each page it changes back to front as the window stacks them (layer, /Z, ID), within the
//! slots they already hold; other annotations, and /NM values repeated on a page, stay put.
//! Curves publish sampled /Vertices or /InkList and a cubic appearance;
//! /KPDF retains exact anchors, controls, gradients, count marker style and group metadata.
//! Clip appearances show only the crop but carry the full source for reopening.
//!
//! PATH: crates/pdf-io/src/write.rs
//! CONSUMED BY: pdf_io::append, document saves and transient renders (`src/annots.rs`,
//! via `append_stacked`), verification renders and persistence tests

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use markup_model::hash::geom_hash_hex;
use markup_model::markup::{MetaValue, WidthUnit};
use markup_model::{quantities, Geometry, Layer, LayerId, LayerStack, Markup, MarkupId, MarkupKind, PageIndex, Rect, ScaleId, ScaleRef, ScaleStore};
use pdf_content::lopdf::{dictionary, Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream};

pub use pdf_content::objects::copy_object;

use crate::appearance::{appearance_for_save, form_dict};
use crate::{count, curve};
use crate::measure::measure_dict;
use crate::values::{get, name, number, pdf_date, points, read_text, real, reals, resolve, text};
use crate::Error;

/// Matching colour and luminosity shadings in a unit square. A stitching function
/// maps each adjacent pair of stops to its own linear interpolation interval.
fn shading(g: &markup_model::markup::Gradient, alpha: bool) -> Dictionary {
    let (a, b) = g.axis();
    let coords = if g.radial { reals([a[0], a[1], 0.0, a[0], a[1], b[0] - a[0]].map(f64::from)) }
        else { reals([a[0], a[1], b[0], b[1]].map(f64::from)) };
    let value = |s: &markup_model::markup::ColourStop| if alpha { reals([f64::from(s.opacity)]) } else { reals(s.colour.map(f64::from)) };
    let functions: Vec<Object> = g.stops.windows(2).map(|p| dictionary! {
        "FunctionType" => 2, "Domain" => reals([0.0, 1.0]), "C0" => value(&p[0]), "C1" => value(&p[1]), "N" => 1,
    }.into()).collect();
    let bounds: Vec<Object> = g.stops[1..g.stops.len() - 1].iter().map(|s| real(s.at.into())).collect();
    let encode: Vec<Object> = functions.iter().flat_map(|_| [0.into(), 1.into()]).collect();
    dictionary! {
        "ShadingType" => if g.radial { 3 } else { 2 }, "ColorSpace" => if alpha { "DeviceGray" } else { "DeviceRGB" },
        "Coords" => coords, "Extend" => vec![Object::Boolean(true), Object::Boolean(true)],
        "Function" => dictionary! { "FunctionType" => 3, "Domain" => reals([0.0, 1.0]), "Functions" => functions, "Bounds" => bounds, "Encode" => encode },
    }
}

/// The annotation subtype a kind is written as, and the ISO measurement
/// intent where the standard has one.
///
/// Only lengths, runs and areas have an intent of their own in ISO 32000; an
/// angle, a radius, a diameter or a count is written as the annotation whose
/// shape it has, with what it measures in /KPDF. Another program reading one
/// sees the shape and the appearance, and its quantity in /Contents.
fn subtype(kind: MarkupKind, geometry: &Geometry) -> Result<(&'static str, Option<&'static str>), Error> {
    match (kind, geometry) {
        (MarkupKind::Length, Geometry::Polyline { .. }) => Ok(("PolyLine", Some("PolyLineDimension"))),
        (MarkupKind::Line | MarkupKind::Arrow, Geometry::Polyline { .. }) => Ok(("PolyLine", None)),
        (MarkupKind::Length, _) => Ok(("Line", Some("LineDimension"))),
        (MarkupKind::Polylength, _) => Ok(("PolyLine", Some("PolyLineDimension"))),
        (MarkupKind::Area | MarkupKind::Perimeter | MarkupKind::Volume, _) => Ok(("Polygon", Some("PolygonDimension"))),
        (MarkupKind::Angle, _) => Ok(("PolyLine", None)),
        (MarkupKind::Radius | MarkupKind::Diameter, Geometry::Line { .. }) => Ok(("Line", None)),
        (MarkupKind::Radius | MarkupKind::Diameter, Geometry::Ellipse { .. }) => Ok(("Circle", None)),
        (MarkupKind::Radius | MarkupKind::Diameter, _) => Ok(("PolyLine", None)),
        (MarkupKind::Count | MarkupKind::Polygon, _) => Ok(("Polygon", None)),
        // A clip is a drawing placed on the page, which is what a stamp is:
        // any viewer shows it from its appearance.
        (MarkupKind::Clip, _) => Ok(("Stamp", None)),
        (MarkupKind::Text, _) => Ok(("FreeText", None)),
        // Shapes drawn on the page are the annotations other programs write for
        // them, so any viewer shows and can move them from their appearance.
        (MarkupKind::Box, _) => Ok(("Square", None)),
        (MarkupKind::Ellipse, _) => Ok(("Circle", None)),
        (MarkupKind::Line | MarkupKind::Arrow, _) => Ok(("Line", None)),
        (MarkupKind::Pen, _) => Ok(("Ink", None)),
        (other, _) => Err(Error::Unsupported(format!("writing {other:?} markups"))),
    }
}

/// The /KPDF name of a kind.
pub fn kind_name(kind: MarkupKind) -> String {
    format!("{kind:?}")
}

/// Writes each scale's /Measure once, as an indirect object shared by every
/// viewport and markup that uses it.
struct Measures<'a> {
    scales: &'a ScaleStore,
    written: HashMap<ScaleId, ObjectId>,
}

impl Measures<'_> {
    fn reference(&mut self, update: &mut IncrementalDocument, id: ScaleId) -> Result<ObjectId, Error> {
        if let Some(&written) = self.written.get(&id) {
            return Ok(written);
        }
        let scale = self.scales.scale(id).ok_or_else(|| Error::Invalid(format!("no scale {id}")))?;
        let object = update.new_document.add_object(measure_dict(scale));
        self.written.insert(id, object);
        Ok(object)
    }
}

/// An annotation to take out of the file: which page it's on, and the /NM it
/// was written with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub page: PageIndex,
    pub nm: String,
}

/// What a save writes.
#[derive(Default)]
pub struct Changes<'a> {
    /// Pages whose /VP is written afresh from `scales`.
    pub viewport_pages: &'a [PageIndex],
    /// Markups written as new annotations. One whose /NM is also in
    /// `removed` replaces what was there.
    pub markups: &'a [&'a Markup],
    /// Annotations taken out of their pages' /Annots.
    pub removed: &'a [Removal],
    /// The document's layers, written afresh as its optional content. `None`
    /// leaves the file's as they are.
    pub layers: Option<&'a markup_model::LayerStack>,
}

/// `bytes` with `changes` appended as an incremental update: the original
/// bytes stay as they are, with the new and changed objects after them.
/// `now_ms` stamps what's written.
///
/// A markup in both `removed` and `markups` is replaced under the same /NM.
/// Replacing an unambiguous clip on the same page keeps its `/Annots` slot;
/// it does not change how the page stacks the other entries.
pub fn append(bytes: Vec<u8>, scales: &ScaleStore, changes: &Changes, now_ms: i64) -> Result<Vec<u8>, Error> {
    write(bytes, scales, changes, now_ms, false)
}

/// `append`, then Kinetic's own annotations on every page it changes are put
/// back to front as the window stacks them (`LayerStack::stacking`), within
/// the `/Annots` slots they already hold. Any markup replaced under an
/// unambiguous /NM on the same page takes its old slot, not just clips and
/// measurements, so foreign entries keep their indices. When `changes.layers` ranks the
/// layers differently from the file, that is every page with annotations.
///
/// Only annotations whose /NM is a markup ID and which carry /KPDF move.
/// Others, and a name the page holds more than once, keep their slots.
pub fn append_stacked(bytes: Vec<u8>, scales: &ScaleStore, changes: &Changes, now_ms: i64) -> Result<Vec<u8>, Error> {
    write(bytes, scales, changes, now_ms, true)
}

fn write(bytes: Vec<u8>, scales: &ScaleStore, changes: &Changes, now_ms: i64, restack: bool) -> Result<Vec<u8>, Error> {
    let Changes { viewport_pages, markups, removed, layers } = *changes;
    let previous = Document::load_mem(&bytes)?;
    let pages = previous.get_pages();
    let page_id = |page: PageIndex| pages.get(&(page + 1)).copied().ok_or(Error::NoPage(page));
    let catalog = crate::layers::Catalog::of(&previous);
    let mut update = IncrementalDocument::create_from(bytes, previous);
    let mut measures = Measures { scales, written: HashMap::new() };
    let mut fonts = crate::text::Embedded::default();

    // Layers first, so a markup on one can be tagged with its group. Those
    // already in the file stand as they are unless the layers are written.
    let groups = match (&catalog, layers) {
        (Some(catalog), Some(stack)) => crate::layers::write(&mut update, catalog, stack)?,
        (Some(catalog), None) => catalog.groups().clone(),
        (None, _) => HashMap::new(),
    };

    let mut by_page: HashMap<ObjectId, AnnotationChanges> = HashMap::new();
    let mut reading_order = HashMap::new();
    let mut paper = HashMap::new();
    for gone in removed {
        by_page.entry(page_id(gone.page)?).or_default().removed.insert(&gone.nm);
    }

    for &page in viewport_pages {
        let id = page_id(page)?;
        let mut entries = Vec::new();
        for v in scales.viewports(page) {
            let b = v.bbox;
            let mut entry = dictionary! {
                "Type" => "Viewport",
                "BBox" => reals([b.min.x, b.min.y, b.max.x, b.max.y]),
                "Name" => text(&v.name),
                "Measure" => measures.reference(&mut update, v.scale)?,
                "NM" => text(&v.id.to_nm()),
            };
            if v.whole_page {
                entry.set("KPDF", dictionary! { "V" => 1, "WholePage" => true });
            }
            entries.push(Object::Dictionary(entry));
        }
        update.opt_clone_object_to_new_document(id)?;
        let dict = update.new_document.get_dictionary_mut(id)?;
        if entries.is_empty() {
            dict.remove(b"VP");
        } else {
            dict.set("VP", entries);
        }
    }

    for &m in markups {
        let page = page_id(m.page)?;
        if let Some(link) = markup_model::story::link(m) {
            if link.story.is_none() { return Err(Error::Invalid("Cannot rewrite an incomplete Markdown chain".into())); }
            let name = m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm());
            reading_order.insert(name, (&link.head, link.index));
        }
        let search_start = by_page.entry(page).or_default().search.len();
        let annot = match m.kind {
            MarkupKind::Clip => clip_annotation(&mut update, m, page, now_ms)?,
            MarkupKind::Text => crate::text::text_annotation(&mut update, &mut fonts, m, page, now_ms, pages.len(), &mut by_page.entry(page).or_default().search)?,
            _ => annotation(&mut update, &mut measures, m, page, now_ms)?,
        };
        let mut annot = annot;
        // An off-paper appearance remains editable but never prints or feeds
        // the page's invisible search layer. Straddlers use normal PDF clipping.
        let previous = update.get_prev_documents();
        let crop = paper.entry(page).or_insert_with(|| crate::read::page_box(previous, page));
        if let (Some(crop), Some(bounds)) = (crop.as_ref(), crate::read::rect_of(previous, &annot)) {
            if !crop.intersects(&bounds) {
                annot.set("F", 2); // Hidden, with Print clear.
                by_page.entry(page).or_default().search.truncate(search_start);
            }
        }
        crate::layers::tag(&mut annot, m.layer, &groups);
        // All annotation writers, including text and clips, share these keys.
        if let Ok(Object::Dictionary(kpdf)) = annot.get_mut(b"KPDF") {
            for key in [b"GroupId".as_slice(), b"GroupName", b"GroupAngle"] {
                kpdf.remove(key);
            }
            if let Some(group) = m.group_id {
                kpdf.set("GroupId", text(&group.to_nm()));
                if !m.group_name.is_empty() {
                    kpdf.set("GroupName", text(&m.group_name));
                }
                if m.group_angle != 0.0 && (m.group_angle as f32).is_finite() {
                    kpdf.set("GroupAngle", real(m.group_angle));
                }
            }
        }
        let changes = by_page.entry(page).or_default();
        // Restacking keeps every replacement in its slot, so a foreign
        // annotation after it doesn't shift; plain appends only clips and
        // measurements, as before.
        if restack || m.kind == MarkupKind::Clip || m.kind.is_measurement() {
            let nm = m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm());
            if changes.removed.contains(nm.as_str()) {
                let index = changes.added.len();
                // A repeated name isn't enough to identify a replacement slot.
                changes.replacements.entry(nm).and_modify(|slot| *slot = None).or_insert(Some(index));
            }
        }
        changes.added.push(Some(update.new_document.add_object(annot).into()));
    }
    let stacking = restack.then(|| Stacking::new(update.get_prev_documents(), layers, markups));
    if stacking.as_ref().is_some_and(|s| s.reranked) {
        // A layer moved: any page's own annotations may now stack differently.
        for &page in pages.values() {
            by_page.entry(page).or_default();
        }
    }
    for (page, mut changes) in by_page {
        // Annotation stacking is independent of the selectable text's reading order.
        if !reading_order.is_empty() { changes.search.sort_by_key(|(nm, _)| reading_order.get(nm).copied()); }
        changes.apply(&mut update, page, stacking.as_ref())?;
    }

    let mut out = Vec::new();
    update.save_to(&mut out).map_err(|e| Error::Invalid(format!("writing the update: {e}")))?;
    Ok(out)
}

fn annotation(update: &mut IncrementalDocument, measures: &mut Measures, m: &Markup, page: ObjectId, now_ms: i64) -> Result<Dictionary, Error> {
    let fallback = curve::fallback(m.kind, &m.geometry)?;
    if matches!(m.kind, MarkupKind::Area | MarkupKind::Polygon | MarkupKind::Perimeter | MarkupKind::Volume) {
        if let Geometry::Polygon { pts, holes } = &m.geometry {
            if pts.len() < 3 || holes.iter().any(|h| h.len() < 3) {
                return Err(Error::Invalid("a straight polygon ring needs at least three vertices".into()));
            }
        }
    }
    // Removing a pen path's last curve can leave a straight line or polyline
    // in the model. Save it as one ordinary Ink stroke, never /L or /Vertices.
    let straight_pen = match (m.kind, &m.geometry) {
        (MarkupKind::Pen, Geometry::Line { .. } | Geometry::Polyline { .. }) => {
            let pts = m.geometry.flattened_path();
            if !curve::valid_vertices(&pts, 2) {
                return Err(Error::Invalid("a pen path without usable /InkList".into()));
            }
            Some(Geometry::Ink { strokes: vec![pts] })
        }
        _ => None,
    };
    let standard = fallback.as_ref().or(straight_pen.as_ref()).unwrap_or(&m.geometry);
    let (subtype, intent) = subtype(m.kind, standard)?;
    let resolved = measures.scales.resolve(m.page, m.geometry.first_point(), m.scale_ref);
    let scale = resolved.map(|(s, _)| s);
    let result = quantities(m, scale);
    let display = scale.map_or((Default::default(), Default::default()), |s| (s.display, s.precision));
    let quantity = match &result {
        Ok(q) => q.text(m.kind, &display.0, display.1),
        Err(e) => Some(e.to_string()),
    };
    let label = match (m.meta.label.as_str(), &quantity) {
        ("", q) => q.clone(),
        (l, Some(q)) => Some(format!("{l}: {q}")),
        (l, None) => Some(l.to_owned()),
    };

    let compiled_marker = count::compile_markup(m);
    let look = appearance_for_save(m, quantity.as_deref(), compiled_marker.as_ref());
    let mut dict = form_dict(&look);
    if let Some(g) = m.style.gradient.as_ref().filter(|_| crate::appearance::gradient_bounds(m).is_some()) {
        let resources = dict.get_mut(b"Resources")?.as_dict_mut()?;
        resources.set("Shading", dictionary! { "Gradient" => shading(g, false) });
        if g.stops.iter().any(|s| s.opacity < 1.0) {
            let mask = update.new_document.add_object(Stream::new(dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "BBox" => reals([0.0, 0.0, 1.0, 1.0]),
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray", "I" => true },
                "Resources" => dictionary! { "Shading" => dictionary! { "Alpha" => shading(g, true) } },
            }, b"/Alpha sh\n".to_vec()));
            resources.get_mut(b"ExtGState")?.as_dict_mut()?.get_mut(b"GSfill")?.as_dict_mut()?
                .set("SMask", dictionary! { "S" => "Luminosity", "G" => mask });
        }
    }
    // A tiling pattern has to be an object of its own, so it is added here and
    // named in the form's resources.
    if !look.patterns.is_empty() {
        let mut named = Dictionary::new();
        for p in &look.patterns {
            let mut stream = Stream::new(p.dict.clone(), p.content.clone());
            let _ = stream.compress();
            let id = update.new_document.add_object(stream);
            named.set(p.name.clone(), Object::Reference(id));
        }
        if let Ok(resources) = dict.get_mut(b"Resources").and_then(Object::as_dict_mut) {
            resources.set("Pattern", named);
        }
    }
    if let Some(marker) = look.count_form {
        let id = update.new_document.add_object(marker);
        dict.get_mut(b"Resources")?.as_dict_mut()?.set("XObject", dictionary! { "CountMark" => id });
    }
    let mut form = Stream::new(dict, look.content);
    let _ = form.compress();
    let form = update.new_document.add_object(form);
    let b = look.bbox;

    let created = m.meta.created_ms.unwrap_or(now_ms);
    let mut d = dictionary! {
        "Type" => "Annot",
        "Subtype" => subtype,
        "Rect" => reals([b.min.x, b.min.y, b.max.x, b.max.y]),
        "P" => page,
        "NM" => text(&m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm())),
        "T" => text(&m.meta.author),
        "Subj" => text(&m.meta.subject),
        "Contents" => text(label.as_deref().unwrap_or_default()),
        "CreationDate" => pdf_date(created),
        "M" => pdf_date(m.meta.modified_ms.unwrap_or(now_ms)),
        // Printed.
        "F" => 4,
        "C" => reals(m.style.stroke.map(f64::from)),
        "CA" => real(f64::from(m.style.opacity)),
        "AP" => dictionary! { "N" => form },
    };
    if let Some(intent) = intent {
        d.set("IT", name(intent));
    }
    let mut border = dictionary! { "Type" => "Border", "W" => real(m.style.width) };
    if m.style.dash.is_empty() {
        border.set("S", name("S"));
    } else {
        border.set("S", name("D"));
        border.set("D", reals(m.style.dash.iter().copied()));
    }
    d.set("BS", border);
    if let Some(fill) = m.style.fill {
        d.set("IC", reals(fill.map(f64::from)));
    }
    match standard {
        Geometry::Line { a, b } => {
            d.set("L", points(&[*a, *b]));
            // An arrow's head is the line's end, as other programs write it.
            if matches!(m.kind, MarkupKind::Line | MarkupKind::Arrow) {
                let end = if m.kind == MarkupKind::Arrow { "OpenArrow" } else { "None" };
                d.set("LE", vec![name("None"), name(end)]);
            }
        }
        // A frame or an oval is its box, whose corners are in /KPDF.
        Geometry::Polygon { .. } if matches!(m.kind, MarkupKind::Box | MarkupKind::Ellipse) => {}
        Geometry::Polyline { pts } => {
            d.set("Vertices", points(pts));
            legacy_chord(&mut d, m.kind, pts);
            if m.kind == MarkupKind::Arrow {
                d.set("LE", vec![name("None"), name("OpenArrow")]);
            }
        }
        Geometry::Polygon { pts, .. } => d.set("Vertices", points(pts)),
        // A count's marks go in /KPDF /Points, below; /Vertices carries them
        // too, since a /Polygon must have it, and every viewer draws the
        // appearance in preference to it.
        Geometry::Points { pts } => d.set("Vertices", points(pts)),
        // A circle is its box.
        Geometry::Ellipse { .. } => {}
        Geometry::Ink { strokes } if m.kind == MarkupKind::Pen => d.set("InkList", strokes.iter().map(|s| points(s)).collect::<Vec<_>>()),
        Geometry::Ink { .. } => return Err(Error::Invalid(format!("{:?} markup with the wrong geometry", m.kind))),
        Geometry::CurvedPath { .. } | Geometry::CurvedPolygon { .. } => unreachable!("curves have sampled standard geometry"),
    }
    // Only what is measured carries a /Measure: a frame drawn round a piece
    // of the drawing is no measurement, whatever the page's scale.
    if let (Some((s, _)), true) = (resolved, m.kind.is_measurement()) {
        d.set("Measure", measures.reference(update, s.id)?);
    }
    let mut private = kpdf(m, &result, resolved.map(|(s, v)| v.map_or_else(|| s.id.to_nm(), |v| v.to_nm())), scale);
    if let Some(marker) = m.style.count_marker.as_ref().filter(|_| compiled_marker.is_some()) {
        private.set(count::KEY, count::write(marker));
    }
    if let Some(fallback) = &fallback {
        curve::write(&mut private, &m.geometry, fallback);
    } else if let Some(ink) = &straight_pen {
        private.set("GeomHash", text(&geom_hash_hex(ink, scale)));
    }
    d.set("KPDF", private);

    // Keys read from the file that nothing here models go back as they were,
    // unless we now write that key ourselves.
    for (key, value) in &m.extras.raw {
        if !d.has(key) {
            d.set(key.clone(), crate::values::from_raw(value));
        }
    }
    Ok(d)
}

/// Older Kinetic PDF builds read these kinds from /L regardless of subtype.
/// Standard readers use /Vertices for a /PolyLine; give older builds a chord.
fn legacy_chord(annot: &mut Dictionary, kind: MarkupKind, pts: &[markup_model::Pt]) {
    if matches!(kind, MarkupKind::Length | MarkupKind::Line | MarkupKind::Arrow) && pts.len() >= 2 {
        annot.set("L", points(&[pts[0], pts[pts.len() - 1]]));
    }
}

/// A clip as a stamp: the appearance keeps the whole drawing and clips it
/// with its BBox. /KPDF keeps the crop, source size and placed corners so the
/// clip can be reopened and uncropped, turned or not.
fn clip_annotation(update: &mut IncrementalDocument, m: &Markup, page: ObjectId, now_ms: i64) -> Result<Dictionary, Error> {
    let art = m.extras.clip.as_ref().ok_or_else(|| Error::Invalid("a clip without its drawing".into()))?;
    let Geometry::Polygon { pts: corners, .. } = &m.geometry else {
        return Err(Error::Invalid("a clip whose geometry isn't its corners".into()));
    };
    let placement = art.placement(corners).ok_or_else(|| Error::Invalid("a clip with no size".into()))?;
    let bounds = Rect::around(corners).ok_or_else(|| Error::Invalid("a clip with no corners".into()))?;

    let form = drawing_form(update, art, placement)?;
    clip_dictionary(m, page, now_ms, corners, bounds, art, form)
}

/// Make the current editable text inside a frame available to the vector
/// capture worker, without reading stale annotations from the PDF revision.
pub fn frame_text(items: &[Markup], bounds: Rect, pages: usize) -> Result<Vec<u8>, Error> {
    let mut update = IncrementalDocument::new();
    let mut fonts = crate::text::Embedded::default();
    let mut forms = Dictionary::new();
    let mut ops = String::new();
    let page = update.new_document.new_object_id();
    for (i, item) in items.iter().enumerate() {
        let annotation = crate::text::text_annotation(&mut update, &mut fonts, item, page, 0, pages, &mut Vec::new())?;
        let form = annotation.get(b"AP")?.as_dict()?.get(b"N")?.clone();
        forms.set(format!("T{i}"), form);
        ops.push_str(&format!("q /T{i} Do Q\n"));
    }
    let doc = &mut update.new_document;
    doc.version = "1.7".into();
    let contents = doc.add_object(Stream::new(Dictionary::new(), ops.into_bytes()));
    let root = doc.add_object(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)] });
    doc.set_object(page, dictionary! {
        "Type" => "Page", "Parent" => root, "Contents" => contents,
        "MediaBox" => reals([bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y]),
        "Resources" => dictionary! { "XObject" => forms },
    });
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    doc.trailer.set("Root", catalog);
    doc.prune_objects();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).map_err(|e| Error::Invalid(e.to_string()))?;
    Ok(bytes)
}

/// Native vector artwork shared by free-standing views and Markdown embeds.
pub(crate) fn drawing_form(update: &mut IncrementalDocument, art: &markup_model::markup::ClipArt, placement: [f64; 6]) -> Result<ObjectId, Error> {
    let drawing = Document::load_mem(&art.pdf)?;
    let &drawing_page = drawing.get_pages().get(&1).ok_or_else(|| Error::Invalid("a clip's drawing has no page".into()))?;
    let mut content = drawing.get_page_content(drawing_page);
    // lopdf adds a separator after every stream. Keep the interior ones,
    // but don't append a new trailing newline on each save/reopen cycle.
    if content.last() == Some(&b'\n') {
        content.pop();
    }
    let resources = drawing.get_dictionary(drawing_page)?.get(b"Resources").cloned().unwrap_or_else(|_| Dictionary::new().into());
    let mut copied = HashMap::new();
    let resources = copy_object(&drawing, &resources, &mut update.new_document, &mut copied);
    let mut form = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => reals(art.crop),
            "Matrix" => reals(placement),
            "Resources" => resources,
        },
        content,
    );
    let _ = form.compress();
    Ok(update.new_document.add_object(form))
}

fn clip_dictionary(m: &Markup, page: ObjectId, now_ms: i64, corners: &[markup_model::Pt], bounds: Rect, art: &markup_model::markup::ClipArt, form: ObjectId) -> Result<Dictionary, Error> {
    let created = m.meta.created_ms.unwrap_or(now_ms);
    // Crop and Source are additive: older readers can still use the BBox.
    let mut kpdf = dictionary! {
        "V" => 1, "Kind" => name(&kind_name(m.kind)), "Corners" => points(corners),
        "Crop" => reals(art.crop), "Source" => reals(art.size),
    };
    let texts = [("Name", Some(&m.meta.name)), ("Label", Some(&m.meta.label)), ("Group", m.extras.group.as_ref())];
    for (key, value) in texts {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            kpdf.set(key, text(v));
        }
    }
    if m.extras.z != 0.0 {
        kpdf.set("Z", real(m.extras.z));
    }
    kpdf.set("GeomHash", text(&geom_hash_hex(&m.geometry, None)));
    for (key, value) in &m.extras.raw_kpdf {
        if !kpdf.has(key) {
            kpdf.set(key.clone(), crate::values::from_raw(value));
        }
    }
    let mut d = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => reals([bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y]),
        "P" => page,
        "NM" => text(&m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm())),
        "T" => text(&m.meta.author),
        "Subj" => text(if m.meta.subject.is_empty() { "Clip" } else { &m.meta.subject }),
        "Contents" => text(&m.meta.label),
        "CreationDate" => pdf_date(created),
        "M" => pdf_date(m.meta.modified_ms.unwrap_or(now_ms)),
        // Printed.
        "F" => 4,
        "AP" => dictionary! { "N" => form },
        "KPDF" => kpdf,
    };
    for (key, value) in &m.extras.raw {
        if !d.has(key) {
            d.set(key.clone(), crate::values::from_raw(value));
        }
    }
    Ok(d)
}

pub(crate) fn kpdf(
    m: &Markup,
    result: &Result<markup_model::Quantities, markup_model::QuantityError>,
    scale_ref: Option<String>,
    scale: Option<&markup_model::Scale>,
) -> Dictionary {
    let mut k = dictionary! { "V" => 1, "Kind" => name(&kind_name(m.kind)) };
    if let Ok(q) = result {
        let mut cached = Dictionary::new();
        let fields = [("Length", q.length_m), ("Area", q.area_m2), ("Perim", q.perimeter_m), ("Volume", q.volume_m3)];
        for (key, value) in fields {
            if let Some(v) = value {
                cached.set(key, real(v));
            }
        }
        if !cached.is_empty() {
            cached.set("Unit", name("m"));
            k.set("Q", cached);
        }
    }
    if let Some(r) = scale_ref {
        k.set("ScaleRef", text(&r));
    }
    if m.scale_ref != ScaleRef::Page {
        k.set("Override", true);
    }
    if let Some(depth) = m.extras.depth_m {
        k.set("Depth", real(depth));
    }
    if let Some(slope) = m.extras.slope {
        k.set("Slope", reals([slope.rise, slope.run]));
    }
    if let Geometry::Polygon { holes, .. } = &m.geometry {
        if !holes.is_empty() {
            k.set("Holes", holes.iter().map(|h| points(h)).collect::<Vec<_>>());
        }
    }
    if let Geometry::Points { pts } = &m.geometry {
        k.set("Points", points(pts));
    }
    // A frame's or an oval's own corners: /Rect is only the box round them.
    if let (MarkupKind::Box | MarkupKind::Ellipse, Geometry::Polygon { pts, .. }) = (m.kind, &m.geometry) {
        k.set("Corners", points(pts));
    }
    // A circle's own box: /Rect is grown to hold the line's width and the
    // label, so reading the circle back off it would make it bigger every
    // time.
    if let Geometry::Ellipse { rect } = &m.geometry {
        k.set("Box", reals([rect.min.x, rect.min.y, rect.max.x, rect.max.y]));
    }
    let texts = [("Name", Some(&m.meta.name)), ("Label", Some(&m.meta.label)), ("Item", m.meta.item_code.as_ref()), ("Status", m.meta.status.as_ref()), ("Group", m.extras.group.as_ref())];
    for (key, value) in texts {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            k.set(key, text(v));
        }
    }
    if m.style.width_unit == WidthUnit::ScreenPixels {
        k.set("WidthUnit", name("Px"));
    }
    if m.style.label_size != markup_model::Style::default().label_size {
        k.set("LabelSize", real(m.style.label_size));
    }
    // The inside's own transparency and pattern: /CA is the whole
    // annotation's, so a fill fainter than its outline has nowhere standard to
    // go. Written only when they differ from the line, so a plain shape costs
    // nothing.
    if let Some(g) = m.style.gradient.as_ref().filter(|g| g.valid()) {
        if let Ok(json) = serde_json::to_string(g) { k.set("Gradient", text(&json)); }
    }
    if (m.style.fill_opacity - m.style.opacity).abs() > f32::EPSILON {
        k.set("FillOpacity", real(f64::from(m.style.fill_opacity)));
    }
    if m.style.pattern.is_ruled() {
        k.set("Pattern", name(m.style.pattern.label()));
    }
    // The label's and the ruling's own looks, each only where it isn't what
    // a markup has without one, as `read` takes them back.
    let plain = markup_model::Style::default();
    if let Some(colour) = m.style.label_colour {
        k.set("LabelColour", reals(colour.map(f64::from)));
    }
    if m.style.label_font != plain.label_font {
        k.set("LabelFont", name(m.style.label_font.label()));
    }
    if let Some(colour) = m.style.pattern_colour {
        k.set("PatternColour", reals(colour.map(f64::from)));
    }
    if (m.style.pattern_opacity - plain.pattern_opacity).abs() > f32::EPSILON {
        k.set("PatternOpacity", real(f64::from(m.style.pattern_opacity)));
    }
    if (m.style.pattern_size - plain.pattern_size).abs() > f64::EPSILON {
        k.set("PatternSize", real(m.style.pattern_size));
    }
    if !m.meta.custom.is_empty() {
        let custom: Dictionary = m
            .meta
            .custom
            .iter()
            .map(|(key, v)| {
                let value = match v {
                    MetaValue::Text(t) => text(t),
                    MetaValue::Number(n) => real(*n),
                    MetaValue::Bool(b) => Object::Boolean(*b),
                };
                (key.as_bytes().to_vec(), value)
            })
            .collect();
        k.set("Custom", custom);
    }
    // Only where it isn't the 0 a markup has without one.
    if m.extras.z != 0.0 {
        k.set("Z", real(m.extras.z));
    }
    k.set("GeomHash", text(&geom_hash_hex(&m.geometry, scale)));
    for (key, value) in &m.extras.raw_kpdf {
        if !k.has(key) && !curve::KEYS.contains(&key.as_slice()) {
            k.set(key.clone(), crate::values::from_raw(value));
        }
    }
    k
}

/// Changes to one page's `/Annots`. Explicit replacements (clips and measurements, or any
/// kind when restacking) use an existing slot; all other additions are appended.
#[derive(Default)]
struct AnnotationChanges<'a> {
    search: Vec<(String, ObjectId)>,
    removed: HashSet<&'a str>,
    added: Vec<Option<Object>>,
    replacements: HashMap<String, Option<usize>>,
}

impl AnnotationChanges<'_> {
    /// With `stacking`, Kinetic's own entries are then put in window order;
    /// a page with nothing else to change is only written if that moves one.
    fn apply(mut self, update: &mut IncrementalDocument, page: ObjectId, stacking: Option<&Stacking>) -> Result<(), Error> {
        let restack_only = self.search.is_empty() && self.removed.is_empty() && self.added.is_empty();
        if !restack_only {
            update.opt_clone_object_to_new_document(page)?;
            crate::markdown::search::apply(update, page, &self.removed, self.search)?;
        }
        let dict = object(update, page)?.as_dict()?;
        let own_object = dict.get(b"Annots").ok().and_then(|a| a.as_reference().ok());
        let entries: Vec<Object> = match own_object {
            Some(array) => object(update, array)?.as_array()?.clone(),
            None => match dict.get(b"Annots").and_then(Object::as_array) {
                Ok(entries) => entries.clone(),
                Err(_) if !dict.has(b"Annots") => Vec::new(),
                Err(_) if self.added.is_empty() => return Ok(()),
                Err(error) => return Err(error.into()),
            },
        };

        let names: Vec<_> = if self.removed.is_empty() {
            Vec::new()
        } else {
            entries.iter().map(|entry| annotation_name(update, entry).filter(|nm| self.removed.contains(nm.as_str()))).collect()
        };
        let drops_entries = names.iter().any(Option::is_some);
        let mut changed = drops_entries || !self.added.is_empty();
        let mut output = Vec::with_capacity(entries.len() + self.added.len());
        if drops_entries {
            let mut counts = HashMap::new();
            for name in names.iter().flatten().filter(|nm| self.replacements.contains_key(*nm)) {
                *counts.entry(name.as_str()).or_insert(0) += 1;
            }
            for (entry, name) in entries.into_iter().zip(&names) {
                match name.as_deref() {
                    None => output.push(entry),
                    // Ambiguous names keep the prior remove-then-append behavior.
                    Some(nm) if counts.get(nm) == Some(&1) => {
                        if let Some(Some(slot)) = self.replacements.get(nm) {
                            output.extend(self.added[*slot].take());
                        }
                    }
                    Some(_) => {}
                }
            }
        } else {
            output = entries;
        }
        output.extend(self.added.into_iter().flatten());
        if let Some(stacking) = stacking {
            changed |= stacking.restack(update, &mut output);
        }
        if !changed {
            return Ok(());
        }

        if restack_only {
            update.opt_clone_object_to_new_document(page)?;
        }
        match own_object {
            Some(array) => {
                update.opt_clone_object_to_new_document(array)?;
                *update.new_document.get_object_mut(array)? = Object::Array(output);
            }
            None => update.new_document.get_dictionary_mut(page)?.set("Annots", output),
        }
        Ok(())
    }
}

/// An object as the update stands: its new version if it has one.
fn object(update: &IncrementalDocument, id: ObjectId) -> Result<&Object, Error> {
    match update.new_document.get_object(id) {
        Ok(object) => Ok(object),
        Err(_) => Ok(update.get_prev_documents().get_object(id)?),
    }
}

/// An `/Annots` entry's dictionary, and the document its references resolve in.
fn entry_dict<'a>(update: &'a IncrementalDocument, entry: &'a Object) -> Option<(&'a Document, &'a Dictionary)> {
    let previous = update.get_prev_documents();
    match entry {
        Object::Reference(id) => match update.new_document.get_dictionary(*id) {
            Ok(dict) => Some((&update.new_document, dict)),
            Err(_) => Some((previous, previous.get_dictionary(*id).ok()?)),
        },
        _ => Some((previous, entry.as_dict().ok()?)),
    }
}

/// The layer a /KPDF dictionary puts its markup on, as `read` takes it.
fn layer_of(doc: &Document, kpdf: &Dictionary) -> LayerId {
    match read_text(doc, kpdf, b"LayerId").and_then(|nm| LayerId::from_nm(&nm)) {
        Some(id) => id,
        None => read_text(doc, kpdf, b"Layer").filter(|n| !n.is_empty()).map_or(LayerId::DEFAULT, |n| LayerId::from_name(&n)),
    }
}

/// The file's layers as `read` gives them: its optional content, then any
/// layer older files named only in text, in the order first met.
fn file_layers(doc: &Document) -> LayerStack {
    let mut stack = crate::layers::read(doc);
    for page in doc.get_pages().values() {
        let Some(annots) = doc.get_dictionary(*page).ok().and_then(|d| get(doc, d, b"Annots")).and_then(|a| a.as_array().ok()) else { continue };
        for entry in annots {
            let Some(kpdf) = resolve(doc, entry).and_then(|o| o.as_dict().ok()).and_then(|d| get(doc, d, b"KPDF")).and_then(|k| k.as_dict().ok()) else { continue };
            if read_text(doc, kpdf, b"LayerId").and_then(|nm| LayerId::from_nm(&nm)).is_some() { continue; }
            if let Some(named) = read_text(doc, kpdf, b"Layer").filter(|n| !n.is_empty()) {
                stack.insert(Layer::new(LayerId::from_name(&named), named));
            }
        }
    }
    stack
}

/// How the window stacks Kinetic's own markups (`LayerStack::stacking`): by
/// layer, then /KPDF /Z, then markup ID. Each annotation's place is read from
/// what it holds, except that markups written now use their exact `z`, which
/// the file keeps only as a 32-bit /Z.
struct Stacking {
    /// The layers being written, if they are; otherwise the file's, read once.
    given: Option<LayerStack>,
    file: OnceCell<LayerStack>,
    written: HashMap<MarkupId, (LayerId, f64)>,
    /// Whether `given` orders any two of the file's layers the other way.
    reranked: bool,
}

impl Stacking {
    fn new(doc: &Document, layers: Option<&LayerStack>, markups: &[&Markup]) -> Stacking {
        let file = OnceCell::new();
        let reranked = layers.is_some_and(|given| {
            let file = file.get_or_init(|| file_layers(doc));
            // Layers only one side has hold nothing the other stacks.
            let shared = |a: &LayerStack, b: &LayerStack| -> Vec<LayerId> {
                a.back_to_front().iter().copied().filter(|id| b.position(*id).is_some()).collect()
            };
            shared(given, file) != shared(file, given)
        });
        let written = markups.iter().filter(|m| m.extras.foreign_nm.is_none()).map(|m| (m.id, (m.layer, m.extras.z))).collect();
        Stacking { given: layers.cloned(), file, written, reranked }
    }

    fn layers(&self, doc: &Document) -> &LayerStack {
        self.given.as_ref().unwrap_or_else(|| self.file.get_or_init(|| file_layers(doc)))
    }

    /// Where an entry named `id` stacks, if it is one of Kinetic's markups.
    fn key(&self, update: &IncrementalDocument, entry: &Object, id: MarkupId) -> Option<(usize, f64, MarkupId)> {
        let (layer, z) = match self.written.get(&id) {
            Some(&written) => written,
            None => {
                // Without /KPDF it is not read as a markup, so not shown as one.
                let (doc, dict) = entry_dict(update, entry)?;
                let kpdf = get(doc, dict, b"KPDF")?.as_dict().ok()?;
                (layer_of(doc, kpdf), number(doc, kpdf, b"Z").unwrap_or(0.0))
            }
        };
        Some((self.layers(update.get_prev_documents()).rank(layer), z, id))
    }

    /// Reorders Kinetic's own entries among the slots they hold; says whether
    /// any moved. A markup ID the page names more than once stays put.
    fn restack(&self, update: &IncrementalDocument, entries: &mut [Object]) -> bool {
        let ids: Vec<Option<MarkupId>> = entries.iter().map(|e| annotation_name(update, e).and_then(|nm| MarkupId::from_nm(&nm))).collect();
        let mut counts: HashMap<MarkupId, usize> = HashMap::new();
        for id in ids.iter().flatten() {
            *counts.entry(*id).or_insert(0) += 1;
        }
        let keys: Vec<_> = entries.iter().zip(&ids).map(|(entry, id)| {
            id.filter(|id| counts[id] == 1).and_then(|id| self.key(update, entry, id))
        }).collect();
        let slots: Vec<usize> = (0..entries.len()).filter(|&i| keys[i].is_some()).collect();
        let mut order = slots.clone();
        order.sort_by(|&a, &b| {
            let (a, b) = (keys[a].unwrap(), keys[b].unwrap());
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2))
        });
        if order == slots {
            return false;
        }
        let moved: Vec<Object> = order.iter().map(|&i| entries[i].clone()).collect();
        for (&slot, entry) in slots.iter().zip(moved) {
            entries[slot] = entry;
        }
        true
    }
}

fn annotation_name(update: &IncrementalDocument, entry: &Object) -> Option<String> {
    let dict = match entry {
        Object::Reference(id) => update.new_document.get_dictionary(*id).ok().or_else(|| update.get_prev_documents().get_dictionary(*id).ok())?,
        _ => entry.as_dict().ok()?,
    };
    pdf_content::lopdf::decode_text_string(dict.get(b"NM").ok()?).ok()
}
