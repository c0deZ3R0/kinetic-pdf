//! Every markup in a document, the one place they're held, with each one's
//! quantities and fill triangles kept up to date as its geometry or scale changes.
//! Explicit count artwork is cached and indexed at its painted extent. Group
//! membership has a separate same-page index independent of these bounds.
//!
//! PATH: crates/markup-model/src/store.rs
//! CONSUMED BY: session, selection and measurement tools

use std::collections::{BTreeSet, HashMap};

use crate::count::CompiledCountMarker;
use crate::geom::{Pt, Rect};
use crate::hit::Hit;
use crate::id::{LayerId, MarkupGroupId, MarkupId, PageIndex, ScaleId, ViewportId};
use crate::layers::LayerStack;
use crate::markup::{Geometry, Markup, MarkupKind};
use crate::quantity::{self, Quantities, QuantityError, Totals};
use crate::scale::Scale;
use crate::spatial::SpatialIndex;
use crate::viewport::ScaleStore;

/// A markup's quantities as last worked out, the scale they used, and an
/// area cut into triangles.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub scale: Option<ScaleId>,
    pub viewport: Option<ViewportId>,
    pub result: Result<Quantities, QuantityError>,
    /// An area's triangles, in user space, for whatever draws it filled:
    /// worked out here, once per change, rather than every frame. Empty for
    /// anything that isn't a simple closed area.
    pub triangles: Vec<[Pt; 3]>,
}

fn measure(m: &Markup, scales: &ScaleStore) -> Measured {
    let resolved = scales.resolve(m.page, m.geometry.first_point(), m.scale_ref);
    let result = quantity::quantities(m, resolved.map(|(s, _)| s));
    let triangles = match &m.geometry {
        // An ellipse drawn on the page is held as the four corners of its box,
        // and filled as the ring round it.
        crate::markup::Geometry::Polygon { pts, .. } if m.kind == crate::markup::MarkupKind::Ellipse => crate::geom::triangulate(&crate::geom::oval_ring(pts, 64)),
        crate::markup::Geometry::Polygon { pts, holes } => crate::geom::triangulate_with_holes(pts, holes),
        Geometry::CurvedPolygon { .. } if m.geometry.has_valid_polygon_controls() && m.geometry.is_finite() => {
            // An invalid slope/depth doesn't invalidate the drawing, but a
            // crossing outline or cutout must not produce filled material.
            match &result {
                Err(QuantityError::TooFewPoints { .. } | QuantityError::SelfIntersecting | QuantityError::BadCutout { .. }) => Vec::new(),
                _ => m.geometry.flattened_polygon().map_or_else(Vec::new, |(pts, holes)| crate::geom::triangulate_with_holes(&pts, &holes)),
            }
        }
        _ => Vec::new(),
    };
    Measured {
        scale: resolved.map(|(s, _)| s.id),
        viewport: resolved.and_then(|(_, v)| v),
        result,
        triangles,
    }
}

/// What recalibrating a scale would do, to show before it's done.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RescaleSummary {
    pub markups: usize,
    pub before: Totals,
    pub after: Totals,
}

#[derive(Debug)]
struct Entry {
    markup: Markup,
    measured: Measured,
    count_marker: Option<CompiledCountMarker>,
}

impl Entry {
    fn new(markup: Markup, scales: &ScaleStore) -> Self {
        let measured = measure(&markup, scales);
        let count_marker = compile_count_marker(&markup);
        Self { markup, measured, count_marker }
    }

    fn bounds(&self) -> Option<Rect> {
        let centres = self.markup.geometry.bounds()?;
        let Some(marker) = &self.count_marker else { return Some(centres) };
        let relative = marker.bounds(self.markup.style.width);
        let painted = Rect { min: centres.min + relative.min, max: centres.max + relative.max };
        if painted.min.is_finite() && painted.max.is_finite() { Some(painted) } else { Some(centres) }
    }

    fn count_extent_hit(&self, p: Pt, tolerance: f64) -> Option<Hit> {
        let marker = self.count_marker.as_ref()?;
        let Geometry::Points { pts } = &self.markup.geometry else { return None };
        let relative = marker.bounds(self.markup.style.width).expand(tolerance);
        if !relative.min.is_finite() || !relative.max.is_finite() { return None; }
        pts.iter().enumerate().filter(|(_, c)| relative.contains(p - **c))
            .min_by(|(_, a), (_, b)| a.dist(p).total_cmp(&b.dist(p)))
            .map(|(index, _)| Hit::Vertex { ring: 0, index })
    }
}

fn compile_count_marker(markup: &Markup) -> Option<CompiledCountMarker> {
    if markup.kind != MarkupKind::Count || !matches!(markup.geometry, Geometry::Points { .. }) { return None; }
    markup.style.count_marker.as_ref()?.compile_for_width(markup.style.width).ok()
}

type GroupKey = (PageIndex, MarkupGroupId);

fn group_key(markup: &Markup) -> Option<GroupKey> {
    Some((markup.page, markup.group_id?))
}

#[derive(Debug, Default)]
pub struct MarkupStore {
    entries: HashMap<MarkupId, Entry>,
    index: SpatialIndex,
    groups: HashMap<GroupKey, BTreeSet<MarkupId>>,
}

impl MarkupStore {
    /// A store of many markups at once, as read from a file.
    pub fn bulk(markups: impl IntoIterator<Item = Markup>, scales: &ScaleStore) -> MarkupStore {
        let entries: HashMap<MarkupId, Entry> =
            markups.into_iter().map(|m| (m.id, Entry::new(m, scales))).collect();
        let index = SpatialIndex::bulk(entries.values().filter_map(|e| Some((e.markup.id, e.markup.page, e.bounds()?))));
        let mut groups: HashMap<GroupKey, BTreeSet<MarkupId>> = HashMap::new();
        for (&id, entry) in &entries {
            if let Some(key) = group_key(&entry.markup) {
                groups.entry(key).or_default().insert(id);
            }
        }
        MarkupStore { entries, index, groups }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, id: MarkupId) -> Option<&Markup> {
        self.entries.get(&id).map(|e| &e.markup)
    }

    pub fn measured(&self, id: MarkupId) -> Option<&Measured> {
        self.entries.get(&id).map(|e| &e.measured)
    }

    /// Compiled explicit count artwork, or `None` for legacy/invalid artwork.
    pub fn compiled_count_marker(&self, id: MarkupId) -> Option<&CompiledCountMarker> {
        self.entries.get(&id)?.count_marker.as_ref()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Markup, &Measured)> {
        self.entries.values().map(|e| (&e.markup, &e.measured))
    }

    fn file(&mut self, id: MarkupId) {
        let Some(e) = self.entries.get(&id) else { return };
        match e.bounds() {
            Some(bounds) => self.index.set(id, e.markup.page, bounds),
            None => self.index.remove(id),
        }
    }

    /// IDs of all members of `group` on `page`, in stable order.
    pub fn group_members(&self, page: PageIndex, group: MarkupGroupId) -> impl Iterator<Item = MarkupId> + '_ {
        self.groups.get(&(page, group)).into_iter().flatten().copied()
    }

    fn file_group(&mut self, id: MarkupId, old: Option<GroupKey>, new: Option<GroupKey>) {
        if old == new { return; }
        if let Some(key) = old {
            if let Some(members) = self.groups.get_mut(&key) {
                members.remove(&id);
                if members.is_empty() { self.groups.remove(&key); }
            }
        }
        if let Some(key) = new {
            self.groups.entry(key).or_default().insert(id);
        }
    }

    /// Adds a markup, or replaces the one with its ID, giving that back.
    pub fn insert(&mut self, markup: Markup, scales: &ScaleStore) -> Option<Markup> {
        let id = markup.id;
        let new = group_key(&markup);
        let old = self.entries.insert(id, Entry::new(markup, scales)).map(|e| e.markup);
        self.file_group(id, old.as_ref().and_then(group_key), new);
        self.file(id);
        old
    }

    pub fn remove(&mut self, id: MarkupId) -> Option<Markup> {
        self.index.remove(id);
        let old = self.entries.remove(&id)?.markup;
        self.file_group(id, group_key(&old), None);
        Some(old)
    }

    /// Replaces a markup's geometry and measures it again: the one markup, so
    /// dragging a vertex stays quick however many others there are. Gives
    /// back the geometry it had.
    pub fn set_geometry(&mut self, id: MarkupId, geometry: Geometry, scales: &ScaleStore) -> Option<Geometry> {
        let e = self.entries.get_mut(&id)?;
        let old = std::mem::replace(&mut e.markup.geometry, geometry);
        if matches!(old, Geometry::Points { .. }) != matches!(e.markup.geometry, Geometry::Points { .. }) {
            e.count_marker = compile_count_marker(&e.markup);
        }
        e.measured = measure(&e.markup, scales);
        self.file(id);
        Some(old)
    }

    /// Changes only the group fields; geometry and quantities are unchanged.
    pub fn set_group(&mut self, id: MarkupId, group: Option<MarkupGroupId>, name: &str, angle: f64) {
        if let Some(entry) = self.entries.get_mut(&id) {
            let old = group_key(&entry.markup);
            entry.markup.group_id = group;
            entry.markup.group_name.clear();
            entry.markup.group_name.push_str(name);
            entry.markup.group_angle = angle;
            let new = group_key(&entry.markup);
            self.file_group(id, old, new);
        }
    }

    /// Changes a markup with `change` and measures it again, giving back what
    /// `change` returns.
    pub fn update<R>(&mut self, id: MarkupId, scales: &ScaleStore, change: impl FnOnce(&mut Markup) -> R) -> Option<R> {
        let e = self.entries.get_mut(&id)?;
        let old = group_key(&e.markup);
        let out = change(&mut e.markup);
        let new = group_key(&e.markup);
        e.measured = measure(&e.markup, scales);
        e.count_marker = compile_count_marker(&e.markup);
        self.file_group(id, old, new);
        self.file(id);
        Some(out)
    }

    /// Measures again every markup that used `scale` or now resolves to it,
    /// after it was recalibrated. Gives how many were.
    pub fn rescaled(&mut self, scale: ScaleId, scales: &ScaleStore) -> usize {
        let mut count = 0;
        for e in self.entries.values_mut() {
            let now = measure(&e.markup, scales);
            if e.measured.scale == Some(scale) || now.scale == Some(scale) {
                e.measured = now;
                count += 1;
            }
        }
        count
    }

    /// Measures every markup again, after the scales as a whole changed.
    pub fn remeasure(&mut self, scales: &ScaleStore) {
        for e in self.entries.values_mut() {
            e.measured = measure(&e.markup, scales);
        }
    }

    /// Measures again every markup on `page`, after its viewports changed.
    pub fn page_rescaled(&mut self, page: PageIndex, scales: &ScaleStore) -> usize {
        let mut count = 0;
        for e in self.entries.values_mut().filter(|e| e.markup.page == page) {
            e.measured = measure(&e.markup, scales);
            count += 1;
        }
        count
    }

    /// What replacing the scale with `new`'s ID by `new` would change: the
    /// markups using it, and their totals before and after. Changes nothing.
    pub fn preview_rescale(&self, new: &Scale) -> RescaleSummary {
        let mut summary = RescaleSummary::default();
        for e in self.entries.values().filter(|e| e.measured.scale == Some(new.id)) {
            summary.markups += 1;
            summary.before.add(&e.measured.result);
            summary.after.add(&quantity::quantities(&e.markup, Some(new)));
        }
        summary
    }

    /// Totals of the markups `include` picks.
    pub fn totals(&self, mut include: impl FnMut(&Markup) -> bool) -> Totals {
        self.entries.values().filter(|e| include(&e.markup)).map(|e| &e.measured.result).collect()
    }

    /// Markups on `page` whose bounds meet `area`.
    pub fn in_rect(&self, page: PageIndex, area: Rect) -> impl Iterator<Item = &Markup> + '_ {
        self.index.in_rect(page, area).filter_map(|id| self.get(id))
    }

    /// The markup part at `p` on `page` within `tolerance` points, whatever
    /// layer it's on.
    pub fn pick(&self, page: PageIndex, p: Pt, tolerance: f64) -> Option<(MarkupId, Hit)> {
        self.pick_in(page, p, tolerance, &LayerStack::default())
    }

    /// The markup part at `p` on `page` within `tolerance` points, leaving out
    /// markups on hidden or locked layers: vertices before midpoints before
    /// edges before insides, and among equals the one in front -- higher
    /// layer, then higher `z` -- then the smallest, so one drawn inside
    /// another can still be picked where nothing says which is in front.
    pub fn pick_in(&self, page: PageIndex, p: Pt, tolerance: f64, layers: &LayerStack) -> Option<(MarkupId, Hit)> {
        let rank = |h: &Hit| match h {
            Hit::Vertex { .. } => 0,
            Hit::Midpoint { .. } => 1,
            Hit::Edge { .. } => 2,
            Hit::Inside => 3,
        };
        self.index
            .near(page, p, tolerance)
            .filter_map(|id| {
                let entry = self.entries.get(&id)?;
                let m = &entry.markup;
                if !layers.is_editable(m) {
                    return None;
                }
                let (hit, extent_only) = match m.kind.measure().hit_test(m, p, tolerance) {
                    Some(hit) => (hit, false),
                    None => (entry.count_extent_hit(p, tolerance)?, true),
                };
                let size = entry.bounds().map_or(0.0, |b| b.area());
                Some(((rank(&hit), extent_only), layers.rank(m.layer), m.extras.z, size, id, hit))
            })
            .min_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)).then(a.3.total_cmp(&b.3)).then(a.4.cmp(&b.4)))
            .map(|(.., id, hit)| (id, hit))
    }

    /// Markups on `page` in the order to draw them, back first, leaving out
    /// those on hidden layers.
    pub fn stacked(&self, page: PageIndex, layers: &LayerStack) -> Vec<&Markup> {
        let mut shown: Vec<&Markup> = self.entries.values().map(|e| &e.markup).filter(|m| m.page == page && layers.shows(m)).collect();
        layers.sort_back_to_front(&mut shown);
        shown
    }

    /// `stacked`, each with how it measured.
    pub fn stacked_measured(&self, page: PageIndex, layers: &LayerStack) -> Vec<(&Markup, &Measured)> {
        let mut shown: Vec<&Entry> = self.entries.values().filter(|e| e.markup.page == page && layers.shows(&e.markup)).collect();
        shown.sort_by(|a, b| layers.stacking(&a.markup, &b.markup));
        shown.into_iter().map(|e| (&e.markup, &e.measured)).collect()
    }

    /// The markups on layer `id`, on any page.
    pub fn on_layer(&self, id: LayerId) -> impl Iterator<Item = &Markup> + '_ {
        self.entries.values().map(|e| &e.markup).filter(move |m| m.layer == id)
    }

    /// Every layer the markups are on, so layers a file's markups name can be
    /// listed when nothing recorded them.
    pub fn layers_used(&self) -> std::collections::BTreeSet<LayerId> {
        self.entries.values().map(|e| e.markup.layer).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markup::MarkupKind;

    fn page_box() -> Rect {
        Rect::from_corners(Pt::new(0.0, 0.0), Pt::new(1000.0, 1000.0))
    }

    fn square(x: f64, size: f64) -> Markup {
        let pts = vec![Pt::new(x, x), Pt::new(x + size, x), Pt::new(x + size, x + size), Pt::new(x, x + size)];
        Markup::new(0, MarkupKind::Area, Geometry::Polygon { pts, holes: vec![] })
    }

    fn scales(mpp: f64) -> (ScaleStore, ScaleId) {
        let mut scales = ScaleStore::default();
        let s = Scale::uniform(ScaleId::new(), mpp, "test").unwrap();
        let id = s.id;
        scales.set_scale(s);
        scales.set_page_scale(0, page_box(), id);
        (scales, id)
    }

    #[test]
    fn group_index_follows_page_and_membership_changes() {
        let scales = ScaleStore::default();
        let group = MarkupGroupId::new();
        let mut m = square(0.0, 10.0);
        m.group_id = Some(group);
        let id = m.id;
        let mut store = MarkupStore::bulk([m.clone()], &scales);
        let members = |store: &MarkupStore, page| store.group_members(page, group).collect::<Vec<_>>();
        assert_eq!(members(&store, 0), [id]);
        store.update(id, &scales, |m| m.page = 1).unwrap();
        assert!(members(&store, 0).is_empty());
        assert_eq!(members(&store, 1), [id]);
        store.insert(m, &scales).unwrap();
        assert!(members(&store, 1).is_empty());
        assert_eq!(members(&store, 0), [id]);
        store.set_group(id, None, "", 0.0);
        assert!(members(&store, 0).is_empty());
        store.set_group(id, Some(group), "Footings", 0.75);
        assert_eq!(members(&store, 0), [id]);
        store.remove(id).unwrap();
        assert!(members(&store, 0).is_empty());
    }

    #[test]
    fn quantities_follow_geometry_changes() {
        let (scales, id) = scales(1.0);
        let mut store = MarkupStore::default();
        let m = square(0.0, 10.0);
        let mid = m.id;
        store.insert(m, &scales);
        assert_eq!(store.measured(mid).unwrap().result.unwrap().area_m2, Some(100.0));
        assert_eq!(store.measured(mid).unwrap().scale, Some(id));
        let old = store.set_geometry(mid, square(0.0, 20.0).geometry, &scales).unwrap();
        assert_eq!(store.measured(mid).unwrap().result.unwrap().area_m2, Some(400.0));
        store.set_geometry(mid, old, &scales);
        assert_eq!(store.measured(mid).unwrap().result.unwrap().area_m2, Some(100.0), "undone");
    }

    #[test]
    fn recalibrating_previews_then_updates_every_markup_using_the_scale() {
        let (mut scales, id) = scales(1.0);
        let store_markups: Vec<Markup> = (0..42).map(|i| square(f64::from(i) * 20.0, 10.0)).collect();
        let mut store = MarkupStore::bulk(store_markups, &scales);
        let mut new = scales.scale(id).unwrap().clone();
        new.metres_per_point_x = 2.0;
        new.metres_per_point_y = 2.0;
        let summary = store.preview_rescale(&new);
        assert_eq!(summary.markups, 42);
        assert_eq!((summary.before.area_m2, summary.after.area_m2), (4200.0, 16800.0));
        assert_eq!(store.totals(|_| true).area_m2, 4200.0, "a preview changes nothing");

        let old = scales.set_scale(new).unwrap();
        assert_eq!(store.rescaled(id, &scales), 42);
        assert_eq!(store.totals(|_| true).area_m2, 16800.0);
        scales.set_scale(old);
        store.rescaled(id, &scales);
        assert_eq!(store.totals(|_| true).area_m2, 4200.0, "undone");
    }

    #[test]
    fn markups_on_an_uncalibrated_page_are_left_out_of_totals() {
        let mut store = MarkupStore::default();
        store.insert(square(0.0, 10.0), &ScaleStore::default());
        let totals = store.totals(|_| true);
        assert_eq!((totals.included, totals.excluded, totals.area_m2), (0, 1, 0.0));
        assert!(store.iter().all(|(_, m)| m.result.unwrap().uncalibrated));
    }

    #[test]
    fn picking_prefers_handles_then_the_smaller_shape() {
        let (scales, _) = scales(1.0);
        let big = square(0.0, 100.0);
        let small = square(40.0, 10.0);
        let (big_id, small_id) = (big.id, small.id);
        let store = MarkupStore::bulk([big, small], &scales);
        assert_eq!(store.pick(0, Pt::new(45.0, 45.0), 2.0), Some((small_id, Hit::Inside)));
        assert_eq!(store.pick(0, Pt::new(20.0, 20.0), 2.0), Some((big_id, Hit::Inside)));
        assert_eq!(store.pick(0, Pt::new(100.5, 99.0), 2.0), Some((big_id, Hit::Vertex { ring: 0, index: 2 })));
        assert_eq!(store.pick(0, Pt::new(500.0, 500.0), 2.0), None);
        assert_eq!(store.in_rect(0, Rect::from_corners(Pt::new(45.0, 45.0), Pt::new(46.0, 46.0))).count(), 2);
    }

    #[test]
    fn picking_skips_hidden_and_locked_layers_and_prefers_the_front() {
        let (scales, _) = scales(1.0);
        let mut back = square(0.0, 100.0);
        let mut front = square(0.0, 100.0);
        back.extras.z = crate::ZOrder(0);
        front.extras.z = crate::ZOrder(1);
        let mut layers = LayerStack::default();
        let notes = layers.add("Notes");
        front.layer = notes;
        let (back_id, front_id) = (back.id, front.id);
        let store = MarkupStore::bulk([back, front], &scales);
        let at = Pt::new(50.0, 50.0);
        assert_eq!(store.pick_in(0, at, 2.0, &layers).map(|p| p.0), Some(front_id), "the higher layer wins");
        layers.set_locked(notes, true);
        assert_eq!(store.pick_in(0, at, 2.0, &layers).map(|p| p.0), Some(back_id), "locked: picked through");
        layers.set_locked(notes, false);
        layers.set_visible(notes, false);
        assert_eq!(store.pick_in(0, at, 2.0, &layers).map(|p| p.0), Some(back_id), "hidden: picked through");
        assert_eq!(store.stacked(0, &layers).len(), 1);
        layers.set_visible(notes, true);
        layers.move_to(notes, 0);
        assert_eq!(store.stacked(0, &layers).last().map(|m| m.id), Some(back_id), "layer order sets what's in front");
        assert_eq!(store.pick_in(0, at, 2.0, &layers).map(|p| p.0), Some(back_id));
        assert_eq!(store.layers_used().len(), 2);
        assert_eq!(store.on_layer(notes).count(), 1);
    }
}
