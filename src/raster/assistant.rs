//! Assistant raster grid - fit a PDF crop and map its exact pixels to PDF points.
//!
//! PATH: src/raster/assistant.rs
//! CONSUMED BY: PDF worker, app control, and render tests. No UI or PDFium access.

use crate::control::{text, Error, ErrorCode, PdfRect};
use crate::domain::{PageGeometry, PdfBox};

const LONG_EDGE: u32 = 1568;
const PATCHES: u32 = 1568;
const GRID_LIMIT: f64 = 32768.0;
pub(crate) const MAX_DPI: f64 = 600.0;

pub type Affine = [f64; 6];

pub fn project([a, b, c, d, e, f]: Affine, [x, y]: [f64; 2]) -> [f64; 2] {
    [a * x + b * y + c, d * x + e * y + f]
}

fn inverse([a, b, c, d, e, f]: Affine) -> Affine {
    let det = a * e - b * d;
    [e / det, -b / det, (b * f - e * c) / det, -d / det, a / det, (d * c - a * f) / det]
}

fn from_basis(origin: [f64; 2], dx: [f64; 2], dy: [f64; 2]) -> Affine {
    [dx[0], dy[0], origin[0], dx[1], dy[1], origin[1]]
}

/// Unrotated user-space edges, in left/bottom/right/top order. Use f64 until
/// converting to the editor's PDF-point types, especially for pixel regions.
pub type Region = [f64; 4];

pub fn rect([x0, y0]: [f64; 2], [x1, y1]: [f64; 2]) -> Region {
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

fn box_edges(b: PdfBox) -> Region {
    [b.left, b.bottom, b.right, b.top].map(f64::from)
}

fn valid([l, b, r, t]: Region) -> bool {
    [l, b, r, t].iter().all(|n| n.is_finite()) && l < r && b < t
}

fn invalid(message: &str) -> Error { Error::new(ErrorCode::InvalidParameters, message) }

pub fn check_dpi(dpi: Option<f64>) -> Result<(), Error> {
    if dpi.is_some_and(|n| !(1.0..=MAX_DPI).contains(&n)) {
        return Err(invalid("dpi must be between 1 and 600"));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Plan {
    /// Intrinsic geometry, before sheet turns. The UI stores this per file page.
    pub geometry: PageGeometry,
    pub rotation_quarters: u8,
    pub size: [u32; 2],
    pub native_full: [u32; 2],
    pub native_region: [u32; 4],
    pub pixels_per_pt: [f64; 2],
    pub limited: bool,
    pub pixel_to_pdf: Affine,
    pub pdf_to_pixel: Affine,
    pub region: PdfRect,
}

impl Plan {
    pub fn new(geometry: PageGeometry, turns: u8, region: Option<Region>, dpi: Option<f64>) -> Result<Self, Error> {
        check_dpi(dpi)?;
        let page = box_edges(geometry.bounds);
        if !valid(page) || turns > 3 || geometry.rotation > 3 {
            return Err(invalid("The page geometry cannot be rendered"));
        }
        let [l, b, r, t] = region.unwrap_or(page);
        if !valid([l, b, r, t]) {
            return Err(invalid("Region must have finite, positive extents"));
        }
        let [l, b, r, t] = [l.max(page[0]), b.max(page[1]), r.min(page[2]), t.min(page[3])];
        if l >= r || b >= t {
            return Err(invalid("Region is outside the visible page"));
        }

        let g = geometry.turned(turns);
        let origin = g.from_view_f64(0.0, 0.0);
        let x_edge = g.from_view_f64(1.0, 0.0);
        let y_edge = g.from_view_f64(0.0, 1.0);
        let dx = [x_edge[0] - origin[0], x_edge[1] - origin[1]];
        let dy = [y_edge[0] - origin[0], y_edge[1] - origin[1]];
        let pdf_to_view = inverse(from_basis(origin, dx, dy));
        let [left, top, right, bottom] = rect(project(pdf_to_view, [l, b]), project(pdf_to_view, [r, t])).map(|n| n.clamp(0.0, 1.0));
        let w_pt = dx[0].abs().max(dx[1].abs());
        let h_pt = dy[0].abs().max(dy[1].abs());
        let requested = dpi.unwrap_or(MAX_DPI) / 72.0;
        let mut scale = requested.min(GRID_LIMIT / w_pt.max(h_pt));
        let edge_pt = (w_pt * (right - left)).max(h_pt * (bottom - top));
        scale = scale.min(f64::from(LONG_EDGE) / edge_pt);
        let grid = |extent: f64| (extent.round().clamp(1.0, GRID_LIMIT)) as u32;
        let span = |a: f64, b: f64, full: u32| {
            let pixel = |n: f64| {
                let v = n * f64::from(full);
                if (v - v.round()).abs() < 1e-9 { v.round() } else { v }
            };
            let start = (pixel(a).floor() as u32).min(full - 1);
            let end = (pixel(b).ceil() as u32).clamp(start + 1, full);
            (start, end - start)
        };
        // A conservative scale reduction avoids depending on monotonicity of
        // independently snapped crop edges at successive integer grid sizes.
        let (w_full, h_full, x, y, w, h) = loop {
            let (fw, fh) = (grid(w_pt * scale), grid(h_pt * scale));
            let ((x, w), (y, h)) = (span(left, right, fw), span(top, bottom, fh));
            if w.max(h) <= LONG_EDGE && w.div_ceil(28) * h.div_ceil(28) <= PATCHES {
                break (fw, fh, x, y, w, h);
            }
            scale *= 0.975;
        };
        let fw = f64::from(w_full);
        let fh = f64::from(h_full);
        let pixel_to_pdf = from_basis(g.from_view_f64(f64::from(x) / fw, f64::from(y) / fh), dx.map(|n| n / fw), dy.map(|n| n / fh));
        let pdf_to_pixel = inverse(pixel_to_pdf);
        let [l, b, r, t] = rect(project(pixel_to_pdf, [0.0, 0.0]), project(pixel_to_pdf, [f64::from(w), f64::from(h)]));
        let bbox = PdfBox { left: l as f32, bottom: b as f32, right: r as f32, top: t as f32 };
        let region = text::placeable(bbox, geometry.bounds).ok_or_else(|| invalid("The rendered region is too small to represent in PDF points"))?;
        let (native_full, native_region) = match turns {
            0 => ([w_full, h_full], [x, y, w, h]),
            1 => ([h_full, w_full], [y, w_full - x - w, h, w]),
            2 => ([w_full, h_full], [w_full - x - w, h_full - y - h, w, h]),
            _ => ([h_full, w_full], [h_full - y - h, x, h, w]),
        };
        Ok(Self { geometry, rotation_quarters: g.rotation, size: [w, h], native_full, native_region, pixels_per_pt: [fw / w_pt, fh / h_pt], limited: dpi.is_some() && scale < requested, pixel_to_pdf, pdf_to_pixel, region })
    }

    /// Rotate the native crop directly into opaque RGB, without a second RGBA image.
    pub(crate) fn rgb(&self, rgba: &[u8], turns: u8) -> Option<Vec<u8>> {
        let [w, h] = self.size.map(|n| n as usize);
        let [_, _, sw, sh] = self.native_region.map(|n| n as usize);
        if rgba.len() != sw * sh * 4 { return None; }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = match turns {
                    0 => (x, y),
                    1 => (y, sh - 1 - x),
                    2 => (sw - 1 - x, sh - 1 - y),
                    _ => (sw - 1 - y, x),
                };
                let at = (sy * sw + sx) * 4;
                rgb.extend_from_slice(&rgba[at..at + 3]);
            }
        }
        Some(rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point_near(a: [f64; 2], b: [f64; 2]) {
        assert!(a.into_iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-7), "{a:?} != {b:?}");
    }

    #[test]
    fn rotated_crop_matches_the_worked_example() {
        let geometry = PageGeometry { rotation: 1, bounds: PdfBox { left: 30., bottom: 50., right: 430., top: 650. } };
        let plan = Plan::new(geometry, 0, Some([130., 150., 330., 450.]), Some(144.)).unwrap();
        assert_eq!(plan.native_full, [1200, 800]);
        assert_eq!(plan.native_region, [200, 200, 600, 400]);
        point_near(project(plan.pixel_to_pdf, [100., 50.]), [155., 200.]);
        point_near(project(plan.pdf_to_pixel, [155., 200.]), [100., 50.]);
    }

    #[test]
    fn pixel_round_trips_with_fractional_crop_and_all_turns() {
        for rotation in 0..4 {
            for turns in 0..4 {
                let g = PageGeometry { rotation, bounds: PdfBox { left: -30.125, bottom: 10.001, right: 570.04, top: 760.02 } };
                let plan = Plan::new(g, turns, Some([20.4, 20.9, 100.42, 740.1]), Some(140.)).unwrap();
                let [w, h] = plan.size.map(f64::from);
                for pixel in [[0.0, 0.0], [w, h], [w * 0.3, h * 0.7]] {
                    point_near(project(plan.pdf_to_pixel, project(plan.pixel_to_pdf, pixel)), pixel);
                }
                let [x, y, nw, nh] = plan.native_region;
                assert!(x + nw <= plan.native_full[0] && y + nh <= plan.native_full[1]);
                assert_eq!(if turns % 2 == 0 { [nw, nh] } else { [nh, nw] }, plan.size);
            }
        }
    }

    #[test]
    fn standard_limits_apply_to_actual_pixels_and_virtual_grid() {
        let plan = |w, h, region, dpi| Plan::new(PageGeometry { rotation: 0, bounds: PdfBox { left: 0., bottom: 0., right: w, top: h } }, 0, region, dpi);
        for (w, h) in [(300., 300.), (2384., 1684.), (1000000., 580.)] {
            let p = plan(w, h, None, None).unwrap();
            assert!(p.size[0].max(p.size[1]) <= LONG_EDGE);
            assert!(p.size[0].div_ceil(28) * p.size[1].div_ceil(28) <= PATCHES);
            assert!(p.native_full[0].max(p.native_full[1]) <= GRID_LIMIT as u32);
        }
        let p = plan(2384., 1684., Some([1100., 400., 1610., 740.]), Some(150.)).unwrap();
        assert!(!p.limited);
        assert!((1062..=1065).contains(&p.size[0]) && (708..=711).contains(&p.size[1]));
        assert!(plan(100000., 100000., Some([10., 10., 20., 20.]), Some(600.)).unwrap().limited);
        assert!(plan(200., 200., Some([200., 200., 300., 300.]), None).is_err());
        assert!(plan(200., 200., Some([f64::NAN, 0., 1., 100.]), None).is_err());
        assert!(plan(200., 200., None, Some(601.)).is_err());
    }
}
