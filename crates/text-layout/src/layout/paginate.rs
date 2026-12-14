//! Fill Markdown frames from a queue of measured paragraphs, never sliced Markdown strings.
//!
//! PATH: crates/text-layout/src/layout/paginate.rs
//! CONSUMED BY: markdown/flow.rs for preview, preflight and saved appearances.

use super::*;
use crate::markdown::{Document, Kind, Theme};
use std::collections::VecDeque;

mod table;

fn append(out: &mut Laid, part: Laid, x: f32, y: f32) {
    out.line_count += part.line_count;
    for mut line in part.lines {
        line.baseline += y;
        for word in &mut line.words { word.x += x; }
        out.lines.push(line);
    }
    for mut cell in part.cells {
        cell.top += y;
        cell.left += x;
        out.cells.push(cell);
    }
}

fn flush(out: &mut Laid, taken: &mut Vec<Prepared>, width: f32) {
    if taken.is_empty() { return; }
    let part = set(std::mem::take(taken), width.max(1.), 1.);
    let top = out.height;
    out.height += part.height;
    append(out, part, 0., top);
}

struct Pending {
    kind: Kind,
    table: Option<Box<table::Table>>,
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
        if kind == Kind::PageBreak { queue.push_back(Pending { kind, table: None, paragraph: None, width: 0. }); continue; }
        let after = block.after;
        let mut paragraphs = structured_paragraphs(std::iter::once(block), f32::MAX, fonts);
        if let Kind::Cell { table, row, .. } = kind {
            if !queue.back().is_some_and(|p| matches!(p.kind, Kind::Cell { table: t, .. } if t == table)) {
                queue.push_back(Pending { kind, table: Some(Box::default()), paragraph: None, width: 0. });
            }
            let cell = paragraphs.pop().or_else(|| Some(Prepared { pieces: vec![], align: HAlign::Left, marker: None,
                empty: 12., indent: 0., spacing: 1., after: 0. }));
            queue.back_mut().unwrap().table.as_mut().unwrap().push(row, cell);
            continue;
        }
        if let Some(last) = paragraphs.last_mut() { last.after = after; }
        queue.extend(paragraphs.into_iter().map(|p| Pending { kind, table: None, paragraph: Some(p), width: 0. }));
    }
    let mut skip = None;
    let mut output = Vec::with_capacity(slots.len());
    for &(page, width, height) in slots {
        let mut taken = Vec::new();
        let mut out = set(Vec::new(), width, 1.);
        let mut room = height;
        if skip != Some(page) {
            skip = None;
            while let Some(front) = queue.front() {
                if let Kind::Drawing(index) = front.kind {
                    flush(&mut out, &mut taken, width);
                    let block_height = (width * 0.6).min(240.).min(height);
                    if block_height < 12. || out.height + block_height > height + 0.01 { break; }
                    out.drawings.push(Drawing { name: doc.drawings[index].clone(), top: out.height, width, height: block_height });
                    out.line_count += 1;
                    out.height += block_height;
                    queue.pop_front();
                    if !queue.is_empty() { out.height = (out.height + 6.).min(height); }
                    room = height - out.height;
                    continue;
                }
                if front.table.is_some() {
                    flush(&mut out, &mut taken, width);
                    if !queue[0].table.as_mut().unwrap().fill(&mut out, width, height) { break; }
                    queue.pop_front();
                    if !queue.is_empty() && out.height + 6. < height { out.height += 6.; }
                    room = height - out.height;
                    continue;
                }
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
        flush(&mut out, &mut taken, width);
        output.push(out);
    }
    if let Some(last) = output.last_mut() { last.overflow = !queue.is_empty(); }
    output
}
