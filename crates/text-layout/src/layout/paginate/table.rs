//! Table continuation cursors: consume complete cell lines and repeat only the header.
//!
//! PATH: crates/text-layout/src/layout/paginate/table.rs
//! CONSUMED BY: shared Markdown pagination for preview, reports and PDF appearances.

use super::*;

const PAD: f32 = 4.;

#[derive(Clone, Default)]
struct Row {
    cells: Vec<Option<Prepared>>,
    number: usize,
    width: f32,
}

impl Row {
    fn measure(&mut self, width: f32) -> f32 {
        if self.width != width {
            for p in self.cells.iter_mut().flatten() {
                p.pieces = wrap_parts(std::mem::take(&mut p.pieces), width);
            }
            self.width = width;
        }
        self.cells.iter().flatten().map(|p| tall(std::slice::from_ref(p), width)).fold(0., f32::max) + 2. * PAD
    }

    fn emit(&mut self, output: &mut Laid, room: f32) -> bool {
        let mut parts = Vec::new();
        let mut height = 0f32;
        for cell in &mut self.cells {
            let part = cell.as_mut().and_then(|p| take_lines(p, self.width, room - 2. * PAD));
            if let Some((p, used, done)) = part {
                let laid = set(vec![p], self.width, 1.);
                height = height.max(used).max(laid.height);
                if done {
                    *cell = None;
                }
                parts.push(Some(laid));
            } else {
                parts.push(None);
            }
        }
        if height == 0. {
            return false;
        }
        height += 2. * PAD;
        let width = self.width + 2. * PAD;
        for (i, part) in parts.into_iter().enumerate() {
            let left = i as f32 * width;
            output.cells.push(Cell { row: self.number, top: output.height, left, width, height });
            if let Some(cell) = part {
                append(output, cell, left + PAD, output.height + PAD);
            }
        }
        output.height += height;
        true
    }
}

#[derive(Default)]
pub(super) struct Table {
    head: Row,
    rows: VecDeque<Row>,
}

impl Table {
    pub(super) fn push(&mut self, number: usize, p: Option<Prepared>) {
        if number == 0 {
            self.head.cells.push(p);
            return;
        }
        if self.rows.back().is_none_or(|r| r.number != number) {
            self.rows.push_back(Row { number, ..Default::default() });
        }
        self.rows.back_mut().unwrap().cells.push(p);
    }

    /// No orphaned headers. A body too tall for a fresh frame advances each
    /// cell independently; finished cells stay blank on subsequent sheets.
    pub(super) fn fill(&mut self, out: &mut Laid, width: f32, height: f32) -> bool {
        let inner = width / self.head.cells.len().max(1) as f32 - 2. * PAD;
        if inner < 1. {
            return false;
        }
        let header_height = self.head.measure(inner);
        let mut header = self.head.clone();
        let mut fragment = set(Vec::new(), width, 1.);
        let available = height - out.height;
        if header_height > available || !header.emit(&mut fragment, available) || header.cells.iter().any(Option::is_some) {
            return false;
        }
        let start = fragment.height;
        while let Some(row) = self.rows.front_mut() {
            let needed = row.measure(inner);
            let room = available - fragment.height;
            if needed > room && (fragment.height > start || out.height > 0.) {
                break;
            }
            if !row.emit(&mut fragment, room) || row.cells.iter().any(Option::is_some) {
                break;
            }
            self.rows.pop_front();
        }
        if fragment.height == start && !self.rows.is_empty() {
            return false;
        }
        let top = out.height;
        out.height += fragment.height;
        append(out, fragment, 0., top);
        self.rows.is_empty()
    }
}
