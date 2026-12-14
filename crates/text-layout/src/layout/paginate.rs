//! Fill Markdown frames from a queue of measured paragraphs, never sliced Markdown strings.
//!
//! PATH: crates/text-layout/src/layout/paginate.rs
//! CONSUMED BY: markdown/flow.rs for preview, preflight and saved appearances.

use super::*;
use crate::markdown::{Document, Kind, Theme};
use std::collections::VecDeque;

struct Pending {
    kind: Kind,
    paragraph: Option<Prepared>,
    width: f32,
}

impl Pending {
    fn at(&mut self, width: f32) -> Option<&mut Prepared> {
        let p = self.paragraph.as_mut()?;
        if self.width != width {
            p.pieces = wrap_parts(std::mem::take(&mut p.pieces), (width - p.indent).max(1.));
            self.width = width;
        }
        Some(p)
    }
}

/// Consume only complete lines. The remainder keeps the original indentation and
/// format but not the marker. No-break spans use the same widths as ordinary layout.
fn take_lines(p: &mut Prepared, width: f32, room: f32) -> Option<(Prepared, f32, bool)> {
    let mut end = 0;
    let mut used = 0.;
    if p.pieces.is_empty() {
        used = p.empty * p.spacing;
        if used > room + 0.01 { return None; }
    } else {
        for range in breaks(&p.pieces, width - p.indent) {
            let line = &p.pieces[range.clone()];
            let height = line_height(line);
            let advance = line[..line.len()-1].iter().map(|part| part.advance).sum::<f32>() + line.last()?.width;
            if used + height * p.spacing.max(1.) > room + 0.01 || advance + p.indent > width + 0.01 { break; }
            end = range.end;
            used += height * if end == p.pieces.len() { p.spacing.max(1.) } else { p.spacing };
        }
        if end == 0 { return None; }
    }
    let complete = end == p.pieces.len();
    let pieces = if complete { std::mem::take(&mut p.pieces) } else { p.pieces.drain(..end).collect() };
    Some((Prepared { pieces, align: p.align, indent: p.indent, empty: p.empty, marker: p.marker.take(),
        spacing: p.spacing, after: if complete { p.after } else { 0. } }, used, complete))
}

pub(crate) fn flow(doc: &Document, theme: &Theme, slots: &[(u32, f32, f32)], fonts: &Catalogue) -> Vec<Laid> {
    let mut queue = VecDeque::new();
    for block in doc.styled(theme) {
        let kind = block.block.kind;
        if kind == Kind::PageBreak { queue.push_back(Pending { kind, paragraph: None, width: 0. }); continue; }
        let after = block.after;
        let mut paragraphs = structured_paragraphs(std::iter::once(block), f32::MAX, fonts);
        if let Some(last) = paragraphs.last_mut() { last.after = after; }
        queue.extend(paragraphs.into_iter().map(|p| Pending { kind, paragraph: Some(p), width: 0. }));
    }
    let mut skip = None;
    let mut output = Vec::with_capacity(slots.len());
    for &(page, width, height) in slots {
        let mut taken = Vec::new();
        let mut room = height;
        if skip != Some(page) {
            skip = None;
            while let Some(front) = queue.front() {
                if front.kind == Kind::PageBreak {
                    queue.pop_front();
                    skip = Some(page);
                    break;
                }
                if !taken.is_empty() && matches!(front.kind, Kind::Heading(_)) {
                    let heading = tall(std::slice::from_ref(queue[0].at(width).unwrap()), width);
                    let following = queue.get_mut(1).and_then(|p| p.at(width)).map_or(0., |p| {
                        breaks(&p.pieces, width - p.indent).next().map_or(p.empty, |r| line_height(&p.pieces[r])) * p.spacing.max(1.)
                    });
                    if heading + following > room + 0.01 { break; }
                }
                let p = queue[0].at(width).unwrap();
                let Some((part, used, complete)) = take_lines(p, width, room) else { break };
                room -= used + part.after;
                taken.push(part);
                if !complete { break; }
                queue.pop_front();
            }
        }
        if let Some(last) = taken.last_mut() { last.after = 0.; }
        output.push(set(taken, width.max(1.), 1.));
    }
    if let Some(last) = output.last_mut() { last.overflow = !queue.is_empty(); }
    output
}
