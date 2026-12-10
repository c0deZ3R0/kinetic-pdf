//! PDF-space clip rotation, derived from placed geometry rather than stored metadata.
//!
//! PATH: src/app/control/content/rotation.rs
//! CONSUMED BY: clip placement and markup reshape/list adapters
use super::{invalid, Error};
use markup_model::Pt;

fn normalized(degrees: f64) -> f64 {
    let turn = degrees.rem_euclid(360.0);
    if turn == 360.0 || turn == 0.0 {
        0.0
    } else {
        turn
    }
}

/// The first column of the art-to-PDF matrix is the placed art x-axis.
pub(in crate::app::control) fn orientation(matrix: [f64; 6]) -> Option<f64> {
    let [x, y, ..] = matrix;
    (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0)).then(|| normalized(y.atan2(x).to_degrees()))
}

pub(in crate::app::control) struct Rotation {
    sin: f64,
    cos: f64,
}
impl Rotation {
    pub(in crate::app::control) fn new(degrees: f64) -> Result<Self, Error> {
        if !degrees.is_finite() {
            return Err(invalid("Clip rotation must be a finite angle in degrees"));
        }
        // Quarter turns don't push a corner a fraction of a point outside the crop.
        let (sin, cos) = match normalized(degrees) {
            0.0 => (0.0, 1.0),
            90.0 => (1.0, 0.0),
            180.0 => (0.0, -1.0),
            270.0 => (-1.0, 0.0),
            d => d.to_radians().sin_cos(),
        };
        Ok(Self { sin, cos })
    }
    pub(in crate::app::control) fn vector(&self, v: Pt) -> Pt {
        Pt::new(self.cos * v.x - self.sin * v.y, self.sin * v.x + self.cos * v.y)
    }
}

pub(in crate::app::control) fn set_orientation(
    corners: &mut [Pt],
    matrix: [f64; 6],
    degrees: f64,
    pivot: Pt,
) -> Result<(), Error> {
    let current = orientation(matrix).ok_or_else(|| invalid("The clip has no usable art x-axis"))?;
    if !matrix.iter().all(|v| v.is_finite()) || matrix[0] * matrix[3] == matrix[1] * matrix[2] {
        return Err(invalid("The clip's art placement is degenerate"));
    }
    if !degrees.is_finite() || !pivot.x.is_finite() || !pivot.y.is_finite() {
        return Err(invalid(
            "set_rotation needs finite degrees and a finite destination about point",
        ));
    }
    let difference = normalized(degrees) - current;
    // atan2 of already-rotated corners can differ by a few ulps on a second call.
    if difference.abs().min(360.0 - difference.abs()) > 1e-12 {
        let turn = Rotation::new(difference)?;
        for p in corners.iter_mut() {
            *p = pivot + turn.vector(*p - pivot);
        }
    }
    check_corners(corners)
}

/// PDF coordinates may be f64 in the model, but the GPU and PDF writer use f32.
/// Refuse a turn that would collapse there before publishing the edit.
fn display_point(p: Pt) -> Pt {
    Pt::new(f64::from(p.x as f32), f64::from(p.y as f32))
}
pub(in crate::app::control) fn check_corners(corners: &[Pt]) -> Result<(), Error> {
    let Ok(quad) = <[Pt; 4]>::try_from(corners) else {
        return Err(invalid("A clip needs four corners"));
    };
    let pts = quad.map(display_point);
    let ab = pts[1] - pts[0];
    let ad = pts[3] - pts[0];
    let winding = ab.x * ad.y - ab.y * ad.x;
    if pts.iter().any(|p| !p.x.is_finite() || !p.y.is_finite())
        || (0..4).any(|i| {
            let a = pts[(i + 1) % 4] - pts[i];
            let b = pts[(i + 2) % 4] - pts[(i + 1) % 4];
            (a.x * b.y - a.y * b.x) * winding <= 0.0
        })
    {
        return Err(invalid("Transformed clip must have four finite, non-collapsed corners"));
    }
    // The form and GPU both use a single affine matrix. Four independently
    // rounded PDF coordinates are fine; a genuine trapezoid isn't representable.
    let magnitude = pts.iter().map(|p| p.x.abs().max(p.y.abs())).fold(1.0, f64::max);
    if ((pts[2] - pts[1]) - ad).len() > magnitude * 4.0 * f64::from(f32::EPSILON) {
        return Err(invalid("These four corners do not describe an affine clip placement"));
    }
    Ok(())
}
