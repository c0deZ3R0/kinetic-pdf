//! Reads Kinetic PDF markups, Markdown links, groups and viewports, plus standard ISO dimension
//! annotations from other PDF readers. Private curves are restored only
//! while their sampled polygon, polyline, or ink fallback is intact. Clips
//! recover their whole source from the stamp, keeping the crop reversible.
//! Count centres are independent of their validated private marker style.
//! Stacking rank comes from /KPDF /ZOrder, or an older file's real /Z (`zorder`).
//!
//! PATH: crates/pdf-io/src/read.rs
//! CONSUMED BY: Kinetic PDF's document loaders and PDF persistence tests

use std::collections::HashMap;

use markup_model::hash::geom_hash_hex;
use markup_model::markup::{Extras, FillPattern, MarkupMeta, MetaValue, RawValue, Style, WidthUnit};
use markup_model::{ClipArt, Geometry, LabelFont, LayerId, LayerStack, Markup, MarkupGroupId, MarkupId, MarkupKind, PageIndex, Pt, Rect, ScaleId, ScaleRef, ScaleStore, Slope, Viewport, ViewportId, ZOrder};
use pdf_content::lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::{count, curve};
use crate::measure::read_measure;
use crate::values::{get, number, numbers, parse_pdf_date, read_name, read_points, read_text, resolve, to_raw, unknown_entries};
use crate::write::kind_name;
use crate::Error;

/// What was read.
#[derive(Default)]
pub struct Read {
    pub markups: Vec<Markup>,
    pub scales: ScaleStore,
    /// The layers, bottom first: those the file records, then any its
    /// markups name that it doesn't.
    pub layers: LayerStack,
    /// Measurement annotations that couldn't be read, and why.
    pub skipped: Vec<(PageIndex, String)>,
}

/// Annotation keys this reads into the model. Everything else is kept in
/// `Extras::raw`. /P and /Parent aren't kept, since they point into this file.
const ANNOT_KEYS: &[&[u8]] = &[
    b"Type", b"Subtype", b"IT", b"Rect", b"P", b"Parent", b"NM", b"T", b"Subj", b"Contents", b"CreationDate", b"M", b"F", b"C", b"IC", b"CA", b"BS",
    b"AP", b"L", b"Vertices", b"Measure", b"KPDF", b"InkList",
    // A text box's, which are written afresh from it every time.
    b"DA", b"DS", b"RC", b"RD", b"CL", b"LE",
];

const KPDF_KEYS: &[&[u8]] = &[
    b"V", b"Kind", b"Q", b"ScaleRef", b"Override", b"Depth", b"Slope", b"Holes", b"Points", b"Box", b"Name", b"Label", b"Item", b"Status", b"Layer", b"Group",
    b"WidthUnit", b"LabelSize", b"LabelColour", b"LabelFont", b"Custom", b"GeomHash", b"FillOpacity", b"Gradient", b"Pattern", b"PatternColour", b"PatternOpacity", b"PatternSize",
    b"Corners", b"Crop", b"Source", b"Text", b"Z", b"ZOrder", b"LayerId", b"GroupId", b"GroupName", b"GroupAngle",
    count::KEY, curve::ANCHORS, curve::CONTROLS, curve::HOLES, curve::VERTICES_HASH,
];

/// Scales already read, by the object or contents they came from.
#[derive(Default)]
struct Scales {
    store: ScaleStore,
    by_object: HashMap<ObjectId, ScaleId>,
}

impl Scales {
    /// The scale for a /Measure entry, read once per object, and merged with
    /// an identical scale read before.
    fn of(&mut self, doc: &Document, entry: &Object) -> Result<ScaleId, Error> {
        let object = entry.as_reference().ok();
        if let Some(id) = object.and_then(|o| self.by_object.get(&o)) {
            return Ok(*id);
        }
        let dict = resolve(doc, entry).and_then(|o| o.as_dict().ok()).ok_or_else(|| Error::Invalid("/Measure isn't a dictionary".into()))?;
        let scale = read_measure(doc, dict)?;
        let id = match self.store.scale(scale.id) {
            Some(_) => scale.id,
            None => match self.store.find_same(&scale) {
                // A copy of a /Measure written per annotation, as some programs do.
                Some(same) if object.is_none() => same,
                _ => {
                    let id = scale.id;
                    self.store.set_scale(scale);
                    id
                }
            },
        };
        if let Some(o) = object {
            self.by_object.insert(o, id);
        }
        Ok(id)
    }
}

/// The page's crop box, or media box, inherited from its parents if need be.
pub(crate) fn page_box(doc: &Document, page: ObjectId) -> Option<Rect> {
    let mut id = Some(page);
    let mut seen = 0;
    for key in [b"CropBox".as_slice(), b"MediaBox"] {
        while let Some(current) = id {
            let dict = doc.get_dictionary(current).ok()?;
            if let Some(v) = dict.get(key).ok().and_then(|o| numbers(doc, o)).filter(|v| v.len() == 4) {
                return Some(Rect::from_corners(Pt::new(v[0], v[1]), Pt::new(v[2], v[3])));
            }
            id = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
            seen += 1;
            if seen > 64 {
                return None;
            }
        }
        id = Some(page);
    }
    None
}

pub fn read(doc: &Document) -> Read {
    let mut scales = Scales::default();
    let mut read = Read::default();
    let mut legacy: Vec<(LayerId, String)> = Vec::new();
    for (&number, &page_id) in &doc.get_pages() {
        let page = number - 1;
        let Ok(page_dict) = doc.get_dictionary(page_id) else { continue };
        let crop = page_box(doc, page_id);
        if let Some(vps) = get(doc, page_dict, b"VP").and_then(|o| o.as_array().ok()) {
            for entry in vps {
                let Some(dict) = resolve(doc, entry).and_then(|o| o.as_dict().ok()) else { continue };
                // Only viewports this app wrote. Another program's /VP carries
                // its own idea of what the page measures at -- often a bare
                // factor with no unit we can read -- and taking it would
                // override the scale the user set. Foreign viewports stay in
                // the file untouched; we just don't measure by them.
                if !ours_viewport(doc, dict) {
                    continue;
                }
                match viewport(doc, &mut scales, page, crop, dict) {
                    Ok(v) => {
                        scales.store.set_viewport(v);
                    }
                    Err(e) => read.skipped.push((page, format!("viewport: {e}"))),
                }
            }
        }
        let Some(annots) = get(doc, page_dict, b"Annots").and_then(|o| o.as_array().ok()) else { continue };
        for entry in annots {
            let Some(dict) = resolve(doc, entry).and_then(|o| o.as_dict().ok()) else { continue };
            if !is_measurement(doc, dict) {
                continue;
            }
            match markup(doc, &mut scales, &mut legacy, page, dict) {
                Ok(m) => read.markups.push(m),
                Err(e) => read.skipped.push((page, e.to_string())),
            }
        }
    }
    read.scales = scales.store;
    let mut layers = crate::layers::read(doc);
    for (id, name) in legacy {
        layers.insert(markup_model::Layer::new(id, name));
    }
    read.layers = layers;
    // Now every viewport is known, a markup whose /Measure is the one its page
    // would give it follows the page; hashes are checked against that scale.
    let catalog = crate::layers::Catalog::of(doc);
    for m in &mut read.markups {
        // Our own /OC is fully represented by `layer` and regenerated on write.
        // Keep foreign optional-content relationships opaque instead.
        if let Some(RawValue::Reference(n, g)) = m.extras.raw.get(b"OC".as_slice()) {
            if catalog.as_ref().and_then(|c| c.groups().get(&m.layer)) == Some(&(*n, *g)) {
                m.extras.raw.remove(b"OC".as_slice());
            }
        }
        settle(&read.scales, m);
    }
    markup_model::story::restore(&mut read.markups);
    read
}

/// A viewport this app wrote, told by the /NM written on every one.
/// `ViewportId::from_nm` takes only the exact form we write, so another
/// program's /NM is never mistaken for one of ours.
fn ours_viewport(doc: &Document, dict: &Dictionary) -> bool {
    read_text(doc, dict, b"NM").and_then(|nm| ViewportId::from_nm(&nm)).is_some()
}

fn viewport(doc: &Document, scales: &mut Scales, page: PageIndex, crop: Option<Rect>, dict: &Dictionary) -> Result<Viewport, Error> {
    let bbox = dict.get(b"BBox").ok().and_then(|o| numbers(doc, o)).filter(|v| v.len() == 4).ok_or_else(|| Error::Invalid("no /BBox".into()))?;
    let bbox = Rect::from_corners(Pt::new(bbox[0], bbox[1]), Pt::new(bbox[2], bbox[3]));
    let scale = scales.of(doc, dict.get(b"Measure").map_err(|_| Error::Invalid("no /Measure".into()))?)?;
    let ours = get(doc, dict, b"KPDF").and_then(|o| o.as_dict().ok());
    let whole_page = match ours.and_then(|k| get(doc, k, b"WholePage")) {
        Some(flag) => flag.as_bool().unwrap_or(false),
        None => crop.is_some_and(|c| bbox.expand(0.5).contains_rect(&c)),
    };
    Ok(Viewport {
        id: read_text(doc, dict, b"NM").and_then(|nm| ViewportId::from_nm(&nm)).unwrap_or_default(),
        page,
        bbox,
        name: read_text(doc, dict, b"Name").unwrap_or_default(),
        scale,
        whole_page,
    })
}

fn is_measurement(doc: &Document, dict: &Dictionary) -> bool {
    // Ours say so; anything else has to carry a standard measurement intent.
    dict.has(b"KPDF") || matches!(read_name(doc, dict, b"IT"), Some(b"LineDimension" | b"PolyLineDimension" | b"PolygonDimension"))
}

fn kind_from(doc: &Document, dict: &Dictionary, kpdf: Option<&Dictionary>) -> Option<MarkupKind> {
    use MarkupKind::*;
    if let Some(kind) = kpdf.and_then(|k| read_name(doc, k, b"Kind")) {
        let all = [Length, Polylength, Area, Perimeter, Count, Angle, Radius, Diameter, Volume, Text, Cloud, Highlight, Pen, Box, Ellipse, Polygon, Line, Arrow, Clip];
        return all.into_iter().find(|k| kind_name(*k).as_bytes() == kind);
    }
    match read_name(doc, dict, b"IT")? {
        b"LineDimension" => Some(Length),
        b"PolyLineDimension" => Some(Polylength),
        b"PolygonDimension" => Some(Area),
        _ => None,
    }
}

fn colour(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<[f32; 3]> {
    let v = dict.get(key).ok().and_then(|o| numbers(doc, o))?;
    match v[..] {
        [r, g, b] => Some([r as f32, g as f32, b as f32]),
        [grey] => Some([grey as f32; 3]),
        _ => None,
    }
}

fn open_path_geometry(doc: &Document, dict: &Dictionary, kpdf: Option<&Dictionary>, kind: MarkupKind) -> Result<Geometry, Error> {
    let points_of = |key: &[u8]| dict.get(key).ok().and_then(|o| read_points(doc, o));
    let has_private_path = kpdf.is_some_and(curve::present);
    let is_polyline = read_name(doc, dict, b"Subtype") == Some(b"PolyLine");
    if has_private_path || (is_polyline && kind != MarkupKind::Polylength) {
        if let Some(pts) = dict.get(b"Vertices").ok().and_then(|o| curve::read_vertices(doc, o, 2)) {
            let fallback = Geometry::Polyline { pts };
            return Ok(kpdf.filter(|_| is_polyline).and_then(|k| curve::read(doc, k, &fallback)).unwrap_or(fallback));
        }
        if kind == MarkupKind::Polylength {
            return Err(Error::Invalid("a curved path without usable /Vertices".into()));
        }
    }
    // Straight legacy annotations, or an old-reader /L left alongside a
    // damaged /PolyLine annotation's unusable /Vertices.
    if kind == MarkupKind::Polylength {
        return Ok(Geometry::Polyline { pts: points_of(b"Vertices").ok_or_else(|| Error::Invalid("no /Vertices".into()))? });
    }
    match points_of(b"L").as_deref() {
        Some([a, b, ..]) if !(has_private_path || is_polyline) || curve::valid_vertices(&[*a, *b], 2) => Ok(Geometry::Line { a: *a, b: *b }),
        _ => Err(Error::Invalid(format!("a {kind:?} without usable /L"))),
    }
}

/// Keep the usable sampled rings or strokes, but don't trust exact curve
/// metadata if any samples are malformed or missing from a present array.
fn sampled_arrays(doc: &Document, dict: &Dictionary, key: &[u8], min: usize) -> (Vec<Vec<Pt>>, bool) {
    if !dict.has(key) {
        return (Vec::new(), true);
    }
    let Some(entries) = get(doc, dict, key).and_then(|o| o.as_array().ok()) else { return (Vec::new(), false) };
    let arrays: Vec<_> = entries.iter().filter_map(|o| curve::read_vertices(doc, o, min)).collect();
    let complete = arrays.len() == entries.len();
    (arrays, complete)
}

fn polygon_geometry(doc: &Document, dict: &Dictionary, kpdf: Option<&Dictionary>) -> Result<Geometry, Error> {
    let vertices = dict.get(b"Vertices").map_err(|_| Error::Invalid("no /Vertices".into()))?;
    if let Some(kpdf) = kpdf.filter(|k| curve::present(k)) {
        let pts = curve::read_vertices(doc, vertices, 3).ok_or_else(|| Error::Invalid("a curved polygon without usable /Vertices".into()))?;
        let (holes, complete) = sampled_arrays(doc, kpdf, b"Holes", 3);
        let fallback = Geometry::Polygon { pts, holes };
        if complete && read_name(doc, dict, b"Subtype") == Some(b"Polygon") {
            if let Some(geometry) = curve::read(doc, kpdf, &fallback) {
                return Ok(geometry);
            }
        }
        return Ok(fallback);
    }
    let holes = kpdf
        .and_then(|k| get(doc, k, b"Holes"))
        .and_then(|o| o.as_array().ok())
        .map(|rings| rings.iter().filter_map(|r| read_points(doc, r)).collect())
        .unwrap_or_default();
    Ok(Geometry::Polygon { pts: read_points(doc, vertices).ok_or_else(|| Error::Invalid("no /Vertices".into()))?, holes })
}

fn ink_geometry(doc: &Document, dict: &Dictionary, kpdf: Option<&Dictionary>) -> Result<Geometry, Error> {
    if let Some(kpdf) = kpdf.filter(|k| curve::present(k)) {
        let (strokes, complete) = sampled_arrays(doc, dict, b"InkList", 1);
        let single_path = complete && matches!(strokes.as_slice(), [stroke] if stroke.len() >= 2);
        if strokes.is_empty() {
            return Err(Error::Invalid("a curved pen stroke without usable /InkList".into()));
        }
        let fallback = Geometry::Ink { strokes };
        if single_path && read_name(doc, dict, b"Subtype") == Some(b"Ink") {
            if let Some(geometry) = curve::read(doc, kpdf, &fallback) {
                return Ok(geometry);
            }
        }
        return Ok(fallback);
    }
    let strokes: Vec<Vec<Pt>> =
        get(doc, dict, b"InkList").and_then(|o| o.as_array().ok()).map(|a| a.iter().filter_map(|s| read_points(doc, s)).collect()).unwrap_or_default();
    if strokes.is_empty() {
        return Err(Error::Invalid("a pen stroke without /InkList".into()));
    }
    Ok(Geometry::Ink { strokes })
}

fn markup(doc: &Document, scales: &mut Scales, legacy: &mut Vec<(LayerId, String)>, page: PageIndex, dict: &Dictionary) -> Result<Markup, Error> {
    let kpdf = get(doc, dict, b"KPDF").and_then(|o| o.as_dict().ok());
    let kind = kind_from(doc, dict, kpdf).ok_or_else(|| Error::Unsupported("a markup kind this doesn't know".into()))?;
    let points_of = |key: &[u8]| dict.get(key).ok().and_then(|o| read_points(doc, o));
    let geometry = match kind {
        MarkupKind::Length | MarkupKind::Polylength | MarkupKind::Line | MarkupKind::Arrow => open_path_geometry(doc, dict, kpdf, kind)?,
        MarkupKind::Polygon | MarkupKind::Area | MarkupKind::Perimeter | MarkupKind::Volume => polygon_geometry(doc, dict, kpdf)?,
        MarkupKind::Count => {
            // A count's marks are its own, in /KPDF; /Vertices carries them too
            // for anything that only knows the standard.
            let marks = kpdf.and_then(|k| k.get(b"Points").ok()).and_then(|o| read_points(doc, o));
            Geometry::Points { pts: marks.or_else(|| points_of(b"Vertices")).unwrap_or_default() }
        }
        MarkupKind::Angle => Geometry::Polyline { pts: points_of(b"Vertices").ok_or_else(|| Error::Invalid("no /Vertices".into()))? },
        MarkupKind::Radius | MarkupKind::Diameter => {
            // Our own box before the annotation's, which is grown to hold the
            // line's width and the label.
            let box_ = kpdf.and_then(|k| k.get(b"Box").ok()).and_then(|o| numbers(doc, o)).and_then(|v| match v[..] {
                [x1, y1, x2, y2] => Some(Rect::from_corners(Pt::new(x1, y1), Pt::new(x2, y2))),
                _ => None,
            });
            match (points_of(b"L"), points_of(b"Vertices"), box_.or_else(|| rect_of(doc, dict))) {
                (Some(line), _, _) if line.len() >= 2 => Geometry::Line { a: line[0], b: line[1] },
                (_, Some(pts), _) if !pts.is_empty() => Geometry::Polyline { pts },
                (_, _, Some(rect)) => Geometry::Ellipse { rect },
                _ => return Err(Error::Invalid("a radius or diameter without a shape".into())),
            }
        }
        // A clip's corners, the drawing's bottom left first: /Rect is only
        // the box around them, which says nothing of which way up it is.
        MarkupKind::Clip => match kpdf.and_then(|k| k.get(b"Corners").ok()).and_then(|o| read_points(doc, o)) {
            Some(pts) if pts.len() == 4 => Geometry::Polygon { pts, holes: Vec::new() },
            _ => return Err(Error::Invalid("a clip without its corners".into())),
        },
        // A text box's corners, as a clip's: its text's bottom left first.
        MarkupKind::Text => match kpdf.and_then(|k| k.get(b"Corners").ok()).and_then(|o| read_points(doc, o)) {
            Some(pts) if pts.len() == 4 => Geometry::Polygon { pts, holes: Vec::new() },
            _ => return Err(Error::Invalid("a text box without its corners".into())),
        },
        // Shapes drawn on the page. A frame's or an oval's corners are its
        // own, in /KPDF: /Rect is only the box round them, and grown to hold
        // the line's width.
        MarkupKind::Box | MarkupKind::Ellipse => match kpdf.and_then(|k| k.get(b"Corners").ok()).and_then(|o| read_points(doc, o)) {
            Some(pts) if pts.len() == 4 => Geometry::Polygon { pts, holes: Vec::new() },
            _ => return Err(Error::Invalid("a frame or oval without its corners".into())),
        },
        MarkupKind::Pen => ink_geometry(doc, dict, kpdf)?,
        other => return Err(Error::Unsupported(format!("reading {other:?} markups"))),
    };
    let clip = match kind {
        MarkupKind::Clip => Some(clip_art(doc, dict, kpdf).ok_or_else(|| Error::Invalid("a clip whose drawing couldn't be read".into()))?),
        _ => None,
    };
    // A text box's words and formats, as they were typed.
    let words = match kind {
        MarkupKind::Text => {
            let json = kpdf.and_then(|k| read_text(doc, k, b"Text")).ok_or_else(|| Error::Invalid("a text box without its text".into()))?;
            let words = serde_json::from_str(&json).map_err(|e| Error::Invalid(format!("a text box's text: {e}")))?;
            // Fonts this machine hasn't got are set in the file's own copies,
            // not a stand-in, so the box looks as it did and saves the same.
            let fonts = text_layout::catalogue();
            for font in text_box_fonts(doc, dict, |family, bold, italic| !fonts.knows(family, bold, italic)) {
                fonts.take_in(&font.family, font.bold, font.italic, &font.postscript, font.data);
            }
            Some(words)
        }
        _ => None,
    };

    let nm = read_text(doc, dict, b"NM");
    let missing_pdf_name = nm.is_none();
    let (id, foreign_nm) = match nm.as_deref().and_then(MarkupId::from_nm) {
        Some(id) => (id, None),
        None => (MarkupId::new(), nm),
    };
    let scale_ref = match dict.get(b"Measure") {
        Ok(entry) => ScaleRef::Override(scales.of(doc, entry)?),
        Err(_) => ScaleRef::Page,
    };
    let text_of = |key: &[u8]| kpdf.and_then(|k| read_text(doc, k, key));
    let style_default = Style::default();
    let border = get(doc, dict, b"BS").and_then(|o| o.as_dict().ok());
    let width = border.and_then(|b| number(doc, b, b"W")).unwrap_or(1.0);
    let style = Style {
        stroke: colour(doc, dict, b"C").unwrap_or(style_default.stroke),
        fill: colour(doc, dict, b"IC"),
        opacity: number(doc, dict, b"CA").map_or(1.0, |v| v as f32),
        // The inside's own transparency and pattern have no place in the
        // standard annotation, so they live in /KPDF. A file without them
        // fills as solidly as its line does, which is how it looked.
        gradient: kpdf.and_then(|k| read_text(doc, k, b"Gradient")).filter(|s| s.len() <= 4096)
            .and_then(|s| serde_json::from_str::<markup_model::markup::Gradient>(&s).ok()).filter(|g| g.valid()),
        fill_opacity: kpdf
            .and_then(|k| number(doc, k, b"FillOpacity"))
            .map_or_else(|| number(doc, dict, b"CA").map_or(1.0, |v| v as f32), |v| v as f32),
        pattern: kpdf
            .and_then(|k| read_name(doc, k, b"Pattern"))
            .and_then(|name| FillPattern::ALL.into_iter().find(|p| p.label().as_bytes() == name))
            .unwrap_or_default(),
        pattern_colour: kpdf.and_then(|k| colour(doc, k, b"PatternColour")),
        pattern_opacity: kpdf.and_then(|k| number(doc, k, b"PatternOpacity")).map_or(1.0, |v| v as f32),
        pattern_size: kpdf.and_then(|k| number(doc, k, b"PatternSize")).unwrap_or(style_default.pattern_size),
        width,
        width_unit: if kpdf.and_then(|k| read_name(doc, k, b"WidthUnit")) == Some(b"Px") { WidthUnit::ScreenPixels } else { WidthUnit::Points },
        dash: border.and_then(|b| b.get(b"D").ok()).and_then(|d| numbers(doc, d)).unwrap_or_default(),
        label_size: kpdf.and_then(|k| number(doc, k, b"LabelSize")).unwrap_or(style_default.label_size),
        label_colour: kpdf.and_then(|k| colour(doc, k, b"LabelColour")),
        label_font: kpdf
            .and_then(|k| read_name(doc, k, b"LabelFont"))
            .and_then(|name| LabelFont::ALL.into_iter().find(|f| f.label().as_bytes() == name))
            .unwrap_or_default(),
        count_marker: if kind == MarkupKind::Count { kpdf.and_then(|k| count::read(doc, k, width)) } else { None },
    };
    let custom = kpdf
        .and_then(|k| get(doc, k, b"Custom"))
        .and_then(|o| o.as_dict().ok())
        .map(|c| {
            c.iter()
                .filter_map(|(key, v)| {
                    let value = match resolve(doc, v)? {
                        Object::Boolean(b) => MetaValue::Bool(*b),
                        Object::Integer(_) | Object::Real(_) => MetaValue::Number(crate::values::number_of(doc, v)?),
                        s @ Object::String(..) => MetaValue::Text(pdf_content::lopdf::decode_text_string(s).ok()?),
                        _ => return None,
                    };
                    Some((String::from_utf8_lossy(key).into_owned(), value))
                })
                .collect()
        })
        .unwrap_or_default();
    let date = |key: &[u8]| read_text(doc, dict, key).and_then(|d| parse_pdf_date(&d));
    let meta = MarkupMeta {
        name: text_of(b"Name").unwrap_or_default(),
        label: text_of(b"Label").unwrap_or_default(),
        subject: read_text(doc, dict, b"Subj").unwrap_or_default(),
        author: read_text(doc, dict, b"T").unwrap_or_default(),
        created_ms: date(b"CreationDate"),
        modified_ms: date(b"M"),
        status: text_of(b"Status"),
        item_code: text_of(b"Item"),
        custom,
    };
    let slope = kpdf.and_then(|k| k.get(b"Slope").ok()).and_then(|o| numbers(doc, o)).and_then(|v| match v[..] {
        [rise, run] => Some(Slope { rise, run }),
        _ => None,
    });
    let mut raw_kpdf = kpdf.map(|k| unknown_entries(k, KPDF_KEYS)).unwrap_or_default();
    if style.count_marker.is_none() {
        if let Some(raw) = kpdf.and_then(|k| k.get(count::KEY).ok()).and_then(count::keep_raw) {
            raw_kpdf.insert(count::KEY.to_vec(), raw);
        }
    }
    // Kept for `settle`, which takes them out again: they aren't unknown keys.
    for key in [b"GeomHash".as_slice(), b"Override"] {
        if let Some(value) = kpdf.and_then(|k| k.get(key).ok()) {
            raw_kpdf.insert(key.to_vec(), to_raw(value));
        }
    }
    let extras = Extras {
        depth_m: kpdf.and_then(|k| number(doc, k, b"Depth")),
        slope,
        group: text_of(b"Group"),
        z: kpdf.map_or(ZOrder(0), |k| crate::zorder::read(doc, k)),
        foreign_nm,
        missing_pdf_name,
        changed_externally: false,
        raw: unknown_entries(dict, ANNOT_KEYS),
        raw_kpdf,
        embedded_frames: None,
        clip,
        text: words,
    };
    // Our own layer ID if it has one; failing that, the name older files kept
    // in text, which stands for the same layer every time it is read.
    let layer = match text_of(b"LayerId").and_then(|nm| LayerId::from_nm(&nm)) {
        Some(id) => id,
        None => match text_of(b"Layer").filter(|n| !n.is_empty()) {
            Some(named) => {
                let id = LayerId::from_name(&named);
                legacy.push((id, named));
                id
            }
            None => LayerId::DEFAULT,
        },
    };
    let group_id = text_of(b"GroupId").and_then(|nm| MarkupGroupId::from_nm(&nm));
    let (group_name, group_angle) = if group_id.is_some() {
        let name = text_of(b"GroupName").unwrap_or_default();
        let angle = kpdf.and_then(|k| number(doc, k, b"GroupAngle")).filter(|angle| angle.is_finite()).unwrap_or_default();
        (name, angle)
    } else {
        (String::new(), 0.0)
    };
    Ok(Markup { id, page, kind, geometry, style, meta, layer, group_id, group_name, group_angle, scale_ref, extras })
}

/// A face a text box's appearance is set in, as the file carries it.
#[derive(Clone, Debug)]
pub struct CarriedFont {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub postscript: String,
    /// The whole font program.
    pub data: Vec<u8>,
}

/// The faces the text box annotation `dict` is set in, as its appearance
/// embeds them -- those that say which family and face they are, as this
/// app's do. `wanted` says which to read the programs of, by family, bold
/// and italic: they can be large.
pub fn text_box_fonts(doc: &Document, dict: &Dictionary, wanted: impl Fn(&str, bool, bool) -> bool) -> Vec<CarriedFont> {
    let fonts = (|| {
        let appearance = get(doc, dict, b"AP")?.as_dict().ok()?;
        let form = resolve(doc, appearance.get(b"N").ok()?)?.as_stream().ok()?;
        let resources = resolve(doc, form.dict.get(b"Resources").ok()?)?.as_dict().ok()?;
        get(doc, resources, b"Font")?.as_dict().ok()
    })();
    let mut carried = Vec::new();
    for (_, font) in fonts.into_iter().flat_map(|f| f.iter()) {
        let descriptor = (|| {
            let font = resolve(doc, font)?.as_dict().ok()?;
            let cid = resolve(doc, get(doc, font, b"DescendantFonts")?.as_array().ok()?.first()?)?.as_dict().ok()?;
            get(doc, cid, b"FontDescriptor")?.as_dict().ok()
        })();
        let Some(descriptor) = descriptor else { continue };
        let Some(family) = read_text(doc, descriptor, b"FontFamily") else { continue };
        let bold = number(doc, descriptor, b"FontWeight").is_some_and(|w| w >= 600.0);
        let italic = number(doc, descriptor, b"Flags").is_some_and(|f| (f as i64) & 64 != 0);
        if !wanted(&family, bold, italic) {
            continue;
        }
        let program = get(doc, descriptor, b"FontFile2").or_else(|| get(doc, descriptor, b"FontFile3")).and_then(|p| p.as_stream().ok());
        let Some(program) = program else { continue };
        let postscript = read_name(doc, descriptor, b"FontName").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
        let data = program.decompressed_content().unwrap_or_else(|_| program.content.clone());
        carried.push(CarriedFont { family, bold, italic, postscript, data });
    }
    carried
}

/// The clip's full source and crop, if the private metadata is usable.
fn clip_source(doc: &Document, kpdf: &Dictionary) -> Option<([f64; 2], [f64; 4])> {
    let size: [f64; 2] = numbers(doc, kpdf.get(b"Source").ok()?)?.try_into().ok()?;
    let crop @ [left, bottom, right, top]: [f64; 4] = numbers(doc, kpdf.get(b"Crop").ok()?)?.try_into().ok()?;
    let [width, height] = size;
    (size.into_iter().chain(crop).all(f64::is_finite)
        && 0.0 <= left && left < right && right <= width
        && 0.0 <= bottom && bottom < top && top <= height).then_some((size, crop))
}

/// A clip's drawing, taken back out of its stamp's appearance into a PDF of
/// its own, as it was carried before it was placed.
fn clip_art(doc: &Document, dict: &Dictionary, kpdf: Option<&Dictionary>) -> Option<ClipArt> {
    let appearance = get(doc, dict, b"AP")?.as_dict().ok()?;
    let form = resolve(doc, appearance.get(b"N").ok()?)?.as_stream().ok()?;
    let [left, bottom, right, top] = form.dict.get(b"BBox").ok().and_then(|b| numbers(doc, b))?[..] else { return None };
    let mut content = form.decompressed_content().unwrap_or_else(|_| form.content.clone());
    let (size, crop) = if let Some(source) = kpdf.and_then(|k| clip_source(doc, k)) {
        source
    } else {
        let size = [(right - left).abs(), (top - bottom).abs()];
        if !(size[0] > 0.0 && size[1] > 0.0) {
            return None;
        }
        // Legacy clips use the BBox as the source. Move its origin to zero.
        if left != 0.0 || bottom != 0.0 {
            let mut moved = format!("1 0 0 1 {} {} cm\n", -left.min(right), -bottom.min(top)).into_bytes();
            moved.append(&mut content);
            content = moved;
        }
        (size, [0.0, 0.0, size[0], size[1]])
    };
    let mut drawing = Document::with_version("1.7");
    let resources = form.dict.get(b"Resources").cloned().unwrap_or_else(|_| Dictionary::new().into());
    let resources = crate::write::copy_object(doc, &resources, &mut drawing, &mut HashMap::new());
    let mut stream = Stream::new(Dictionary::new(), content);
    let _ = stream.compress();
    let content = drawing.add_object(stream);
    let pages = drawing.new_object_id();
    let page = drawing.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => crate::values::reals([0.0, 0.0, size[0], size[1]]),
        "Resources" => resources,
        "Contents" => content,
    });
    drawing.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }));
    let catalog = drawing.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    drawing.trailer.set("Root", catalog);
    let mut pdf = Vec::new();
    drawing.save_to(&mut pdf).ok()?;
    let mut art = ClipArt::new(pdf, size);
    art.crop = crop;
    Some(art)
}

/// Turns an override that matches what the page gives into following the
/// page, and flags a markup whose geometry no longer matches its hash.
fn settle(scales: &ScaleStore, m: &mut Markup) {
    let chosen = m.extras.raw_kpdf.remove(b"Override".as_slice()) == Some(markup_model::markup::RawValue::Bool(true));
    if let (ScaleRef::Override(id), false) = (m.scale_ref, chosen) {
        let from_page = scales.resolve(m.page, m.geometry.first_point(), ScaleRef::Page).map(|(s, _)| s.id);
        if from_page == Some(id) {
            m.scale_ref = ScaleRef::Page;
        }
    }
    if let Some(markup_model::markup::RawValue::String(hash)) = m.extras.raw_kpdf.remove(b"GeomHash".as_slice()) {
        // Clips are stamped independently of any scale on the sheet.
        let scale = if m.kind == MarkupKind::Clip { None } else { scales.resolve(m.page, m.geometry.first_point(), m.scale_ref).map(|(s, _)| s) };
        m.extras.changed_externally = hash != geom_hash_hex(&m.geometry, scale).into_bytes();
    }
}

/// An annotation's /Rect as a box in user space.
pub(crate) fn rect_of(doc: &Document, dict: &Dictionary) -> Option<Rect> {
    let v = dict.get(b"Rect").ok().and_then(|o| numbers(doc, o))?;
    match v[..] {
        [x1, y1, x2, y2] => Some(Rect::from_corners(Pt::new(x1, y1), Pt::new(x2, y2))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::{real, text};
    use pdf_content::lopdf::dictionary;

    /// A page carrying `vps` as its /VP array.
    fn doc_with_viewports(vps: Vec<Object>) -> Document {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1684.into(), 2384.into()],
            "VP" => vps,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc
    }

    fn viewport_entry(nm: Option<&str>, unit: &str, factor: f64) -> Object {
        let measure = dictionary! {
            "Type" => "Measure", "Subtype" => "RL",
            "X" => vec![Object::Dictionary(dictionary! { "U" => text(unit), "C" => real(factor) })],
            "D" => vec![Object::Dictionary(dictionary! { "U" => text(unit), "C" => real(1.0) })],
        };
        let mut entry = dictionary! {
            "Type" => "Viewport",
            "BBox" => vec![0.into(), 0.into(), 1684.into(), 2384.into()],
            "Measure" => measure,
        };
        if let Some(nm) = nm {
            entry.set("NM", text(nm));
        }
        Object::Dictionary(entry)
    }

    /// Another program's viewports -- including the unitless ones a CAD plot
    /// writes, whose /U is a bare space -- are passed over silently, so they
    /// neither override the scale the user sets nor get counted as damaged.
    #[test]
    fn foreign_viewports_are_ignored_not_skipped() {
        let doc = doc_with_viewports(vec![viewport_entry(None, " ", 0.35279), viewport_entry(None, " ", 0.52911)]);
        let read = read(&doc);
        assert!(read.skipped.is_empty(), "foreign viewports must not be reported as unreadable: {:?}", read.skipped);
        assert_eq!(read.scales.viewports(0).len(), 0, "a foreign viewport must not give the page a scale");
    }

    /// A viewport we wrote is still read back in full.
    #[test]
    fn our_own_viewports_are_still_read() {
        let nm = ViewportId::new().to_nm();
        let doc = doc_with_viewports(vec![viewport_entry(Some(&nm), "mm", 1.0)]);
        let read = read(&doc);
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        assert_eq!(read.scales.viewports(0).len(), 1);
    }

    /// One of ours that is damaged is still reported, so real corruption is
    /// not hidden by the filter above.
    #[test]
    fn our_own_viewport_with_a_bad_unit_is_still_reported() {
        let nm = ViewportId::new().to_nm();
        let doc = doc_with_viewports(vec![viewport_entry(Some(&nm), "fur", 1.0)]);
        let read = read(&doc);
        assert_eq!(read.skipped.len(), 1);
    }
}
