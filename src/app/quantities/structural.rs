//! Structural markup groups and their summaries in the Quantities table.
//!
//! Structural parents are display entries, not document rows. Logical headings
//! total the underlying leaves once, regardless of whether parents are open.
//!
//! PATH: src/app/quantities/structural.rs
//! CONSUMED BY: the Quantities table and its tests.

use std::cmp::Ordering;
use std::collections::HashMap;

use markup_model::MarkupGroupId;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct GroupKey {
    pub(super) page: usize,
    pub(super) id: MarkupGroupId,
}

pub(super) struct Parent {
    pub(super) key: GroupKey,
    pub(super) name: String,
    pub(super) members: Vec<Row>,
    pub(super) summary: Summary,
    pub(super) representative: MarkupId,
    pub(super) editable: bool,
    description: Option<String>,
    author: Option<String>,
    common_kind: Option<&'static str>,
    taken: (usize, i64, (u8, u128)),
}

impl Parent {
    pub(super) fn row_id(&self) -> RowId {
        RowId::Measure(self.representative)
    }

    pub(super) fn name(&self) -> &str {
        if self.name.is_empty() { "Unnamed group" } else { &self.name }
    }

    /// A parent files as a unit, under a shared member value or a mixed heading.
    pub(super) fn description(&self) -> &str {
        self.description.as_deref().unwrap_or("Mixed descriptions")
    }

    pub(super) fn author(&self) -> &str {
        self.author.as_deref().unwrap_or("Mixed authors")
    }

    pub(super) fn kind(&self) -> &str {
        self.common_kind.unwrap_or("Mixed kinds")
    }

    fn add(&mut self, row: Row) {
        if self.description.as_deref() != Some(row.label.as_str()) { self.description = None; }
        if self.author.as_deref() != Some(row.author.as_str()) { self.author = None; }
        if self.common_kind != Some(row.kind.label()) { self.common_kind = None; }
        self.taken = self.taken.min(row.taken());
        self.summary.add(&row);
        self.members.push(row);
    }
}

pub(super) enum Entry {
    Leaf(Row),
    Group(Parent),
}

impl Entry {
    pub(super) fn leaves(&self) -> &[Row] {
        match self { Self::Leaf(r) => std::slice::from_ref(r), Self::Group(g) => &g.members }
    }

    fn name(&self) -> &str {
        match self { Self::Leaf(r) => &r.name, Self::Group(g) => g.name() }
    }

    fn description(&self) -> &str {
        match self { Self::Leaf(r) => &r.label, Self::Group(g) => g.description() }
    }

    fn author(&self) -> &str {
        match self { Self::Leaf(r) => &r.author, Self::Group(g) => g.author() }
    }

    fn kind(&self) -> &str {
        match self { Self::Leaf(r) => r.kind.label(), Self::Group(g) => g.kind() }
    }

    fn page(&self) -> usize {
        self.leaves()[0].page
    }

    fn number(&self, column: usize) -> Option<f64> {
        match self { Self::Leaf(r) => r.number(column), Self::Group(g) => g.summary.number(column) }
    }

    fn taken(&self) -> (usize, i64, (u8, u128)) {
        match self { Self::Leaf(row) => row.taken(), Self::Group(group) => group.taken }
    }

    fn order(&self, other: &Self, sort: Option<Sort>) -> Ordering {
        let tied = || self.taken().cmp(&other.taken());
        let Some(Sort { column, descending }) = sort else { return tied() };
        let text = match column {
            0 => Some(self.name().to_lowercase().cmp(&other.name().to_lowercase())),
            1 => Some(self.description().to_lowercase().cmp(&other.description().to_lowercase())),
            2 => Some(self.author().to_lowercase().cmp(&other.author().to_lowercase())),
            3 => Some(self.kind().cmp(other.kind())),
            4 => Some(self.page().cmp(&other.page())),
            _ => None,
        };
        let order = match text {
            Some(order) if descending => order.reverse(),
            Some(order) => order,
            None => compare(self.number(column), other.number(column), descending),
        };
        order.then_with(tied)
    }

    fn heading(&self, by: GroupBy) -> String {
        if let Self::Leaf(r) = self { return r.group(by); }
        let text = match by {
            GroupBy::None => "",
            GroupBy::Name => self.name(),
            GroupBy::Description if self.description().is_empty() => "No description",
            GroupBy::Description => self.description(),
            GroupBy::Author if self.author().is_empty() => "No name",
            GroupBy::Author => self.author(),
            GroupBy::Kind => self.kind(),
            GroupBy::Page => return format!("Page {}", self.page() + 1),
        };
        text.to_owned()
    }
}

/// Build structural parents before applying logical grouping, so even members
/// with different names or kinds stay under one parent. The input is already
/// sorted, which also orders each parent's breakdown.
pub(super) fn sections(
    rows: Vec<Row>, sort: Option<Sort>, session: Option<&Session>,
) -> Vec<(String, Vec<Entry>)> {
    let mut entries = Vec::new();
    let mut by_key = HashMap::<GroupKey, usize>::new();
    for row in rows {
        let m = match row.id {
            RowId::Measure(id) => session.and_then(|s| s.measures().get(id)),
            _ => None,
        };
        let Some((key, m, editable)) = m.and_then(|m| {
            m.group_id.zip(session).map(|(id, s)| (GroupKey { page: row.page, id }, m, s.layers().is_editable(m)))
        }) else {
            entries.push(Entry::Leaf(row));
            continue;
        };
        let at = *by_key.entry(key).or_insert_with(|| {
            let at = entries.len();
            entries.push(Entry::Group(Parent {
                key, name: m.group_name.clone(), members: Vec::new(), summary: Summary::default(), representative: m.id, editable,
                description: Some(row.label.clone()), author: Some(row.author.clone()), common_kind: Some(row.kind.label()), taken: row.taken(),
            }));
            at
        });
        let Entry::Group(group) = &mut entries[at] else { unreachable!("indexed a structural group") };
        // Keep selection/rename identity and the source of the name stable even
        // when the user sorts the breakdown differently.
        if m.id < group.representative {
            group.representative = m.id;
            group.name.clone_from(&m.group_name);
        }
        group.editable &= editable;
        group.add(row);
    }
    if !by_key.is_empty() {
        entries.sort_by(|a, b| a.order(b, sort));
    }

    let by = GroupBy::of_column(sort);
    let mut sections: Vec<(String, Vec<Entry>)> = Vec::new();
    let mut by_name = HashMap::new();
    for entry in entries {
        let name = entry.heading(by);
        let at = *by_name.entry(name.clone()).or_insert_with(|| {
            let at = sections.len();
            sections.push((name, Vec::new()));
            at
        });
        sections[at].1.push(entry);
    }
    sections
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dimension { Length, Area, Perimeter, Volume, Count }

impl Dimension {
    fn from_column(column: usize) -> Option<Self> {
        use Dimension::*;
        match column { 6 => Some(Length), 7 => Some(Area), 8 => Some(Perimeter), 10 => Some(Volume), 11 => Some(Count), _ => None }
    }

    fn number(self, q: Quantities) -> Option<f64> {
        match self {
            Self::Length => q.length_m,
            Self::Area => q.area_m2,
            Self::Perimeter => q.perimeter_m,
            Self::Volume => q.volume_m3,
            Self::Count => q.count.map(|n| n as f64),
        }
    }

    fn format(self, value: f64, units: &DisplayUnits, precision: Precision) -> String {
        match self {
            Self::Length | Self::Perimeter => format_length(value, units.length, precision),
            Self::Area => format_area(value, units.area, precision),
            Self::Volume => format_volume(value, units.volume, precision),
            Self::Count => group_thousands(value, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Amount {
    #[default]
    Blank,
    Complete(f64),
    NoScale,
    Incomplete,
}

impl Amount {
    fn add(self, other: Self) -> Self {
        use Amount::*;
        match (self, other) {
            (Incomplete, _) | (_, Incomplete) => Incomplete,
            (NoScale, _) | (_, NoScale) => NoScale,
            (Blank, amount) | (amount, Blank) => amount,
            (Complete(a), Complete(b)) if (a + b).is_finite() => Complete(a + b),
            _ => Incomplete,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Primary {
    Additive(Dimension),
    NonAdditive,
    Mixed,
}

#[derive(Default)]
pub(super) struct Summary {
    sums: [Amount; 5],
    primary: Option<Primary>,
    non_additive: Amount,
}

impl Summary {
    pub(super) fn add(&mut self, row: &Row) {
        use Dimension::*;
        let RowKind::Measure(kind) = row.kind else { return };
        let (primary, dimensions): (_, &[_]) = match kind {
            MarkupKind::Length | MarkupKind::Polylength => (Primary::Additive(Length), &[Length]),
            MarkupKind::Area => (Primary::Additive(Area), &[Area, Perimeter]),
            MarkupKind::Perimeter => (Primary::Additive(Perimeter), &[Area, Perimeter]),
            MarkupKind::Volume => (Primary::Additive(Volume), &[Area, Perimeter, Volume]),
            MarkupKind::Count => (Primary::Additive(Count), &[Count]),
            MarkupKind::Angle | MarkupKind::Radius | MarkupKind::Diameter => (Primary::NonAdditive, &[]),
            // Modern drawings also use RowKind::Measure. They have no quantity.
            _ => return,
        };
        let amount = |dimension: Dimension| match row.result {
            Ok(q) if q.uncalibrated => Amount::NoScale,
            Ok(q) => dimension.number(q).filter(|n| n.is_finite()).map_or(Amount::Incomplete, Amount::Complete),
            Err(_) => Amount::Incomplete,
        };
        for &dimension in dimensions {
            let sum = &mut self.sums[dimension as usize];
            *sum = sum.add(amount(dimension));
        }
        if primary == Primary::NonAdditive {
            self.non_additive = self.non_additive.add(match row.result {
                Ok(q) if q.uncalibrated => Amount::NoScale,
                Ok(_) => Amount::Blank,
                Err(_) => Amount::Incomplete,
            });
        }
        self.primary = Some(match self.primary {
            Some(previous) if previous != primary => Primary::Mixed,
            _ => primary,
        });
    }

    fn amount(&self, column: usize) -> (Option<Dimension>, Amount) {
        let dimension = if column == 5 {
            match self.primary { Some(Primary::Additive(d)) => Some(d), _ => None }
        } else {
            Dimension::from_column(column)
        };
        let amount = dimension.map_or_else(
            || if column == 5 && self.primary == Some(Primary::NonAdditive) { self.non_additive } else { Amount::Blank },
            |d| self.sums[d as usize],
        );
        (dimension, amount)
    }

    fn number(&self, column: usize) -> Option<f64> {
        match self.amount(column).1 { Amount::Complete(n) => Some(n), _ => None }
    }

    pub(super) fn cell(&self, column: usize, units: &DisplayUnits, precision: Precision) -> String {
        if column == 5 && self.primary == Some(Primary::Mixed) { return "Mixed".to_owned(); }
        match self.amount(column) {
            (Some(d), Amount::Complete(n)) => d.format(n, units, precision),
            (_, Amount::NoScale) => "No scale".to_owned(),
            (_, Amount::Incomplete) => "Incomplete".to_owned(),
            _ => String::new(),
        }
    }

    pub(super) fn notice(&self, column: usize) -> Option<&'static str> {
        if column == 5 && self.primary == Some(Primary::Mixed) {
            return Some("Different kinds of quantities don't have one total. See the separate columns or expand the group.");
        }
        match self.amount(column).1 {
            Amount::NoScale => Some("At least one applicable measurement has no scale. A partial sum is not shown."),
            Amount::Incomplete => Some("An applicable measurement has no usable value. A partial sum is not shown."),
            _ => None,
        }
    }
}
