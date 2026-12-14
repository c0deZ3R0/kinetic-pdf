//! Read-only text preflight using the placement planner and PDF layout.
//! PATH: src/app/control/markups/measure_text.rs
//! CONSUMED BY: markups control dispatch (kinetic_read_markups)

use super::*;
use markup_model::{Frame, Geometry};

impl App {
    pub(super) fn measure_text_placement(&self, item: &contract::Placement) -> Result<Reply, Error> {
        let planned = self.plan_placement(item)?;
        let wrong_kind = || invalid("measure_text requires a text.box or text.callout placement");
        let place::Object::Shape(shape) = planned.object else { return Err(wrong_kind()) };
        let (Some(text), Geometry::Polygon { pts, .. }) = (&shape.extras.text, &shape.geometry) else { return Err(wrong_kind()) };
        let frame = Frame::of(pts).ok_or_else(|| invalid("Text box has no size"))?;
        let padding = text.padding.max(0.0);
        let width = (frame.width - 2.0 * padding) as f32;
        let height = (frame.height - 2.0 * padding) as f32;
        let fonts = text_layout::catalogue();
        let laid = text_layout::layout(text, width.max(1.0), height.max(1.0), fonts);
        let mut words = laid.lines.iter().flat_map(|line| &line.words);
        let first = words.next().ok_or_else(|| invalid("No usable font for this text"))?;
        let actual = &first.face.entry;
        let requested = text.format();
        let substituted = !actual.family.eq_ignore_ascii_case(&requested.font) || actual.bold != requested.bold || actual.italic != requested.italic;
        let restriction = fonts.restriction_for(&requested.font, requested.bold, requested.italic).filter(|_| substituted).map(str::to_owned);
        let (mut left, mut right) = (first.x, first.x + first.width);
        let mut missing_glyphs = 0;
        for word in std::iter::once(first).chain(words) {
            left = left.min(word.x);
            right = right.max(word.x + word.width);
            missing_glyphs += word.glyphs.iter().filter(|(id, _)| *id == 0).count();
        }
        // Use layout's fit tolerance, not the clipped appearance or the border.
        let overflow_x = left < -0.01 || right > width + 0.01;
        let overflow_y = laid.overflow || laid.top + laid.height > height + 0.01;
        let bounds = [left, laid.top, right, laid.top + laid.height].map(|v| v + padding as f32);
        Ok(Reply::TextMeasured {
            bounds, line_count: laid.line_count, scale: laid.scale,
            overflow: overflow_x || overflow_y, overflow_x, overflow_y,
            family: actual.family.clone(), postscript: actual.postscript.clone(), weight: actual.weight,
            substituted, restriction, missing_glyphs,
        })
    }
}
