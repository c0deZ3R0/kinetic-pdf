//! Reversible colour adjustments and closed polygon masks for imported raster clips.
//!
//! PATH: src/image_import/effects.rs
//! CONSUMED BY: app insert_image and control/content/image jobs, image editor preview.
//! The displayed /Im references its unmodified source, never an earlier derivative.
//! Both travel in the stamp's resources through save, copy, crop and reopening.

use super::*;
use std::io::Read;
use pdf_content::lopdf::ObjectId;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Effects {
    pub opacity: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub tint: [u8; 3],
    pub strength: f32,
    /// Normalised source sample coordinates, top left first, before orientation and cropping.
    pub mask: Vec<[f32; 2]>,
}

impl Default for Effects {
    fn default() -> Self {
        Self { opacity: 1.0, brightness: 0.0, contrast: 1.0, saturation: 1.0, tint: [40, 100, 180], strength: 0.0, mask: Vec::new() }
    }
}

impl Effects {
    pub(crate) fn validate(&self) -> Result<(), ImportError> {
        let unit = |v: &f32| (0.0..=1.0).contains(v);
        if !unit(&self.opacity) || !unit(&self.strength) || !(-1.0..=1.0).contains(&self.brightness)
            || !(0.0..=2.0).contains(&self.contrast) || !(0.0..=2.0).contains(&self.saturation)
            || (!self.mask.is_empty() && !(3..=64).contains(&self.mask.len())) || !self.mask.iter().flatten().all(unit) {
            return Err(invalid("invalid adjustments or incomplete mask"));
        }
        Ok(())
    }

    pub fn apply(&self, pixels: &mut [u8], width: usize, height: usize) {
        for p in pixels.chunks_exact_mut(4) {
            let grey = 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
            for (channel, tint) in p[..3].iter_mut().zip(self.tint) {
                let sat = grey + (*channel as f32 - grey) * self.saturation;
                let value = (sat - 127.5) * self.contrast + 127.5 + self.brightness * 255.0;
                *channel = (value + (tint as f32 - value) * self.strength).round() as u8;
            }
            p[3] = (p[3] as f32 * self.opacity).round() as u8;
        }
        if self.mask.len() < 3 { return; }
        // Even-odd scan conversion. Integrate horizontal coverage at four heights per row.
        let mut intersections = Vec::new();
        let mut coverage = vec![0.0f32; width];
        for (row, samples) in pixels.chunks_exact_mut(width * 4).enumerate() {
            coverage.fill(0.0);
            for sub in 0..4 {
                let y = (row as f32 + (sub as f32 + 0.5) / 4.0) / height as f32;
                intersections.clear();
                let mut a = *self.mask.last().unwrap();
                for &b in &self.mask {
                    if (a[1] > y) != (b[1] > y) {
                        intersections.push((a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]))) * width as f32);
                    }
                    a = b;
                }
                intersections.sort_by(f32::total_cmp);
                for pair in intersections.chunks_exact(2) {
                    for x in pair[0] as usize..(pair[1].ceil() as usize).min(width) {
                        coverage[x] += (pair[1].min(x as f32 + 1.0) - pair[0].max(x as f32)) * 0.25;
                    }
                }
            }
            for (pixel, alpha) in samples.chunks_exact_mut(4).zip(&coverage) { pixel[3] = (pixel[3] as f32 * alpha).round() as u8; }
        }
    }
}

pub(crate) struct Raster {
    pub pixels: Vec<u8>,
    pub size: [usize; 2],
    pub effects: Effects,
    doc: Document,
    page: ObjectId,
    original: ObjectId,
    source_size: [f64; 2],
}

fn unsupported_art() -> ImportError { unsupported("adjustments require a placed PNG, JPEG or clipboard image") }

fn samples_of(s: &Stream, w: u32, h: u32, gray: bool) -> Result<Vec<u8>, ImportError> {
    let count = pixel_count(w, h)?;
    let len = count * if gray { 1 } else { 3 };
    if s.dict.get(b"DecodeParms").is_ok() || s.dict.get(b"Decode").is_ok() { return Err(unsupported_art()); }
    let bytes = match s.dict.get(b"Filter").and_then(Object::as_name).ok() {
        Some(b"FlateDecode") => {
            let mut data = Vec::new();
            flate2::read::ZlibDecoder::new(&s.content[..]).take(len as u64 + 1).read_to_end(&mut data).map_err(|_| invalid("compressed image"))?;
            data
        }
        Some(b"DCTDecode") => {
            use image::ImageDecoder;
            let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&s.content)).map_err(|_| invalid("JPEG"))?;
            if decoder.dimensions() != (w, h) || decoder.total_bytes() != len as u64 { return Err(invalid("JPEG dimensions or colour space")); }
            let mut data = vec![0; len];
            decoder.read_image(&mut data).map_err(|_| invalid("JPEG pixels"))?;
            data
        }
        _ => return Err(unsupported_art()),
    };
    if bytes.len() != len { return Err(invalid("image sample length")); }
    Ok(bytes)
}

impl Raster {
    pub fn read(art: &ClipArt) -> Result<Self, ImportError> {
        if art.pdf.len() > MAX_ART_BYTES { return Err(pdf_limit()); }
        let doc = Document::load_mem(&art.pdf).map_err(|_| unsupported_art())?;
        let page = *doc.get_pages().get(&1).ok_or_else(unsupported_art)?;
        let image = doc.get_dictionary(page).and_then(|d| d.get(b"Resources")).and_then(Object::as_dict)
            .and_then(|d| d.get(b"XObject")).and_then(Object::as_dict).and_then(|d| d.get(b"Im")).and_then(Object::as_reference).map_err(|_| unsupported_art())?;
        let stream = |id| doc.get_object(id).and_then(Object::as_stream).map_err(|_| unsupported_art());
        let current = stream(image)?;
        let (original, effects) = if let Ok(source) = current.dict.get(b"KineticSource") {
            let bytes = current.dict.get(b"KineticEffects").and_then(Object::as_str).map_err(|_| unsupported_art())?;
            if bytes.len() > 8192 { return Err(invalid("adjustment data too large")); }
            let effects: Effects = serde_json::from_slice(bytes).map_err(|_| invalid("adjustment data"))?;
            effects.validate()?;
            (source.as_reference().map_err(|_| unsupported_art())?, effects)
        } else { (image, Effects::default()) };
        let src = stream(original)?;
        let dimension = |k: &[u8]| src.dict.get(k).and_then(Object::as_i64).ok().and_then(|n| u32::try_from(n).ok()).ok_or_else(unsupported_art);
        let (w, h) = (dimension(b"Width")?, dimension(b"Height")?);
        let count = pixel_count(w, h)?;
        if dimension(b"BitsPerComponent")? != 8 { return Err(unsupported_art()); }
        let gray = match src.dict.get(b"ColorSpace").and_then(Object::as_name).ok() {
            Some(b"DeviceGray") => true, Some(b"DeviceRGB") => false, _ => return Err(unsupported_art()),
        };
        let samples = samples_of(src, w, h, gray)?;
        let alpha = if let Ok(mask) = src.dict.get(b"SMask") {
            Some(samples_of(stream(mask.as_reference().map_err(|_| unsupported_art())?)?, w, h, true)?)
        } else { None };
        let mut pixels = Vec::with_capacity(count * 4);
        for (i, rgb) in samples.chunks_exact(if gray { 1 } else { 3 }).enumerate() {
            if gray { pixels.extend([rgb[0]; 3]); } else { pixels.extend_from_slice(rgb); }
            pixels.push(alpha.as_ref().map_or(255, |plane| plane[i]));
        }
        Ok(Self { doc, page, original, effects, pixels, size: [w as usize, h as usize], source_size: art.size })
    }

    pub fn finish(mut self, effects: Effects) -> Result<ClipArt, ImportError> {
        effects.validate()?;
        let [w, h] = self.size;
        let doc = &mut self.doc;
        let image = if effects == Effects::default() { self.original } else {
            effects.apply(&mut self.pixels, w, h);
            let mut rgb = Vec::with_capacity(w * h * 3);
            let mut alpha = Vec::with_capacity(w * h);
            for p in self.pixels.chunks_exact(4) { rgb.extend_from_slice(&p[..3]); alpha.push(p[3]); }
            let mut dict = image_dict(w as u32, h as u32, false);
            if alpha.iter().any(|&v| v != 255) {
                dict.set("SMask", doc.add_object(deflated(image_dict(w as u32, h as u32, true), &alpha)?));
            }
            dict.set("KineticSource", self.original);
            dict.set("KineticEffects", Object::string_literal(serde_json::to_vec(&effects).map_err(|_| invalid("adjustments"))?));
            doc.add_object(deflated(dict, &rgb)?)
        };
        doc.get_dictionary_mut(self.page).and_then(|d| d.get_mut(b"Resources")).and_then(Object::as_dict_mut)
            .and_then(|d| d.get_mut(b"XObject")).and_then(Object::as_dict_mut).map_err(|_| unsupported_art())?.set("Im", image);
        doc.prune_objects();
        let mut pdf = BoundedPdf::default();
        doc.save_to(&mut pdf).map_err(|e| if pdf.exceeded { pdf_limit() } else { ImportError::Pdf(e.to_string()) })?;
        clip(pdf.bytes, self.source_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::{Geometry, Markup, MarkupKind, Pt, ScaleStore};

    #[test]
    fn masked_adjusted_image_reopens_with_original_alpha_and_crop_for_reset() {
        let pixels = [20, 50, 100, 128].repeat(16);
        let original = import(ImageSource::Rgba { width: 4, height: 4, pixels: pixels.clone() }).unwrap();
        let effects = Effects { opacity: 0.5, tint: [250, 0, 10], strength: 1.0,
            mask: vec![[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]], ..Default::default() };
        let mut samples = pixels.clone();
        effects.apply(&mut samples, 4, 4);
        assert_eq!(&samples[..4], &[250, 0, 10, 64]);
        assert_eq!(samples[15], 0);
        let art = Raster::read(&original).unwrap().finish(effects.clone()).unwrap().with_crop([0.5, 0.0, 3.0, 3.0]);
        let corners = art.corners(Pt::new(100.0, 200.0), Pt::new(0.0, 1.0), Pt::new(-1.0, 0.0), 20.0);
        let mut m = Markup::new(0, MarkupKind::Clip, Geometry::Polygon { pts: corners, holes: vec![] });
        m.extras.clip = Some(art.clone());
        let bytes = pdf_io::append(pdf_content::fixtures::blank_page_pdf(612, 792), &ScaleStore::default(),
            &pdf_io::write::Changes { markups: &[&m], ..Default::default() }, 0).unwrap();
        let read = pdf_io::read(&Document::load_mem(&bytes).unwrap());
        assert_eq!(read.markups[0].geometry, m.geometry);
        let back = read.markups[0].extras.clip.as_ref().unwrap();
        assert_eq!(back.crop, art.crop);
        let raster = Raster::read(back).unwrap();
        assert_eq!(raster.effects, effects);
        assert_eq!(raster.pixels, pixels);
        let reset = raster.finish(Effects::default()).unwrap();
        let reset = Raster::read(&reset).unwrap();
        assert_eq!(reset.pixels, pixels);
        assert_eq!(reset.effects, Effects::default());
    }
}
