//! Independent dimension checks for whole-page measurement calibration.
//!
//! Every check is refused unless it names a real labelled dimension on the page
//! outside any detail viewport; unequal scales need both displayed axes checked.
//!
//! PATH: src/app/control/scale/check.rs
//! CONSUMED BY: src/app/control/scale.rs, before issuing a page/target-bound proposal.
use super::*;
use api::page_scale::{Axis, CheckedDimension, Dimension, ScaleVerification};

/// The caller must identify an actual labeled dimension. Geometry cannot prove
/// what the label says, but it can reject reusing the calibration span (also
/// with reversed endpoints or witness lines offset perpendicular to the axis).
fn same_stations(d: &Dimension, reference: &Reference, axis: usize) -> bool {
    let span = |a: f64, b: f64| (a.min(b), a.max(b));
    let (a, b) = span(d.from[axis], d.to[axis]);
    let (c, e) = span(reference.from[axis], reference.to[axis]);
    (a - c).abs() <= 0.5 && (b - e).abs() <= 0.5
}

/// Whether the span from `from` to `to` touches a detail viewport: an end inside
/// it, or the span crossing one of its edges.
pub(super) fn crosses_detail(from: [f64; 2], to: [f64; 2], viewports: &[Viewport]) -> bool {
    let a = Pt::new(from[0], from[1]);
    let b = Pt::new(to[0], to[1]);
    viewports.iter().filter(|v| !v.whole_page).any(|v| {
        let corners = v.bbox.corners();
        let crosses_edge = |i: usize| markup_model::geom::segments_intersect(a, b, corners[i], corners[(i + 1) % 4]);
        v.bbox.contains(a) || v.bbox.contains(b) || (0..4).any(crosses_edge)
    })
}

/// Which displayed axis a span lies along, within `MAX_AXIS_SKEW_DEGREES`.
fn axis_of(across: f64, up: f64) -> Axis {
    let skew = MAX_AXIS_SKEW_DEGREES.to_radians().tan();
    if up <= across * skew {
        Axis::Horizontal
    } else if across <= up * skew {
        Axis::Vertical
    } else {
        Axis::Aligned
    }
}

/// Refuses a dimension the caller has not identified properly or placed on the page.
fn check_dimension(d: &Dimension, bounds: PdfBox, viewports: &[Viewport]) -> Result<(), Error> {
    if d.label.trim().is_empty() || d.label.len() > 256 || d.label.chars().any(char::is_control) {
        return Err(invalid("Identify the dimension and quote its labeled value and units (up to 256 bytes)"));
    }
    if !d.known_metres.is_finite() || d.known_metres <= 0.0 {
        return Err(invalid("known_metres must be the positive, finite labeled length in metres"));
    }
    if !inside(bounds, d.from) || !inside(bounds, d.to) || d.from == d.to {
        return Err(invalid("Use distinct, finite witness endpoints inside this page's visible box"));
    }
    if crosses_detail(d.from, d.to, viewports) {
        return Err(invalid("This dimension crosses a detail viewport; use a dimension in the page-default view"));
    }
    Ok(())
}

pub(super) fn verify(page: u32, g: PageGeometry, ratios: AxisRatios, source: Option<&Calibration>, checks: Vec<Dimension>, tolerance: Option<f64>, viewports: &[Viewport]) -> Result<ScaleVerification, Error> {
    let tolerance_percent = tolerance.unwrap_or(1.0);
    if !(0.0..=5.0).contains(&tolerance_percent) {
        return Err(invalid("tolerance_percent must be between 0 and 5 (default 1)"));
    }
    if !(1..=8).contains(&checks.len()) {
        return Err(invalid("Supply 1 to 8 independent labeled dimensions; do not use the printed scale itself"));
    }
    let across = usize::from(g.rotation % 2);
    let up = 1 - across;
    let unequal = ratios.horizontal != ratios.vertical;
    let mut checked = Vec::with_capacity(checks.len());
    for d in checks {
        check_dimension(&d, g.bounds, viewports)?;
        let delta = |i: usize| (d.from[i] - d.to[i]).abs();
        let h = delta(across);
        let v = delta(up);
        let axis = axis_of(h, v);
        if let Some(Calibration::References { horizontal, vertical }) = source {
            let reused = match axis {
                Axis::Horizontal => same_stations(&d, horizontal, across),
                Axis::Vertical => same_stations(&d, vertical, up),
                Axis::Aligned => false,
            };
            if reused {
                return Err(invalid("Do not verify with a dimension used for calibration; choose different witness stations"));
            }
        }
        let metres = if unequal {
            // An axis dimension labels the projected separation of the witnesses,
            // not a diagonal. Otherwise small picking errors on the exaggerated
            // axis can dominate a check of the other axis.
            match axis {
                Axis::Horizontal => h * METRES_PER_POINT * ratios.horizontal,
                Axis::Vertical => v * METRES_PER_POINT * ratios.vertical,
                Axis::Aligned => return Err(invalid("Use horizontal and vertical dimensions within 2 degrees of their axes for unequal scales")),
            }
        } else {
            h.hypot(v) * METRES_PER_POINT * ratios.horizontal
        };
        let error_percent = (metres - d.known_metres) / d.known_metres * 100.0;
        if !error_percent.is_finite() {
            return Err(invalid("Dimension comparison is outside the supported numeric range"));
        }
        let passed = error_percent.abs() <= tolerance_percent + 1e-12; // arithmetic noise at the exact threshold
        checked.push(CheckedDimension { dimension: d, axis, calculated_metres: metres, error_percent, passed });
    }
    let unchecked = |axis: &Axis| unequal && !checked.iter().any(|c| c.axis == *axis);
    let missing_axes: Vec<Axis> = [Axis::Horizontal, Axis::Vertical].into_iter().filter(unchecked).collect();
    let passed = missing_axes.is_empty() && checked.iter().all(|c| c.passed);
    Ok(ScaleVerification { page, rotation_quarters: g.rotation, ratios, checks: checked, tolerance_percent, missing_axes, passed, verification_id: None })
}
