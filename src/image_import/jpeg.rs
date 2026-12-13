//! JPEG validation and metadata for the passthrough DCT image stream.
//!
//! PATH: src/image_import/jpeg.rs
//! CONSUMED BY: image_import

use markup_model::ClipArt;
use pdf_content::lopdf::{dictionary, Document, Stream};
use zune_jpeg::{zune_core::bytestream::ZCursor, JpegDecoder};

use super::{image_dict, image_pdf, invalid, pixel_count, point_size, sane_dpi, unsupported, ImportError, DEFAULT_DPI};

pub(super) fn import(bytes: Vec<u8>) -> Result<ClipArt, ImportError> {
    let Headers { width, height, channels, dpi, orientation } = headers(&bytes)?;
    // The marker walk checks dimensions before this bounded decode. Decode
    // once for validation rather than writing entropy data neither renderer
    // can read. Keep the original JPEG bytes, not these temporary samples.
    let mut decoder = JpegDecoder::new(ZCursor::new(&bytes));
    decoder.set_options(decoder.options().set_strict_mode(true));
    decoder.decode().map_err(|e| invalid(format!("JPEG: {e}")))?;
    let mut dict = image_dict(width, height, channels == 1);
    dict.set("Filter", "DCTDecode");
    if channels == 3 { dict.set("DecodeParms", dictionary! { "ColorTransform" => 1 }); }
    image_pdf(Document::with_version("1.4"), Stream::new(dict, bytes), point_size(width, height, dpi), orientation)
}

struct Headers { width: u32, height: u32, channels: u8, dpi: [f64; 2], orientation: u16 }

fn headers(data: &[u8]) -> Result<Headers, ImportError> {
    let malformed = || invalid("JPEG has malformed markers or is truncated");
    let mut rest = data.strip_prefix(b"\xff\xd8").ok_or_else(malformed)?;
    let (mut frame, mut jfif, mut exif, mut adobe) = (None, None, None, None);
    let mut scans = 0;
    let mut entropy = false;
    loop {
        if entropy {
            let next = rest.iter().position(|&b| b == 0xff).ok_or_else(malformed)?;
            rest = &rest[next..];
        }
        rest = rest.strip_prefix(b"\xff").ok_or_else(malformed)?;
        let marker = loop {
            let (&head, tail) = rest.split_first().ok_or_else(malformed)?;
            rest = tail;
            if head != 0xff { break head; }
        };
        match marker {
            0x00 | 0xd0..=0xd7 if entropy => continue,
            0xd9 if scans != 0 => break,
            0x00 | 0x01 | 0xd0..=0xd9 => return Err(malformed()),
            _ => entropy = false,
        }
        let len = usize::from(be16(rest).ok_or_else(malformed)?);
        let payload = rest.get(2..len).ok_or_else(malformed)?;
        rest = &rest[len..];
        match marker {
            0xc0 | 0xc2 => {
                if frame.is_some() || payload.len() < 6 { return Err(malformed()); }
                let [precision, yh, yl, xh, xl, channels] = payload[..6].try_into().unwrap();
                if payload.len() != 6 + usize::from(channels) * 3 { return Err(malformed()); }
                if precision != 8 { return Err(unsupported("JPEG other than 8-bit baseline or progressive")); }
                match channels {
                    1 | 3 => {}
                    4 => return Err(unsupported("CMYK/YCCK JPEG; convert to RGB first")),
                    _ => return Err(unsupported("JPEG channel layout; convert to RGB or gray first")),
                }
                let (width, height) = (u32::from(u16::from_be_bytes([xh, xl])), u32::from(u16::from_be_bytes([yh, yl])));
                pixel_count(width, height)?;
                let raw_rgb = channels == 3 && [payload[6], payload[9], payload[12]] == *b"RGB";
                if raw_rgb { return Err(unsupported("untransformed RGB JPEG; convert to standard YCbCr JPEG first")); }
                frame = Some((width, height, channels));
            }
            0xc1 | 0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                return Err(unsupported("JPEG other than 8-bit baseline or progressive"));
            }
            0xe0 if payload.starts_with(b"JFIF\0") => {
                if let Some(d) = payload.get(7..12) {
                    jfif = density(d[0].into(), [be16(&d[1..]).unwrap().into(), be16(&d[3..]).unwrap().into()], 1, 2);
                }
            }
            0xe1 if payload.starts_with(b"Exif\0\0") && exif.is_none() => exif = exif_info(&payload[6..]),
            0xee if payload.starts_with(b"Adobe") => {
                let transform = *payload.get(11).ok_or_else(malformed)?;
                if adobe.is_some_and(|old| old != transform) { return Err(malformed()); }
                adobe = Some(transform);
            }
            0xda => {
                if frame.is_none() { return Err(malformed()); }
                scans += 1;
                if scans > 100 { return Err(ImportError::Limit("JPEG exceeds 100 scans")); }
                entropy = true;
            }
            _ => {}
        }
    }
    let (width, height, channels) = frame.ok_or_else(malformed)?;
    // Adobe transform 0 is raw RGB/CMYK, 1 is standard YCbCr, 2 is YCCK.
    // gpu-lines' JPEG decoder treats transform 0 as CMYK even with three
    // channels, so reject it instead of embedding mismatched preview art.
    if adobe.is_some_and(|transform| transform != 1 || channels != 3) {
        return Err(unsupported("Adobe JPEG colour transform; convert to standard RGB or gray JPEG first"));
    }
    let (exif_dpi, orientation) = exif.unwrap_or((None, 1));
    Ok(Headers { width, height, channels, dpi: exif_dpi.or(jfif).unwrap_or([DEFAULT_DPI; 2]), orientation })
}

fn be16(bytes: &[u8]) -> Option<u16> { Some(u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?)) }

fn density(unit: u16, dpi: [f64; 2], inch: u16, cm: u16) -> Option<[f64; 2]> {
    match unit {
        u if u == inch => sane_dpi(dpi),
        u if u == cm => sane_dpi(dpi.map(|v| v * 2.54)),
        _ => None,
    }
}

fn exif_info(tiff: &[u8]) -> Option<(Option<[f64; 2]>, u16)> {
    // Only read the TIFF IFD0 and its own rational values. Don't walk Exif
    // bindings, thumbnails, private data, or any nested IFD chain.
    let little = match tiff.get(..2)? { b"II" => true, b"MM" => false, _ => return None };
    let u16_at = |bytes: &[u8]| {
        let arr = bytes.get(..2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(arr) } else { u16::from_be_bytes(arr) })
    };
    let u32_at = |bytes: &[u8]| {
        let arr = bytes.get(..4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(arr) } else { u32::from_be_bytes(arr) })
    };
    if u16_at(tiff.get(2..)?)? != 42 { return None; }
    let dir = tiff.get(u32_at(tiff.get(4..)?)? as usize..)?;
    let count = usize::from(u16_at(dir)?);
    let rational = |field: &[u8]| -> Option<f64> {
        let value = tiff.get(u32_at(field)? as usize..)?;
        let denom = u32_at(value.get(4..)?)?;
        (denom != 0).then_some(f64::from(u32_at(value)?) / f64::from(denom))
    };
    let (mut x, mut y, mut unit, mut orientation) = (None, None, 2, 1);
    for entry in dir.get(2..2 + count * 12)?.chunks_exact(12) {
        if u32_at(&entry[4..])? != 1 { continue; }
        let field = &entry[8..];
        match (u16_at(entry)?, u16_at(&entry[2..])?) {
            (0x112, 3) => orientation = u16_at(field)?,
            (0x11a, 5) => x = rational(field),
            (0x11b, 5) => y = rational(field),
            (0x128, 3) => unit = u16_at(field)?,
            _ => {}
        }
    }
    let dpi = x.zip(y).and_then(|(x, y)| density(unit, [x, y], 2, 3));
    Some((dpi, orientation))
}
