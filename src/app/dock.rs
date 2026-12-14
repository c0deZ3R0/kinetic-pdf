//! Sidebar dock model and preference normalization.
//!
//! Every tab belongs to one rail and one slot, even while hidden. Each slot
//! shows at most one of its assigned tabs.
//!
//! PATH: src/app/dock.rs
//! CONSUMED BY: app sidebar layout and prefs.

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const DEFAULT_WIDTH: f32 = 288.0;
const MIN_WIDTH: f32 = 264.0;
const MAX_WIDTH: f32 = 640.0;
const DEFAULT_RATIO: f32 = 0.5;
const MIN_RATIO: f32 = 0.1;
const MAX_RATIO: f32 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Upper,
    Lower,
}

impl Slot {
    fn other(self) -> Self {
        match self {
            Self::Upper => Self::Lower,
            Self::Lower => Self::Upper,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Tab {
    #[default]
    Details,
    Tools,
    Find,
    Scale,
    Layers,
    Pins,
    Signatures,
    Markdown,
}

impl Tab {
    pub const ALL: [Self; 8] = [Self::Details, Self::Tools, Self::Find, Self::Scale, Self::Layers, Self::Pins, Self::Signatures, Self::Markdown];
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct DockLayout {
    left: Rail,
    right: Rail,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Rail {
    tabs: Vec<Tab>,
    lower_tabs: BTreeSet<Tab>,
    upper: Option<Tab>,
    lower: Option<Tab>,
    width: f32,
    ratio: f32,
}

impl Default for Rail {
    fn default() -> Self {
        Self { tabs: Vec::new(), lower_tabs: BTreeSet::new(), upper: None, lower: None,
            width: DEFAULT_WIDTH, ratio: DEFAULT_RATIO }
    }
}

impl Default for DockLayout {
    fn default() -> Self {
        Self { left: Rail { tabs: Tab::ALL.to_vec(), ..Rail::default() }, right: Rail::default() }
    }
}

impl Rail {
    fn slot(&self, tab: Tab) -> Slot {
        if self.lower_tabs.contains(&tab) { Slot::Lower } else { Slot::Upper }
    }

    fn assign(&mut self, tab: Tab, slot: Slot) {
        match slot {
            Slot::Upper => { self.lower_tabs.remove(&tab); }
            Slot::Lower => { self.lower_tabs.insert(tab); }
        }
    }

    fn selection(&self, slot: Slot) -> Option<Tab> {
        match slot {
            Slot::Upper => self.upper,
            Slot::Lower => self.lower,
        }
    }

    fn select(&mut self, slot: Slot, tab: Option<Tab>) -> bool {
        let selection = match slot {
            Slot::Upper => &mut self.upper,
            Slot::Lower => &mut self.lower,
        };
        std::mem::replace(selection, tab) != tab
    }
}

impl DockLayout {
    fn side(&self, side: Side) -> &Rail {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    fn side_mut(&mut self, side: Side) -> &mut Rail {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    fn locate(&self, tab: Tab) -> (Side, usize) {
        if let Some(index) = self.left.tabs.iter().position(|&t| t == tab) {
            (Side::Left, index)
        } else {
            (Side::Right, self.right.tabs.iter().position(|&t| t == tab).expect("every tab has a rail"))
        }
    }

    /// Remove a tab from its rail and return whether it was showing.
    fn remove(&mut self, side: Side, index: usize) -> bool {
        let rail = self.side_mut(side);
        let tab = rail.tabs.remove(index);
        let slot = rail.slot(tab);
        rail.lower_tabs.remove(&tab);
        rail.selection(slot) == Some(tab) && rail.select(slot, None)
    }

    pub fn rail(&self, side: Side) -> &[Tab] {
        &self.side(side).tabs
    }

    pub fn visible(&self, side: Side, slot: Slot) -> Option<Tab> {
        self.side(side).selection(slot)
    }

    pub fn is_visible(&self, tab: Tab) -> bool {
        let rail = self.side(self.locate(tab).0);
        rail.selection(rail.slot(tab)) == Some(tab)
    }

    pub fn reveal(&mut self, tab: Tab) -> bool {
        let rail = self.side_mut(self.locate(tab).0);
        rail.select(rail.slot(tab), Some(tab))
    }

    pub fn toggle(&mut self, tab: Tab) -> bool {
        let rail = self.side_mut(self.locate(tab).0);
        let slot = rail.slot(tab);
        let show = rail.selection(slot) != Some(tab);
        rail.select(slot, show.then_some(tab))
    }

    /// Insert at `index` in the destination rail with `tab` excluded. Inherit
    /// the following tab's slot, or the preceding one's at the end. An empty
    /// rail starts in Upper. A showing tab takes over its new slot; a hidden
    /// tab does not change what's showing.
    pub fn move_to(&mut self, tab: Tab, side: Side, index: usize) -> bool {
        let (source, old_index) = self.locate(tab);
        let index = index.min(self.rail(side).len() - usize::from(source == side));
        if source == side && old_index == index { return false; }

        let showing = self.remove(source, old_index);
        let rail = self.side_mut(side);
        let slot = rail.tabs.get(index).or_else(|| rail.tabs.last())
            .map_or(Slot::Upper, |&neighbor| rail.slot(neighbor));
        rail.tabs.insert(index, tab);
        rail.assign(tab, slot);
        if showing { rail.select(slot, Some(tab)); }
        true
    }

    /// Show `tab` in the requested slot and `target` in the other one on
    /// the target's side. Reject a side that's already showing two tabs.
    pub fn split(&mut self, tab: Tab, target: Tab, slot: Slot) -> bool {
        if tab == target { return false; }
        let (side, target_index) = self.locate(target);
        let rail = self.side(side);
        if rail.upper.is_some() && rail.lower.is_some() { return false; }

        let (source, source_index) = self.locate(tab);
        if source != side {
            self.remove(source, source_index);
            let index = target_index + usize::from(slot == Slot::Lower);
            self.side_mut(side).tabs.insert(index, tab);
        }
        let rail = self.side_mut(side);
        rail.assign(tab, slot);
        rail.assign(target, slot.other());
        rail.select(slot, Some(tab));
        rail.select(slot.other(), Some(target));
        true
    }

    pub fn width(&self, side: Side) -> f32 {
        self.side(side).width
    }

    pub fn set_width(&mut self, side: Side, width: f32) -> bool {
        let rail = self.side_mut(side);
        set_dimension(&mut rail.width, width, MIN_WIDTH, MAX_WIDTH)
    }

    pub fn ratio(&self, side: Side) -> f32 {
        self.side(side).ratio
    }

    /// The upper slot's share of the sidebar height when both slots show.
    pub fn set_ratio(&mut self, side: Side, ratio: f32) -> bool {
        let rail = self.side_mut(side);
        set_dimension(&mut rail.ratio, ratio, MIN_RATIO, MAX_RATIO)
    }
}

fn set_dimension(current: &mut f32, value: f32, min: f32, max: f32) -> bool {
    if !value.is_finite() { return false; }
    let value = value.clamp(min, max);
    std::mem::replace(current, value) != value
}

impl<'de> Deserialize<'de> for DockLayout {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Decode each dock field independently. Unknown tabs, stale selections
        // and bad values must not invalidate the rest of the preferences file.
        let value = Value::deserialize(deserializer)?;
        let mut seen = BTreeSet::new();
        let mut read_rail = |value: &Value| {
            let mut rail = Rail::default();
            rail.tabs.extend(read_tabs(&value["tabs"]).filter(|tab| seen.insert(*tab)));
            rail.lower_tabs.extend(read_tabs(&value["lower_tabs"]).filter(|tab| rail.tabs.contains(tab)));
            let selected = |key: &str, slot| {
                read_tab(&value[key]).filter(|&tab| rail.tabs.contains(&tab) && rail.slot(tab) == slot)
            };
            (rail.upper, rail.lower) = (selected("upper", Slot::Upper), selected("lower", Slot::Lower));
            rail
        };
        let mut layout = Self { left: read_rail(&value["left"]), right: read_rail(&value["right"]) };
        layout.left.tabs.extend(Tab::ALL.into_iter().filter(|tab| !seen.contains(tab)));
        for (side, key) in [(Side::Left, "left"), (Side::Right, "right")] {
            if let Some(width) = value[key]["width"].as_f64() {
                layout.set_width(side, width.clamp(f64::from(MIN_WIDTH), f64::from(MAX_WIDTH)) as f32);
            }
            if let Some(ratio) = value[key]["ratio"].as_f64() {
                layout.set_ratio(side, ratio.clamp(f64::from(MIN_RATIO), f64::from(MAX_RATIO)) as f32);
            }
        }
        Ok(layout)
    }
}

fn read_tabs(value: &Value) -> impl Iterator<Item = Tab> + '_ {
    value.as_array().into_iter().flatten().filter_map(read_tab)
}

fn read_tab(value: &Value) -> Option<Tab> {
    Tab::deserialize(value).ok()
}

#[cfg(test)]
mod tests {
    use super::{Side::*, Slot::*, Tab::*, *};

    #[test]
    fn default_rail_is_collapsed_and_reveal_only_changes_its_slot() {
        let mut dock = DockLayout::default();
        assert_eq!(dock.rail(Left), Tab::ALL);
        assert!(dock.rail(Right).is_empty());
        assert!(Tab::ALL.into_iter().all(|tab| !dock.is_visible(tab)));
        assert!(dock.reveal(Find));
        assert!(!dock.reveal(Find));
        assert!(dock.toggle(Tools));
        assert_eq!(dock.visible(Left, Upper), Some(Tools));
        assert!(dock.toggle(Tools));
        assert_eq!(dock.visible(Left, Upper), None);
    }

    #[test]
    fn moves_use_source_excluded_indices_and_keep_the_moved_tabs_visibility() {
        let mut dock = DockLayout::default();
        dock.reveal(Tools);
        assert!(dock.move_to(Tools, Left, 3));
        assert_eq!(dock.rail(Left), [Details, Find, Scale, Tools, Layers, Pins, Signatures, Markdown]);
        assert_eq!(dock.visible(Left, Upper), Some(Tools));
        assert!(!dock.move_to(Tools, Left, 3));
        dock.move_to(Tools, Right, usize::MAX);
        assert_eq!(dock.visible(Left, Upper), None);
        assert_eq!(dock.visible(Right, Upper), Some(Tools));
        dock.split(Pins, Tools, Lower);
        dock.move_to(Find, Right, 1);
        assert_eq!(dock.rail(Right), [Tools, Find, Pins]);
        assert!(!dock.is_visible(Find));
        assert_eq!(dock.visible(Right, Lower), Some(Pins));
        dock.reveal(Find);
        assert_eq!(dock.visible(Right, Lower), Some(Find));
        dock.reveal(Layers);
        dock.move_to(Layers, Right, usize::MAX);
        assert_eq!(dock.visible(Right, Lower), Some(Layers));
        assert_eq!(dock.visible(Right, Upper), Some(Tools));
        assert_eq!(dock.visible(Left, Upper), None);
    }

    #[test]
    fn split_shows_both_and_rejects_self_and_full_sides() {
        let mut dock = DockLayout::default();
        dock.move_to(Find, Right, 0);
        dock.reveal(Pins);
        assert!(dock.split(Pins, Find, Upper));
        assert_eq!(dock.rail(Right), [Pins, Find]);
        assert_eq!(dock.visible(Left, Upper), None);
        assert_eq!(dock.visible(Right, Upper), Some(Pins));
        assert_eq!(dock.visible(Right, Lower), Some(Find));
        let unchanged = dock.clone();
        assert!(!dock.split(Find, Find, Upper));
        assert!(!dock.split(Tools, Find, Lower));
        assert!(!dock.split(Pins, Find, Lower));
        assert_eq!(dock, unchanged);
        dock.toggle(Pins);
        assert!(dock.split(Pins, Find, Lower));
        dock.toggle(Find);
        assert_eq!(dock.visible(Right, Upper), None);
        assert_eq!(dock.visible(Right, Lower), Some(Pins));
        dock.reveal(Find);
        assert_eq!(dock.visible(Right, Upper), Some(Find));
    }

    #[test]
    fn dimensions_are_bounded_independently_and_ignore_non_finite_input() {
        let mut dock = DockLayout::default();
        dock.set_width(Left, 0.0);
        dock.set_width(Right, 10000.0);
        dock.set_ratio(Left, 100.0);
        dock.set_ratio(Right, -100.0);
        assert!(!dock.set_width(Left, f32::INFINITY));
        assert!(!dock.set_ratio(Right, f32::NAN));
        assert_eq!(dock.width(Left), MIN_WIDTH);
        assert_eq!(dock.width(Right), MAX_WIDTH);
        assert_eq!(dock.ratio(Left), MAX_RATIO);
        assert_eq!(dock.ratio(Right), MIN_RATIO);
    }

    #[test]
    fn malformed_layout_repairs_membership_assignments_and_dimensions() {
        let mut dock: DockLayout = serde_json::from_str(r#"{
            "left": {"tabs":["Pins", "Unknown", 3, "Pins"], "lower_tabs":["Pins", "Tools"],
                     "upper":"Pins", "lower":"Pins", "width":1, "ratio":null},
            "right":{"tabs":["Find", "Pins", "Details"], "lower_tabs":"bad",
                     "upper":"Find", "lower":"Pins", "width":1e100, "ratio":2}
        }"#).unwrap();
        assert_eq!(dock.rail(Left), [Pins, Tools, Scale, Layers, Signatures, Markdown]);
        assert_eq!(dock.rail(Right), [Find, Details]);
        assert_eq!(dock.visible(Left, Upper), None);
        assert_eq!(dock.visible(Left, Lower), Some(Pins));
        assert_eq!(dock.visible(Right, Upper), Some(Find));
        assert_eq!(dock.visible(Right, Lower), None);
        dock.reveal(Tools);
        assert_eq!(dock.visible(Left, Upper), Some(Tools));
        assert_eq!(dock.width(Left), MIN_WIDTH);
        assert_eq!(dock.width(Right), MAX_WIDTH);
        assert_eq!(dock.ratio(Left), DEFAULT_RATIO);
        assert_eq!(dock.ratio(Right), MAX_RATIO);
    }
}
