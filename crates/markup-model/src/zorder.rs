//! ZOrder - a markup's integer place among the markups of its layer.
//!
//! Larger is further in front. New places are `ZOrder::STRIDE` apart, so
//! moving one markup between two others usually changes that markup alone.
//! When no integer is left in a gap, or a place would pass the end of `i64`,
//! `plan` renumbers the run instead, `STRIDE` apart from zero. Markups that
//! cannot be written back (`pinned`) keep their places through a renumbering;
//! it fails rather than move them.
//!
//! Stacking only matters among markups on one page, so callers plan per page
//! and layer, and leave every other page's markups alone.
//!
//! PATH: crates/markup-model/src/zorder.rs
//! CONSUMED BY: `layers` (stacking order and `next_z`/`restacked`), the app's
//! session and layering commands and control edits, pdf-io (/KPDF /ZOrder)

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::id::MarkupId;

/// A markup's place among the markups of its layer, larger in front.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ZOrder(pub i64);

impl ZOrder {
    /// The space left between places given out in turn.
    pub const STRIDE: i64 = 1024;
    pub const ZERO: ZOrder = ZOrder(0);

    /// Old PDFs stored f32 places. Positive float bit patterns sort like their
    /// values; reverse the magnitude for negatives. Leave a stride between
    /// adjacent floats, interpolating for old JSON with more precision.
    pub fn from_legacy(z: f64) -> ZOrder {
        if !z.is_finite() {
            return ZOrder::ZERO;
        }
        let magnitude = z.abs();
        let nearest = magnitude as f32;
        if !nearest.is_finite() {
            return ZOrder(if z.is_sign_negative() { i64::MIN } else { i64::MAX });
        }
        let mut rank = i64::from(nearest.to_bits()) * Self::STRIDE;
        let delta = magnitude - f64::from(nearest);
        if delta != 0.0 {
            let neighbour = if delta > 0.0 { nearest.next_up() } else { nearest.next_down() };
            let gap = (f64::from(neighbour) - f64::from(nearest)).abs();
            rank += (delta / gap * Self::STRIDE as f64).round() as i64;
        }
        ZOrder(if z.is_sign_negative() { -rank } else { rank })
    }

    /// `STRIDE` further in front, or `None` past the end of `i64`.
    pub fn next(self) -> Option<ZOrder> {
        self.0.checked_add(ZOrder::STRIDE).map(ZOrder)
    }

    /// `STRIDE` further back, or `None` past the end of `i64`.
    pub fn previous(self) -> Option<ZOrder> {
        self.0.checked_sub(ZOrder::STRIDE).map(ZOrder)
    }
}

impl fmt::Display for ZOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Integers as they are; reals, from presets or recovery files older
/// versions saved, through `from_legacy`.
impl<'de> Deserialize<'de> for ZOrder {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<ZOrder, D::Error> {
        struct Place;
        impl Visitor<'_> for Place {
            type Value = ZOrder;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a stacking place, as a number")
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<ZOrder, E> {
                Ok(ZOrder(v))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<ZOrder, E> {
                Ok(ZOrder(i64::try_from(v).unwrap_or(i64::MAX)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<ZOrder, E> {
                Ok(ZOrder::from_legacy(v))
            }
        }
        deserializer.deserialize_any(Place)
    }
}

/// One markup in the order a plan is to give, back first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub id: MarkupId,
    /// Where it is now.
    pub z: ZOrder,
    /// Asked to move (or new): it may take any place that fits.
    pub moving: bool,
    /// Can't be written back, so a renumbering leaves it where it is. Only
    /// counts for one not `moving`.
    pub pinned: bool,
}

impl Slot {
    pub fn staying(id: MarkupId, z: ZOrder) -> Slot {
        Slot { id, z, moving: false, pinned: false }
    }

    pub fn moving(id: MarkupId, z: ZOrder) -> Slot {
        Slot { id, z, moving: true, pinned: false }
    }
}

/// The places that put `order` (back first) in that order, as the changes
/// they make: `(id, new place)` for each markup whose place changes.
///
/// First every markup not moving keeps its place, and each run of moving ones
/// fits in the gap around it: where it is if that is already in order, else
/// spread through the gap, or `STRIDE` apart beyond the last or first. If a
/// gap is too small, or a place would overflow, the whole order is renumbered
/// `STRIDE` apart, except pinned markups, which stay as anchors. `None` if
/// even that can't fit: pinned markups too close, or out of order.
pub fn plan(order: &[Slot]) -> Option<Vec<(MarkupId, ZOrder)>> {
    let anchored = |slot: &Slot| !slot.moving;
    let tidy = |slot: &Slot| !slot.moving && slot.pinned;
    let placed = fit(order, anchored, true).or_else(|| fit(order, tidy, false))?;
    Some(order.iter().zip(placed).filter(|(slot, z)| slot.z != *z).map(|(slot, z)| (slot.id, z)).collect())
}

/// New places for every slot, keeping those `anchor` picks. With `keep`, a
/// run already in order inside its gap is left as it is.
fn fit(order: &[Slot], anchor: impl Fn(&Slot) -> bool, keep: bool) -> Option<Vec<ZOrder>> {
    let mut out: Vec<ZOrder> = order.iter().map(|s| s.z).collect();
    let anchors: Vec<usize> = (0..order.len()).filter(|&i| anchor(&order[i])).collect();
    // Anchors keep their places, so they must already be in order -- ties
    // are fine only where nothing has to go between them.
    let mut start = 0;
    let mut lo: Option<i64> = None;
    let end = order.len();
    for &at in anchors.iter().chain(std::iter::once(&end)) {
        let hi = order.get(at).map(|s| s.z.0);
        let run = &order[start..at];
        if !run.is_empty() {
            let zs = spread(run, lo, hi, keep)?;
            out[start..at].copy_from_slice(&zs);
        } else if let (Some(lo), Some(hi)) = (lo, hi) {
            if hi < lo {
                return None;
            }
        }
        lo = hi.or(lo);
        start = at + 1;
    }
    Some(out)
}

/// Places for `run`, strictly between `lo` and `hi` where given.
fn spread(run: &[Slot], lo: Option<i64>, hi: Option<i64>, keep: bool) -> Option<Vec<ZOrder>> {
    let inside = |z: i64| lo.is_none_or(|lo| z > lo) && hi.is_none_or(|hi| z < hi);
    if keep && run.iter().all(|s| inside(s.z.0)) && run.windows(2).all(|w| w[0].z < w[1].z) {
        return Some(run.iter().map(|s| s.z).collect());
    }
    let k = run.len() as i128;
    let stride = i128::from(ZOrder::STRIDE);
    let zs: Vec<i128> = match (lo.map(i128::from), hi.map(i128::from)) {
        (None, None) => (0..k).map(|i| i * stride).collect(),
        (Some(lo), None) => (1..=k).map(|i| lo + i * stride).collect(),
        (None, Some(hi)) => (1..=k).rev().map(|i| hi - i * stride).collect(),
        (Some(lo), Some(hi)) => {
            if hi - lo <= k {
                return None;
            }
            // Even steps, at most `STRIDE` apart from `lo`, so later moves
            // between them still find room.
            let step = ((hi - lo) / (k + 1)).min(stride);
            let first = lo + ((hi - lo) - step * (k - 1)) / 2;
            (0..k).map(|i| first + i * step).collect()
        }
    };
    zs.into_iter().map(|z| i64::try_from(z).ok().map(ZOrder)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids<const N: usize>() -> [MarkupId; N] {
        [(); N].map(|_| MarkupId::new())
    }

    /// Applies `changes` to `order` and gives the places back first.
    fn applied(order: &[Slot], changes: &[(MarkupId, ZOrder)]) -> Vec<i64> {
        order.iter().map(|s| changes.iter().find(|c| c.0 == s.id).map_or(s.z, |c| c.1).0).collect()
    }

    fn strictly_rising(zs: &[i64]) -> bool {
        zs.windows(2).all(|w| w[0] < w[1])
    }

    #[test]
    fn places_go_stride_apart_and_a_move_into_a_gap_changes_one() {
        let [a, b, c] = ids();
        let new = plan(&[Slot::moving(a, ZOrder(5)), Slot::moving(b, ZOrder(5)), Slot::moving(c, ZOrder(5))]).unwrap();
        assert_eq!(new, [(a, ZOrder(0)), (b, ZOrder(1024)), (c, ZOrder(2048))]);
        // c goes between a and b.
        let order = [Slot::staying(a, ZOrder(0)), Slot::moving(c, ZOrder(2048)), Slot::staying(b, ZOrder(1024))];
        assert_eq!(plan(&order).unwrap(), [(c, ZOrder(512))]);
        // In front: one stride past the last.
        let order = [Slot::staying(a, ZOrder(0)), Slot::staying(b, ZOrder(1024)), Slot::moving(c, ZOrder(-7))];
        assert_eq!(plan(&order).unwrap(), [(c, ZOrder(2048))]);
        // Already where it is asked to be: nothing changes.
        let order = [Slot::staying(a, ZOrder(0)), Slot::moving(c, ZOrder(5)), Slot::staying(b, ZOrder(1024))];
        assert_eq!(plan(&order).unwrap(), []);
    }

    #[test]
    fn an_exhausted_gap_renumbers_the_run() {
        let [a, b, c] = ids();
        let order = [Slot::staying(a, ZOrder(10)), Slot::moving(c, ZOrder(99)), Slot::staying(b, ZOrder(11))];
        let changes = plan(&order).unwrap();
        assert_eq!(applied(&order, &changes), [0, 1024, 2048]);
    }

    #[test]
    fn overflow_at_either_end_renumbers() {
        let [a, b] = ids();
        let front = [Slot::staying(a, ZOrder(i64::MAX - 3)), Slot::moving(b, ZOrder(0))];
        assert_eq!(applied(&front, &plan(&front).unwrap()), [0, 1024]);
        let back = [Slot::moving(b, ZOrder(0)), Slot::staying(a, ZOrder(i64::MIN + 3))];
        assert_eq!(applied(&back, &plan(&back).unwrap()), [0, 1024]);
    }

    #[test]
    fn pinned_markups_keep_their_places_through_a_renumbering() {
        let [a, b, c, d] = ids();
        let pinned = Slot { id: b, z: ZOrder(5000), moving: false, pinned: true };
        // No room between a and c for d: renumber around the pinned b.
        let order = [Slot::staying(a, ZOrder(4)), Slot::moving(d, ZOrder(0)), Slot::staying(c, ZOrder(5)), pinned];
        let changes = plan(&order).unwrap();
        assert!(changes.iter().all(|(id, _)| *id != b), "the pinned one stays");
        let zs = applied(&order, &changes);
        assert!(strictly_rising(&zs) && zs[3] == 5000, "{zs:?}");
        // Pinned ones too close together to fit anything between: refused.
        let order = [Slot { id: a, z: ZOrder(1), moving: false, pinned: true }, Slot::moving(d, ZOrder(9)), Slot { id: b, z: ZOrder(2), moving: false, pinned: true }];
        assert_eq!(plan(&order), None);
    }

    #[test]
    fn ties_between_staying_markups_are_kept_unless_something_goes_between() {
        let [a, b, c] = ids();
        let order = [Slot::staying(a, ZOrder(7)), Slot::staying(b, ZOrder(7)), Slot::moving(c, ZOrder(0))];
        assert_eq!(plan(&order).unwrap(), [(c, ZOrder(7 + 1024))]);
        let order = [Slot::staying(a, ZOrder(7)), Slot::moving(c, ZOrder(0)), Slot::staying(b, ZOrder(7))];
        assert_eq!(applied(&order, &plan(&order).unwrap()), [0, 1024, 2048]);
    }

    #[test]
    fn many_moves_into_the_same_gap_stay_in_order() {
        // Repeatedly put a new markup just behind the front one: the gap
        // halves each time until it renumbers, and the order always holds.
        let mut order: Vec<Slot> = ids::<2>().into_iter().zip([0, 1024]).map(|(id, z)| Slot::staying(id, ZOrder(z))).collect();
        let mut renumbered = 0;
        for _ in 0..200 {
            let at = order.len() - 1;
            order.insert(at, Slot::moving(MarkupId::new(), ZOrder(0)));
            let changes = plan(&order).unwrap();
            renumbered += usize::from(changes.len() > 1);
            for slot in &mut order {
                if let Some(&(_, z)) = changes.iter().find(|c| c.0 == slot.id) {
                    slot.z = z;
                }
                slot.moving = false;
            }
            let zs: Vec<i64> = order.iter().map(|s| s.z.0).collect();
            assert!(strictly_rising(&zs), "{zs:?}");
        }
        assert!(renumbered > 0, "the gap ran out at least once");
    }

    #[test]
    fn older_real_places_keep_their_order() {
        assert_eq!(ZOrder::from_legacy(1.5), ZOrder(i64::from(1.5f32.to_bits()) * ZOrder::STRIDE));
        assert!(ZOrder::from_legacy(2.0000001) > ZOrder::from_legacy(2.0));
        assert_eq!(ZOrder::from_legacy(f64::NAN), ZOrder::ZERO);
        assert_eq!(ZOrder::from_legacy(1e300), ZOrder(i64::MAX));
        let read: ZOrder = serde_json::from_str("2.5").unwrap();
        assert_eq!(read, ZOrder::from_legacy(2.5));
        let read: ZOrder = serde_json::from_str("-3072").unwrap();
        assert_eq!(read, ZOrder(-3072));
        assert_eq!(serde_json::to_string(&ZOrder(4096)).unwrap(), "4096");
    }
}
