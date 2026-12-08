//! Repeated symbols - find groups of painted paths related by a single similarity transform.
//!
//! Uses the revision's vector cache. An x-sorted centre index narrows partner searches;
//! a work limit refuses ambiguous/dense patterns rather than returning a partial count.
//! PATH: src/app/control/vectors/symbols.rs
//! CONSUMED BY: vectors `matches` and markups `vector_matches` placement
use super::*;
use contract::{Example, MatchOptions, Symbol, Variant};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Error>;
pub(in crate::app::control) const MATCH_WORK: usize = 8_000_000;
const MAX_VARIANTS: usize = 200;

impl App {
    pub(in crate::app::control) fn matched_centres(
        &mut self,
        page: u32,
        example: &Example,
        options: &MatchOptions,
        percent: Option<u32>,
        work: &mut usize,
    ) -> Result<Vec<[f32; 2]>> {
        let sheet = self.vector_sheet(page)?;
        if sheet.vectors.truncated {
            return Err(invalid("Vector reading was truncated; do not automatically count this page"));
        }
        let (found, _) = find(&sheet, example, options, work)?;
        let points: Vec<_> = found.into_iter().filter(|m| percent.is_none_or(|p| p == m.percent)).map(|m| m.centre).collect();
        if points.is_empty() {
            return Err(invalid("No matches in that size variant; read matches first"));
        }
        Ok(points)
    }

    pub(super) fn list_matches(
        &mut self,
        page: u32,
        example: &Example,
        options: &MatchOptions,
        offset: u32,
        limit: Option<u32>,
    ) -> Result<contract::Reply> {
        let limit = checked_limit(limit, contract::DEFAULT_SHAPES, contract::MAX_SHAPES)?;
        let sheet = self.vector_sheet(page)?;
        let mut work = MATCH_WORK;
        let (all, variants) = find(&sheet, example, options, &mut work)?;
        let total = all.len();
        let offset = (offset as usize).min(total);
        let matches: Vec<_> = all.into_iter().skip(offset).take(limit).collect();
        Ok(contract::Reply::Matches { facts: page_facts(&sheet), paging: paging("matches", offset, matches.len(), total), variants, matches })
    }
}

fn find(sheet: &Sheet, example: &Example, options: &MatchOptions, work: &mut usize) -> Result<(Vec<Symbol>, Vec<Variant>)> {
    let tol = options.tolerance_pt.unwrap_or(0.25);
    if !tol.is_finite() || !(0.0..=5.0).contains(&tol) {
        return Err(invalid("tolerance_pt must be between 0 and 5 points"));
    }
    let page = &sheet.vectors;
    *work = work.checked_sub(page.shapes.len()).ok_or_else(work_limit)?;
    let orders = match example {
        Example::Ids { ids } if (1..=2).contains(&ids.len()) && (ids.len() == 1 || ids[0] != ids[1]) => shape_orders(sheet, ids)?,
        Example::Ids { .. } => return Err(invalid("Give one or two distinct example ids, or use a region")),
        Example::Region { region } => {
            let rect = page_rect(*region)?;
            let orders: Vec<_> = page.shapes.iter().filter(|s| rect.contains_rect(&s.bounds)).take(9).map(|s| s.order).collect();
            if !(1..=8).contains(&orders.len()) {
                return Err(invalid("The example region must contain 1–8 whole shapes; tighten the region or use ids"));
            }
            orders
        }
    };
    let mut template: Vec<_> = orders.iter().map(|&id| &page.shapes[id]).collect();
    template.sort_by(|a, b| extent(b).total_cmp(&extent(a)));
    let first = template[0];
    if extent(first) == 0.0 || template.iter().any(|s| s.clipped() || !page.visible.contains_rect(&s.bounds)) {
        return Err(invalid("Use a visible, unclipped example with nonzero extent"));
    }
    if template.iter().any(|s| s.path.fill.as_ref().is_some_and(|f| f.colour.is_none()) || s.path.stroke.as_ref().is_some_and(|p| p.colour.is_none())) {
        return Err(invalid("The example has an unreadable paint; use paths with known colours"));
    }
    let mut index: Vec<_> = page.shapes.iter().filter(|s| !s.clipped() && page.visible.contains_rect(&s.bounds)).collect();
    index.sort_by(|a, b| a.bounds.center().x.total_cmp(&b.bounds.center().x));
    let mut results = BTreeMap::new();
    for candidate in &index {
        if !same_paint(first, candidate) || extent(candidate) == 0.0 {
            continue;
        }
        let scale = extent(candidate) / extent(first);
        for turn in 0..if options.mirror { 8 } else { 4 } {
            let t = Transform { from: first.bounds.center(), to: candidate.bounds.center(), scale, turn, tol };
            if t.matches(first, candidate, work)? {
                partners(&template[1..], &index, &t, &mut vec![candidate.order], candidate.bounds, &mut results, work)?;
            }
        }
    }
    let matches: Vec<_> = results.into_values().collect();
    let mut sizes = BTreeMap::new();
    for m in &matches {
        let size = sizes.entry(m.percent).or_insert(Variant { percent: m.percent, count: 0, min_scale: m.scale, max_scale: m.scale });
        size.count += 1;
        size.min_scale = size.min_scale.min(m.scale);
        size.max_scale = size.max_scale.max(m.scale);
        if sizes.len() > MAX_VARIANTS {
            return Err(invalid("Over 200 size variants; choose a more distinctive example"));
        }
    }
    Ok((matches, sizes.into_values().collect()))
}

fn extent(s: &Shape) -> f64 {
    s.bounds.width().max(s.bounds.height())
}

fn same_paint(a: &Shape, b: &Shape) -> bool {
    let fill = |s: &Shape| s.path.fill.as_ref().map(|f| (f.colour, f.alpha, f.rule));
    let stroke = |s: &Shape| s.path.stroke.as_ref().map(|p| (p.colour, p.alpha));
    fill(a) == fill(b) && stroke(a) == stroke(b)
}

fn work_limit() -> Error {
    invalid("Symbol search exceeded its comparison limit; use a more distinctive example or split the batch")
}

fn spend(work: &mut usize) -> Result<()> {
    *work = work.checked_sub(1).ok_or_else(work_limit)?;
    Ok(())
}

struct Transform {
    from: Pt,
    to: Pt,
    scale: f64,
    turn: u8,
    tol: f64,
}

impl Transform {
    fn point(&self, p: Pt) -> Pt {
        let mut x = (p.x - self.from.x) * self.scale;
        let y = (p.y - self.from.y) * self.scale;
        if self.turn >= 4 {
            x = -x;
        }
        let (x, y) = match self.turn % 4 {
            0 => (x, y),
            1 => (-y, x),
            2 => (-x, -y),
            _ => (y, -x),
        };
        Pt::new(self.to.x + x, self.to.y + y)
    }

    fn matches(&self, a: &Shape, b: &Shape, work: &mut usize) -> Result<bool> {
        spend(work)?;
        if !same_paint(a, b) || a.path.subpaths.len() != b.path.subpaths.len() {
            return Ok(false);
        }
        if let (Some(x), Some(y)) = (&a.path.stroke, &b.path.stroke) {
            let scaled = (f64::from(x.width) * self.scale - f64::from(y.width)).abs();
            if scaled.min(f64::from((x.width - y.width).abs())) > self.tol {
                return Ok(false);
            }
        }
        for (a, b) in a.path.subpaths.iter().zip(&b.path.subpaths) {
            if a.closed != b.closed || a.points.len() != b.points.len() {
                return Ok(false);
            }
            let n = a.points.len();
            if n == 0 {
                continue;
            }
            let point = |[x, y]: [f32; 2]| Pt::new(x.into(), y.into());
            let mut ok = false;
            for start in 0..if a.closed { n } else { 1 } {
                for backwards in [false, true] {
                    let mut fits = true;
                    for (i, &p) in a.points.iter().enumerate() {
                        spend(work)?;
                        let j = if backwards { (start + n - 1 - i) % n } else { (start + i) % n };
                        if self.point(point(p)).dist(point(b.points[j])) > self.tol {
                            fits = false;
                            break;
                        }
                    }
                    if fits {
                        ok = true;
                        break;
                    }
                }
                if ok {
                    break;
                }
            }
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Enumerate compatible partners (including symmetric templates); the ordered id set
/// identifies one occurrence regardless of which path or rotation found it.
fn partners(
    rest: &[&Shape],
    index: &[&Shape],
    t: &Transform,
    ids: &mut Vec<usize>,
    bounds: Rect,
    found: &mut BTreeMap<Vec<usize>, Symbol>,
    work: &mut usize,
) -> Result<()> {
    let Some((&part, more)) = rest.split_first() else {
        let mut key = ids.clone();
        key.sort_unstable();
        let c = bounds.center();
        found.entry(key).or_insert(Symbol { centre: [c.x as f32, c.y as f32], scale: t.scale, percent: (100.0 * t.scale).round() as u32 });
        if found.len() > contract::MAX_POINTS as usize {
            return Err(invalid("Over 50,000 matches; choose a more distinctive example"));
        }
        return Ok(());
    };
    let p = t.point(part.bounds.center());
    let start = index.partition_point(|s| s.bounds.center().x < p.x - t.tol);
    for s in &index[start..] {
        spend(work)?;
        let c = s.bounds.center();
        if c.x > p.x + t.tol {
            break;
        }
        if (c.y - p.y).abs() <= t.tol && !ids.contains(&s.order) && t.matches(part, s, work)? {
            ids.push(s.order);
            partners(more, index, t, ids, bounds.union(s.bounds), found, work)?;
            ids.pop();
        }
    }
    Ok(())
}
