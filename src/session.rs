//! The open document's highlights and markups, and every change to them.
//!
//! The UI never edits them directly: it hands the session a `Command`, which
//! the session applies and remembers, so any change can be undone and redone.
//! Structural group edits change membership, names and orientation metadata
//! in the modern markup store without rewriting member geometry. Linked text edits
//! refresh all dependent frame snapshots in the same undo step.
//! Save plans are diffed against the saved state, including scale changes
//! that affect measurement appearances, so undoing back to the saved state
//! leaves nothing to save. An open split path plans replacements on one page
//! and applies them together as a batch. Measurements to write are listed
//! back to front by page, in the window's stacking order. A new measurement
//! goes in front of its layer on its page; when no stacking place is left
//! there, that run is renumbered in the same undo step, leaving markups that
//! can't be written again (`pinned_in_place`) where they are.
//!
//! Each highlight and markup has a `uid` for as long as the document is open.
//! A save moves annotations within the file, so their keys change; the session
//! matches the pages read back after a save to the same uids, so selection,
//! undo and edits made while the save was running all carry on.
//!
//! Nothing here runs per frame: each command costs a pass over the document's
//! highlights and markups at most. Assistant reads can capture just one page's
//! highlight edits and the categories of changes its raster won't show.
//!
//! PATH: src/session.rs
//! CONSUMED BY: app and session tests; persistent signature protection is
//! independent of temporary save/failure editing blocks. Hydration remains allowed.

mod story;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use markup_model::split::{split_markup, SplitResult};
use markup_model::{geom, LayerId, LayerStack, MarkupGroupId, MarkupId, MarkupStore, Pt};

use crate::domain::{AnnotEdit, AnnotKey, Changes, DrawStyle, Erasure, Highlight, Markup, MeasureChanges, MeasureMarkup, NewHighlight, PdfBox, Rgb, ScaleChanges, ScaleStore};

/// Undo steps kept. Older ones are forgotten.
pub const HISTORY: usize = 1000;

/// A highlight as displayed.
#[derive(Clone, Debug)]
pub struct HighlightEntry {
    pub uid: u64,
    pub hl: Highlight,
}

impl HighlightEntry {
    /// Not in the file yet.
    pub fn is_new(&self) -> bool {
        self.hl.key.is_none()
    }
}

/// A markup as displayed.
#[derive(Clone, Debug)]
pub struct MarkupEntry {
    pub uid: u64,
    pub markup: Markup,
}

/// The outcome of applying a split path to the editable markups on a page.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SplitSummary {
    pub(crate) split: usize,
    pub(crate) unsupported: BTreeSet<&'static str>,
}

/// A change the user makes.
#[derive(Clone, Debug)]
pub enum Command {
    SetPageLabels(Vec<Option<String>>),
    SetPins(Vec<crate::pins::Pin>),
    MovePin { id: String, position: [f32; 2] },
    /// New highlights, one per page a selection covers, undone together.
    AddHighlights(Vec<Highlight>),
    AddMarkup(Markup),
    /// A highlight's or markup's note, and its colour while it isn't in the
    /// file: a saved one may carry an appearance written elsewhere, which
    /// would keep showing the old colour.
    EditNote { uid: u64, comment: String, color: Rgb },
    /// Whose a highlight or markup is, typed into the table's author column.
    /// Its own command rather than part of `EditNote`, which comes from the
    /// popup and leaves the author as it stands.
    SetAuthor { uid: u64, author: String },
    Remove(u64),
    /// How a drawn markup looks and what it is called, from the details
    /// panel. Its shape, page and author stay as they are.
    ///
    /// Only reaches a markup this session drew and hasn't written yet: one
    /// the file holds is shown by the appearance stream already in it, which
    /// nothing here rewrites, so changing it would show one thing on screen
    /// and keep another in the file. `EditNote` holds a colour back for the
    /// same reason.
    Restyle { uid: u64, look: Box<Look> },
    /// The document's scales and viewports, as a whole: calibrating a page,
    /// giving pages another page's scale, naming a region. The caller changes
    /// a copy of `scales()` and hands it back, so every way of changing them
    /// undoes the same way. They are small: a few scales and viewports.
    SetScales(ScaleStore),
    /// The document's layers as a whole: one added, renamed, taken out,
    /// turned off, locked or moved. Like `SetScales`, the caller changes a
    /// copy of `layers()` and hands it back, so every way of changing them
    /// undoes the same way. Markups on a layer taken out are refiled with
    /// `ChangeMeasure`, in the same `Batch`.
    SetLayers(LayerStack),
    /// A measurement just drawn.
    AddMeasure(Box<MeasureMarkup>),
    /// A measurement changed: a vertex moved, a label typed, a depth set.
    ChangeMeasure(Box<MeasureMarkup>),
    RemoveMeasure(MarkupId),
    /// Make a new group from the selection, keeping any touched groups whole.
    GroupMarkups(Vec<MarkupId>),
    /// Dissolve every group touched by the selection.
    UngroupMarkups(Vec<MarkupId>),
    /// Set the name on the entire group containing `member`.
    RenameGroup { member: MarkupId, name: String },
    /// Several changes made as one, from the details panel editing several
    /// things picked out at once: one step to undo, however many it changed.
    /// Those that change nothing are left out of it, and a batch that changes
    /// nothing at all is no step.
    Batch(Vec<Command>),
    /// A markup this session drew, moved across its page by `by`, in PDF
    /// user space. One the file holds stays where it is, for the reason
    /// `Restyle` gives: the file's own appearance would keep showing it
    /// where it was.
    MoveMarkup { uid: u64, by: [f32; 2] },
    /// A markup this session drew, given new points: turned or stretched.
    /// Its box follows them. One the file holds stays as it is, as for
    /// `MoveMarkup`.
    Reshape { uid: u64, points: Vec<[f32; 2]> },
    /// Part of a page's own drawing erased. It shows as paper at once, and
    /// is written into the page by the next save, after which it is the
    /// file's and can't be undone.
    Erase(Erasure),
}

#[derive(Clone, Debug)]
enum Item {
    Highlight(Highlight),
    Markup(Markup),
}

/// What an edit can change about a highlight or a markup without touching
/// where it sits on the page: what it says, the colour it says it in, and
/// whose it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub comment: String,
    pub color: Rgb,
    pub author: String,
}

/// How a drawn markup looks, and what it is called in the quantities list:
/// everything the details panel sets on one, and nothing about where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub color: Rgb,
    pub width: f32,
    pub style: DrawStyle,
    pub name: String,
    pub comment: String,
}

#[derive(Clone, Debug)]
struct GroupState {
    id: Option<MarkupGroupId>,
    name: String,
    angle: f64,
}

#[derive(Clone, Debug)]
enum GroupEdit {
    /// New groups and detached members start unnamed and unrotated.
    Reset(Option<MarkupGroupId>),
    Rename(String),
}

#[derive(Clone, Debug)]
enum Step {
    StorySheets(usize),
    PageLabels { before: Vec<Option<String>>, after: Vec<Option<String>> },
    Pinned { before: Vec<crate::pins::Pin>, after: Vec<crate::pins::Pin> },
    MovedPin { id: String, before: [f32; 2], after: [f32; 2] },
    Added(Vec<u64>),
    Removed(u64),
    Edited { uid: u64, before: Note, after: Note },
    /// A drawn markup restyled or renamed.
    Restyled { uid: u64, before: Box<Look>, after: Box<Look> },
    Scaled { before: Box<ScaleStore>, after: Box<ScaleStore> },
    Layered { before: Box<LayerStack>, after: Box<LayerStack> },
    /// A measurement added, taken out, or changed: `before` is how it stood,
    /// `after` how it stands, either being `None` for one that wasn't there.
    Measured { id: MarkupId, before: Option<Box<MeasureMarkup>>, after: Option<Box<MeasureMarkup>> },
    Grouped { before: Vec<(MarkupId, GroupState)>, after: GroupEdit },
    /// A `Command::Batch`: its steps, undone last first.
    Batch(Vec<Step>),
    /// A drawn markup moved across its page.
    Moved { uid: u64, by: [f32; 2] },
    /// A drawn markup given new points.
    Reshaped { uid: u64, before: Vec<[f32; 2]>, after: Vec<[f32; 2]> },
    /// Part of a page's drawing erased, not yet saved.
    Erased(Box<Erasure>),
}

impl Step {
    /// Whether `next` carries on this one, as the next frame of a drag does:
    /// the same measurement changed again, the same markup moved again, or
    /// the same things again, together.
    fn carried_on_by(&self, next: &Step) -> bool {
        match (self, next) {
            (Step::MovedPin { id, .. }, Step::MovedPin { id: next_id, .. }) => id == next_id,
            (Step::Measured { id, before: Some(_), .. }, Step::Measured { id: next_id, before: Some(_), after: Some(_) }) => id == next_id,
            (Step::Moved { uid, .. }, Step::Moved { uid: next_uid, .. }) => uid == next_uid,
            (Step::Reshaped { uid, .. }, Step::Reshaped { uid: next_uid, .. }) => uid == next_uid,
            (Step::Batch(steps), Step::Batch(next)) => steps.len() == next.len() && steps.iter().zip(next).all(|(a, b)| a.carried_on_by(b)),
            _ => false,
        }
    }

    /// Takes `next` into this one: how things stood before this, and how they
    /// stand after `next`. Only for a step `carried_on_by` says carries on.
    fn absorb(&mut self, next: Step) {
        match (self, next) {
            (Step::MovedPin { after, .. }, Step::MovedPin { after: next, .. }) => *after = next,
            (Step::Measured { after, .. }, Step::Measured { after: next, .. }) => *after = next,
            (Step::Moved { by, .. }, Step::Moved { by: next, .. }) => *by = [by[0] + next[0], by[1] + next[1]],
            (Step::Reshaped { after, .. }, Step::Reshaped { after: next, .. }) => *after = next,
            (Step::Batch(steps), Step::Batch(next)) => steps.iter_mut().zip(next).for_each(|(a, b)| a.absorb(b)),
            _ => {}
        }
    }
}

/// Where an annotation is in the file, and the note and author it has there.
#[derive(Clone, Debug)]
struct InFile {
    key: AnnotKey,
    comment: String,
    author: String,
}

/// A page and whether markups (true) or highlights (false): how a save
/// groups what it writes and reads back.
type Group = (usize, bool);

/// What a save in progress is writing, to match the pages read back to uids.
#[derive(Debug)]
struct Saving {
    page_labels: Option<Vec<Option<String>>>,
    pins: Option<Vec<crate::pins::Pin>>,
    /// Uids whose annotations the save deletes.
    deleted: Vec<u64>,
    /// For each page the save changes, and highlights (false) or markups
    /// (true), the uids of that page's annotations in the order the file will
    /// hold them: those already there, by position, then those added.
    expected: HashMap<Group, Vec<u64>>,
    /// The scales written, which the file then holds.
    scales: Option<Box<ScaleStore>>,
    /// The layers written, which the file then holds.
    layers: Option<Box<LayerStack>>,
    /// The measurements written, and those taken out, which the file then
    /// holds or has lost.
    measures: Vec<MeasureMarkup>,
    measures_removed: Vec<MarkupId>,
    /// The erasures written, which the file then holds.
    erasures: Vec<Erasure>,
}

#[derive(Debug, Default)]
pub struct Session {
    page_labels: Vec<Option<String>>,
    file_page_labels: Vec<Option<String>>,
    revision: u64,
    pins: Vec<crate::pins::Pin>,
    file_pins: Vec<crate::pins::Pin>,
    /// In page order and, within a page, file order, unsaved ones last.
    highlights: Vec<HighlightEntry>,
    markups: Vec<MarkupEntry>,
    /// Highlights and markups taken out, kept for undo and redo, and for a
    /// save to delete those in the file.
    removed: HashMap<u64, Item>,
    /// Every uid that is in the file, removed or not.
    file: HashMap<u64, InFile>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    saving: Option<Saving>,
    next_uid: u64,
    /// Whether a save would write anything, as of the last change.
    dirty: bool,
    /// A structural save replaces page identities and the entire session.
    /// Commands must wait until it completes; ordinary saves remain editable.
    editing_blocked: bool,
    /// Persistent document permission; transient failure recovery cannot clear it.
    /// Standalone/default sessions are editable; the app locks pending discovery.
    signature_read_only: bool,
    /// Whether the last change can have the next merged into it: set while a
    /// vertex is being dragged.
    merging: bool,
    /// The document's scales and viewports, and how they stood in the file,
    /// so a change to them is part of what's unsaved and can be undone with
    /// everything else.
    scales: ScaleStore,
    file_scales: ScaleStore,
    /// The document's layers, and how they stood in the file.
    layers: LayerStack,
    file_layers: LayerStack,
    /// The layer new markups go on, unless a tool says otherwise. Which is
    /// in use is not a change to the document, so it isn't undone or saved.
    active_layer: LayerId,
    /// The measurements, and those the file holds as it holds them, so a save
    /// writes what's new or changed and takes out what's gone.
    measures: MarkupStore,
    file_measures: HashMap<MarkupId, MeasureMarkup>,
    /// Derived by the frame worker. Never part of an undo step or a dirty comparison.
    pub(crate) frame_art: Option<std::sync::Arc<markup_model::frames::Artwork>>,
    frame_sources: HashSet<MarkupId>,
    /// Measurements taken out, kept for undo and redo.
    removed_measures: HashMap<MarkupId, MeasureMarkup>,
    /// Saved markups removed: the page's drawing shows them until a save.
    erased: Vec<Markup>,
    /// Parts of pages' drawing erased since the last save, in order.
    erasures: Vec<Erasure>,
    /// Per-page invalidation of captured pixels, even if an erasure is undone
    /// before the next control request. Geometry anchors do not use this.
    erasure_versions: HashMap<usize, u64>,
}

/// The legacy stores aren't split, but can report crossed geometry. Treat a
/// highlight band as filled, and use the actual outlines of editable drawings.
fn path_hits(path: &[Pt], outline: &[Pt], closed: bool, filled: bool) -> bool {
    path.windows(2).filter(|pair| pair[0] != pair[1]).any(|pair| {
        let (a, b) = (pair[0], pair[1]);
        let hits = |c, d| geom::segments_intersect(a, b, c, d);
        outline.windows(2).any(|edge| hits(edge[0], edge[1]))
            || (closed && outline.first().zip(outline.last()).is_some_and(|(&first, &last)| hits(first, last)))
            || (filled && (geom::point_in_ring(a, outline) || geom::point_in_ring(b, outline)))
    })
}

fn hits_highlight(path: &[Pt], q: &PdfBox) -> bool {
    let outline = [Pt::new(q.left.into(), q.bottom.into()), Pt::new(q.right.into(), q.bottom.into()),
        Pt::new(q.right.into(), q.top.into()), Pt::new(q.left.into(), q.top.into())];
    !q.is_empty() && outline.iter().all(|p| p.is_finite()) && path_hits(path, &outline, true, true)
}

fn hits_legacy_drawing(path: &[Pt], markup: &Markup) -> bool {
    use crate::domain::MarkupKind;
    use crate::markup::{arrow_head, box_corners, oval_points};
    let pt = |[x, y]: [f32; 2]| Pt::new(x.into(), y.into());
    let (closed, outline): (_, Vec<_>) = match markup.kind {
        MarkupKind::Rectangle => (true, box_corners(markup.kind, &markup.points).into_iter().flatten().map(pt).collect()),
        MarkupKind::Ellipse => (true, box_corners(markup.kind, &markup.points).into_iter().flat_map(|c| oval_points(c, 64)).map(pt).collect()),
        _ => (false, markup.points.iter().copied().map(pt).collect()),
    };
    if outline.len() < 2 || !outline.iter().all(|p| p.is_finite()) { return false; }
    if path_hits(path, &outline, closed, closed && markup.style.fill.is_some()) { return true; }
    if let (MarkupKind::Arrow, [from, to, ..]) = (markup.kind, markup.points.as_slice()) {
        let [left, right] = arrow_head(*from, *to, markup.width);
        let head = [pt(left), pt(*to), pt(right)];
        return head.iter().all(|p| p.is_finite()) && path_hits(path, &head, false, false);
    }
    false
}

/// Where an annotation sorts: by page, then file position, new ones last.
fn order(page: usize, key: Option<AnnotKey>) -> (usize, usize) {
    (page, key.map_or(usize::MAX, |k| k.index))
}

impl Item {
    fn page(&self) -> usize {
        match self {
            Item::Highlight(h) => h.page,
            Item::Markup(m) => m.page,
        }
    }

    fn set_key(&mut self, key: Option<AnnotKey>) {
        match self {
            Item::Highlight(h) => h.key = key,
            Item::Markup(m) => m.key = key,
        }
    }
}

/// Whether a new markup can be written: one read from the file has no points
/// of its own, since the page's drawing shows it.
fn writable(m: &Markup) -> bool {
    !m.points.is_empty()
}

/// The pages whose viewports differ between two sets of scales, which are the
/// pages a save rewrites. A scale's own numbers changing counts for every page
/// using it, since the /Measure they share is written afresh.
fn scale_pages_changed(before: &ScaleStore, after: &ScaleStore) -> Vec<usize> {
    let mut pages: Vec<u32> = before.pages().chain(after.pages()).collect();
    pages.sort_unstable();
    pages.dedup();
    pages.retain(|&page| {
        let (was, now) = (before.viewports(page), after.viewports(page));
        was != now || now.iter().any(|v| before.scale(v.scale) != after.scale(v.scale))
    });
    pages.into_iter().map(|p| p as usize).collect()
}

impl Session {
    pub fn page_labels(&self) -> &[Option<String>] { &self.page_labels }

    pub fn load_page_labels(&mut self, labels: Vec<Option<String>>) {
        self.page_labels = labels.clone();
        self.file_page_labels = labels;
    }

    pub fn highlights(&self) -> &[HighlightEntry] {
        &self.highlights
    }

    pub fn markups(&self) -> &[MarkupEntry] {
        &self.markups
    }

    pub fn highlight(&self, uid: u64) -> Option<&HighlightEntry> {
        self.highlights.iter().find(|e| e.uid == uid)
    }

    pub fn markup(&self, uid: u64) -> Option<&MarkupEntry> {
        self.markups.iter().find(|e| e.uid == uid)
    }

    /// The document's scales and viewports. Change them with
    /// `Command::SetScales`, which undoes like any other change.
    pub fn scales(&self) -> &ScaleStore {
        &self.scales
    }

    /// Takes in the scales read from the file. Not a change, so not undoable.
    ///
    /// Reading them takes a pass over the whole file, so it happens when
    /// something first needs them; nothing may change a scale before that,
    /// or undo would step back to "no scales" and a save would then strip
    /// the file's. The app only offers the scale tools once they have
    /// arrived. If one is changed first anyway, the change stands and the
    /// steps that precede the read are forgotten, so undo can't reach a state
    /// that never was.
    pub fn load_scales(&mut self, scales: ScaleStore) {
        if self.scales == self.file_scales {
            self.scales = scales.clone();
        } else {
            self.undo.retain(|step| !matches!(step, Step::Scaled { .. }));
            self.redo.retain(|step| !matches!(step, Step::Scaled { .. }));
        }
        self.file_scales = scales;
        self.refresh();
    }

    /// The document's layers. Change them with `Command::SetLayers`.
    pub fn layers(&self) -> &LayerStack {
        &self.layers
    }

    pub fn pins(&self) -> &[crate::pins::Pin] {
        &self.pins
    }

    pub fn load_pins(&mut self, pins: Vec<crate::pins::Pin>) {
        if self.pins == self.file_pins {
            self.pins = pins.clone();
        }
        self.file_pins = pins;
        self.refresh();
    }

    /// Takes in the layers read from the file, as `load_scales` takes in
    /// scales: not a change, and if the layers were changed before they
    /// arrived, that change stands and the steps before it are forgotten.
    pub fn load_layers(&mut self, layers: LayerStack) {
        if self.layers == self.file_layers {
            self.layers = layers.clone();
        } else {
            self.undo.retain(|step| !matches!(step, Step::Layered { .. }));
            self.redo.retain(|step| !matches!(step, Step::Layered { .. }));
        }
        self.file_layers = layers;
        self.refresh();
    }

    /// Lists a layer a markup is put on that the document has no entry for,
    /// as when it is pasted from another document. Not a step of its own: the
    /// markup is what's undone, and an empty layer left behind is harmless.
    fn keep_listed(&mut self, layer: LayerId) {
        if self.layers.get(layer).is_none() {
            let name = self.layers.unique_name(None, "Layer");
            self.layers.insert(markup_model::Layer::new(layer, name));
        }
    }

    /// The layer new markups go on.
    pub fn active_layer(&self) -> LayerId {
        if self.layers.get(self.active_layer).is_some() { self.active_layer } else { LayerId::DEFAULT }
    }

    pub fn set_active_layer(&mut self, layer: LayerId) {
        if !self.can_edit() { return; }
        self.active_layer = layer;
    }

    /// The layer a markup about to be drawn goes on: the one a tool names, made
    /// if the document hasn't got it, or else the active one. A layer that is
    /// hidden or locked would take a markup that can't be seen or touched, so
    /// then the topmost that can be is used.
    pub fn layer_for_new(&mut self, preset: &str, colour: Option<[f32; 3]>) -> LayerId {
        if !self.can_edit() { return self.active_layer(); }
        let active = self.active_layer();
        crate::layering::target_for_new(&mut self.layers, active, preset, colour)
    }

    /// The modern markups, including drawings, with their quantities kept up
    /// to date. Commands change them so edits undo and save with everything else.
    pub(crate) fn frame_sources(&self) -> impl Iterator<Item = &MeasureMarkup> {
        self.frame_sources.iter().filter_map(|&id| self.measures.get(id))
    }

    pub fn measures(&self) -> &MarkupStore {
        &self.measures
    }

    /// All members of `id`'s group on its page, including `id` and any hidden
    /// or locked members. An unknown or ungrouped ID has no members.
    pub fn group_members(&self, id: MarkupId) -> Vec<MarkupId> {
        let Some(m) = self.measures.get(id) else { return Vec::new() };
        let Some(group) = m.group_id else { return Vec::new() };
        self.measures.group_members(m.page, group).collect()
    }

    /// Build a group command for at least two distinct modern markups on one
    /// page. Existing groups are included whole and an unchanged group is a no-op.
    pub fn group_command(&self, ids: &[MarkupId]) -> Option<Command> {
        self.group_change(ids, true)?;
        Some(Command::GroupMarkups(ids.to_vec()))
    }

    /// Build an ungroup command for the groups touched by a same-page selection.
    /// Selecting any member is enough, but protected members prevent the edit.
    pub fn ungroup_command(&self, ids: &[MarkupId]) -> Option<Command> {
        self.group_change(ids, false)?;
        Some(Command::UngroupMarkups(ids.to_vec()))
    }

    /// Rename every same-page member, or clear the name with an empty string.
    /// Returns no command if any member is protected or all names already match.
    pub fn rename_group_command(&self, member: MarkupId, name: &str) -> Option<Command> {
        self.rename_members(member, name)?;
        Some(Command::RenameGroup { member, name: name.to_owned() })
    }

    fn rename_members(&self, member: MarkupId, name: &str) -> Option<Vec<MarkupId>> {
        let members = self.group_change(&[member], false)?;
        members.iter().any(|&id| self.measures.get(id).is_some_and(|m| m.group_name != name)).then_some(members)
    }

    /// Validate the selection and return every affected markup's ID. Only the
    /// modern store participates: legacy drawings cannot move after reopening.
    /// The page check also isolates groups on duplicated pages.
    fn group_change(&self, ids: &[MarkupId], grouping: bool) -> Option<Vec<MarkupId>> {
        if !self.can_edit() { return None; }
        let page = self.measures.get(*ids.first()?)?.page;
        let mut members = BTreeSet::new();
        let mut groups = HashSet::new();
        for &id in ids {
            let m = self.measures.get(id)?;
            if m.page != page || !self.layers.is_editable(m) { return None; }
            if let Some(group) = m.group_id {
                groups.insert(group);
            }
            if grouping || m.group_id.is_some() {
                members.insert((id, m.group_id));
            }
        }
        if grouping && members.len() < 2 { return None; }
        for &group in &groups {
            for id in self.measures.group_members(page, group) {
                if !self.layers.is_editable(self.measures.get(id)?) { return None; }
                members.insert((id, Some(group)));
            }
        }
        if members.is_empty() || (grouping && groups.len() == 1 && members.iter().all(|(_, group)| group.is_some())) {
            return None;
        }
        Some(members.into_iter().map(|(id, _)| id).collect())
    }

    /// Takes in the measurements read from the file, keeping any made before
    /// the read arrived.
    pub fn load_measures(&mut self, markups: Vec<MeasureMarkup>) {
        for markup in markups {
            self.file_measures.insert(markup.id, markup.clone());
            if self.measures.get(markup.id).is_none() && !self.removed_measures.contains_key(&markup.id) {
                self.set_measure(Some(markup));
            }
        }
        self.measures.remeasure(&self.scales);
        self.refresh();
    }

    /// Measurements not in the file yet, or whose saved annotation is stale.
    fn measures_to_write(&self, scales_changed: bool) -> impl Iterator<Item = &MeasureMarkup> {
        self.measures.iter().map(|(m, _)| m).filter(move |m| {
            self.file_measures.get(&m.id).is_none_or(|written| {
                if written != *m { return true; }
                // Counts and angles can carry /Measure too; leaving its old
                // definition can shadow a recalibrated scale with the same ID.
                if !scales_changed || !m.kind.is_measurement() || written.extras.missing_pdf_name {
                    return false;
                }
                let at = m.geometry.first_point();
                self.scales.resolve(m.page, at, m.scale_ref) != self.file_scales.resolve(m.page, at, m.scale_ref)
            })
        })
    }

    /// Measurements the file holds that are no longer shown, or are about to
    /// be written again. Use the saved page and name to find the old annotation.
    fn measures_to_remove(&self, written: &[MeasureMarkup]) -> Vec<(usize, String)> {
        let nm = |m: &MeasureMarkup| m.extras.foreign_nm.clone().unwrap_or_else(|| m.id.to_nm());
        let gone = self.file_measures.values().filter(|m| self.measures.get(m.id).is_none());
        let replaced = written.iter().filter_map(|m| self.file_measures.get(&m.id));
        gone.chain(replaced).map(|m| (m.page as usize, nm(m))).collect()
    }

    /// Whether renumbering stacking places must leave `m` where it is, since
    /// writing it again would go wrong: one read without an /NM can't be
    /// found to replace (its old annotation would stay), and a Markdown frame
    /// whose chain is incomplete is refused by the writer.
    pub(crate) fn pinned_in_place(&self, m: &MeasureMarkup) -> bool {
        m.extras.missing_pdf_name
            || self.file_measures.get(&m.id).is_some_and(|f| f.extras.missing_pdf_name)
            || markup_model::story::link(m).is_some_and(|link| link.story.is_none())
    }

    /// Saved markups the user removed, which the pages' drawing still shows.
    pub fn erased(&self) -> &[Markup] {
        &self.erased
    }

    /// Whether there's anything to save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn can_undo(&self) -> bool {
        self.can_edit() && !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        self.can_edit() && !self.redo.is_empty()
    }

    fn uid(&mut self) -> u64 {
        self.next_uid += 1;
        self.next_uid
    }

    /// Takes in highlights and markups read from the file. Not a change, so
    /// not undoable.
    ///
    /// Pages arrive a few at a time, so everything is appended and sorted once
    /// rather than inserted in place one by one. What's read from the file
    /// is saved by definition, so what's unsaved doesn't change.
    pub fn load(&mut self, highlights: Vec<Highlight>, markups: Vec<Markup>) {
        if highlights.is_empty() && markups.is_empty() {
            return;
        }
        self.highlights.reserve(highlights.len());
        for hl in highlights {
            let uid = self.uid();
            if let Some(key) = hl.key {
                self.file.insert(uid, InFile { key, comment: hl.comment.clone(), author: hl.author.clone() });
            }
            self.highlights.push(HighlightEntry { uid, hl });
        }
        self.markups.reserve(markups.len());
        for markup in markups {
            let uid = self.uid();
            if let Some(key) = markup.key {
                self.file.insert(uid, InFile { key, comment: markup.comment.clone(), author: markup.author.clone() });
            }
            self.markups.push(MarkupEntry { uid, markup });
        }
        // Stable, so unsaved ones keep the order they were made in.
        self.highlights.sort_by_key(|e| order(e.hl.page, e.hl.key));
        self.markups.sort_by_key(|e| order(e.markup.page, e.markup.key));
    }

    /// Puts an item among the shown ones where it sorts, after any it ties
    /// with, taking its key from the file.
    fn insert(&mut self, uid: u64, mut item: Item) {
        let key = self.file.get(&uid).map(|f| f.key);
        item.set_key(key);
        let at = order(item.page(), key);
        match item {
            Item::Highlight(hl) => {
                let i = self.highlights.partition_point(|e| order(e.hl.page, e.hl.key) <= at);
                self.highlights.insert(i, HighlightEntry { uid, hl });
            }
            Item::Markup(markup) => {
                let i = self.markups.partition_point(|e| order(e.markup.page, e.markup.key) <= at);
                self.markups.insert(i, MarkupEntry { uid, markup });
            }
        }
    }

    /// Takes a shown item out into `removed`.
    fn take(&mut self, uid: u64) -> bool {
        let item = if let Some(i) = self.highlights.iter().position(|e| e.uid == uid) {
            Item::Highlight(self.highlights.remove(i).hl)
        } else if let Some(i) = self.markups.iter().position(|e| e.uid == uid) {
            Item::Markup(self.markups.remove(i).markup)
        } else {
            return false;
        };
        self.removed.insert(uid, item);
        true
    }

    /// Puts a removed item back.
    fn restore(&mut self, uid: u64) -> bool {
        match self.removed.remove(&uid) {
            Some(item) => {
                self.insert(uid, item);
                true
            }
            None => false,
        }
    }

    /// Puts a measurement in place of the one with its ID, or takes that one
    /// out with `None`, giving back what was there.
    fn set_measure(&mut self, markup: Option<MeasureMarkup>) -> Option<MeasureMarkup> {
        match markup {
            Some(markup) => {
                let id = markup.id;
                self.removed_measures.remove(&id);
                if markup_model::frames::names(&markup).next().is_some() {
                    self.frame_sources.insert(id);
                } else {
                    self.frame_sources.remove(&id);
                }
                if self.frame_art.is_none() && markup_model::frames::source(&markup).is_some() {
                    self.frame_art = Some(Default::default());
                }
                self.measures.insert(markup, &self.scales)
            }
            None => None,
        }
    }

    /// `set_measure` for a measurement addressed by ID.
    fn set_measure_by(&mut self, id: MarkupId, markup: Option<MeasureMarkup>) -> Option<MeasureMarkup> {
        match markup {
            Some(markup) => self.set_measure(Some(markup)),
            None => {
                let gone = self.measures.remove(id)?;
                self.frame_sources.remove(&id);
                self.removed_measures.insert(id, gone.clone());
                Some(gone)
            }
        }
    }

    fn note(&self, uid: u64) -> Option<Note> {
        let of_highlight = |e: &HighlightEntry| Note { comment: e.hl.comment.clone(), color: e.hl.color, author: e.hl.author.clone() };
        let of_markup = |e: &MarkupEntry| Note { comment: e.markup.comment.clone(), color: e.markup.color, author: e.markup.author.clone() };
        self.highlight(uid).map(of_highlight).or_else(|| self.markup(uid).map(of_markup))
    }

    fn set_note(&mut self, uid: u64, note: Note) {
        let Note { comment, color, author } = note;
        if let Some(e) = self.highlights.iter_mut().find(|e| e.uid == uid) {
            (e.hl.comment, e.hl.color, e.hl.author) = (comment, color, author);
        } else if let Some(e) = self.markups.iter_mut().find(|e| e.uid == uid) {
            (e.markup.comment, e.markup.color, e.markup.author) = (comment, color, author);
        }
    }

    /// How a drawn markup looks now.
    fn look(&self, uid: u64) -> Option<Look> {
        self.markup(uid).map(|e| Look {
            color: e.markup.color,
            width: e.markup.width,
            style: e.markup.style.clone(),
            name: e.markup.name.clone(),
            comment: e.markup.comment.clone(),
        })
    }

    fn set_look(&mut self, uid: u64, look: Look) {
        let Look { color, width, style, name, comment } = look;
        if let Some(e) = self.markups.iter_mut().find(|e| e.uid == uid) {
            let m = &mut e.markup;
            (m.color, m.width, m.style, m.name, m.comment) = (color, width, style, name, comment);
        }
    }

    /// Applies a command, merging it into the last step when it carries that
    /// one on: a vertex dragged across the page, or everything picked out
    /// moved together, is one step to undo, not one per frame.
    pub fn apply_merged(&mut self, command: Command) -> Vec<u64> {
        if !self.can_edit() { return Vec::new(); }
        // Only while the drag lasts: drawing one and then moving it are two
        // steps, and so are two separate drags.
        let merging = self.merging;
        let before = self.undo.len();
        let added = self.apply(command);
        // Two steps back to back doing the same thing: keep the first's
        // "before" and the last's "after", so the whole drag undoes at once.
        if merging && before > 0 && self.undo.len() == before + 1 {
            if let Some(next) = self.undo.pop_back() {
                match self.undo.back_mut() {
                    Some(kept) if kept.carried_on_by(&next) => kept.absorb(next),
                    _ => self.undo.push_back(next),
                }
            }
        }
        self.merging = true;
        added
    }

    /// Ends a run of merged changes: the next one starts a step of its own.
    pub fn end_merge(&mut self) {
        self.merging = false;
    }

    /// Splits the visible, unlocked markups crossed by an open path in PDF
    /// coordinates. Plan against the original store, then apply once so pieces
    /// aren't split again and all replacements undo together.
    pub(crate) fn split_page(&mut self, page: u32, path: &[Pt]) -> SplitSummary {
        let mut summary = SplitSummary::default();
        if !self.can_edit() || !path.iter().all(|p| p.is_finite()) || !path.windows(2).any(|pair| pair[0] != pair[1]) {
            return summary;
        }
        let mut commands = Vec::new();
        for (markup, _) in self.measures.iter().filter(|(m, _)| m.page == page && self.layers.is_editable(m)) {
            match split_markup(markup, path) {
                SplitResult::Miss => {}
                // Keeping membership would make the pieces move together;
                // dropping it would silently change the group. Let the user ungroup first.
                SplitResult::Pieces(_) if markup.group_id.is_some() => {
                    summary.unsupported.insert("Grouped markup (ungroup first)");
                }
                // Without a saved annotation name the writer cannot remove
                // the source. Treat a would-be split as unsupported instead.
                SplitResult::Pieces(_) if self.file_measures.get(&markup.id).is_some_and(|m| m.extras.missing_pdf_name) => {
                    summary.unsupported.insert(markup.kind.label());
                }
                SplitResult::Unsupported => { summary.unsupported.insert(markup.kind.label()); }
                SplitResult::Pieces(pieces) => {
                    summary.split += 1;
                    commands.push(Command::RemoveMeasure(markup.id));
                    // AddMeasure would move each piece to the front. Keep the
                    // source's stacking depth and the IDs assigned by split_markup.
                    commands.extend(pieces.into_iter().map(|piece| Command::ChangeMeasure(Box::new(piece))));
                }
            }
        }
        if self.highlights.iter().any(|e| e.hl.page == page as usize && e.hl.quads.iter().any(|q| hits_highlight(path, q))) {
            summary.unsupported.insert("Highlight");
        }
        // Saved legacy drawings have only appearance bounds, and the editor
        // cannot change their shape. Only report editable ones with geometry.
        for entry in self.markups.iter().filter(|e| e.markup.page == page as usize && !self.file.contains_key(&e.uid)) {
            if hits_legacy_drawing(path, &entry.markup) {
                summary.unsupported.insert(entry.markup.kind.label());
            }
        }
        if !commands.is_empty() {
            self.apply(Command::Batch(commands));
        }
        summary
    }

    /// Applies a command, and gives the uids of anything it added.
    pub fn apply(&mut self, mut command: Command) -> Vec<u64> {
        if !self.can_edit() { return Vec::new(); }
        let mut affected = Vec::new();
        if !self.story_inputs(&mut command, &mut affected) { return Vec::new(); }
        let (step, added) = self.perform(command);
        if let Some(step) = step.and_then(|s| self.update_stories(s, affected)) {
            self.merging = false;
            self.undo.push_back(step);
            if self.undo.len() > HISTORY {
                self.undo.pop_front();
            }
            self.redo.clear();
            self.prune();
            self.refresh();
        }
        added
    }

    /// Carries a command out, and gives the step that undoes it, if it
    /// changed anything, and the uids of anything it added.
    fn perform(&mut self, command: Command) -> (Option<Step>, Vec<u64>) {
        match command {
            Command::SetPageLabels(after) => {
                if self.page_labels == after { return (None, Vec::new()); }
                let before = std::mem::replace(&mut self.page_labels, after.clone());
                (Some(Step::PageLabels { before, after }), Vec::new())
            },
            Command::AddHighlights(highlights) => {
                let uids: Vec<u64> = highlights
                    .into_iter()
                    .map(|hl| {
                        let uid = self.uid();
                        self.insert(uid, Item::Highlight(hl));
                        uid
                    })
                    .collect();
                ((!uids.is_empty()).then(|| Step::Added(uids.clone())), uids)
            }
            Command::AddMarkup(markup) => {
                let uid = self.uid();
                self.insert(uid, Item::Markup(markup));
                (Some(Step::Added(vec![uid])), vec![uid])
            }
            Command::EditNote { uid, comment, color } => {
                let step = self.note(uid).and_then(|before| {
                    let color = if self.file.contains_key(&uid) { before.color } else { color };
                    let after = Note { comment, color, author: before.author.clone() };
                    (before != after).then(|| {
                        self.set_note(uid, after.clone());
                        Step::Edited { uid, before, after }
                    })
                });
                (step, Vec::new())
            }
            Command::SetAuthor { uid, author } => {
                let step = self.note(uid).and_then(|before| {
                    let after = Note { author, ..before.clone() };
                    (before != after).then(|| {
                        self.set_note(uid, after.clone());
                        Step::Edited { uid, before, after }
                    })
                });
                (step, Vec::new())
            }
            Command::Restyle { uid, look } => {
                // What the file already draws isn't ours to restyle: see the
                // command's own note.
                let step = self.look(uid).filter(|_| !self.file.contains_key(&uid)).and_then(|before| {
                    let after = *look;
                    (before != after).then(|| {
                        self.set_look(uid, after.clone());
                        Step::Restyled { uid, before: Box::new(before), after: Box::new(after) }
                    })
                });
                (step, Vec::new())
            }
            Command::Remove(uid) => (self.take(uid).then_some(Step::Removed(uid)), Vec::new()),
            Command::SetScales(scales) => {
                let step = (scales != self.scales).then(|| Step::Scaled {
                    before: Box::new(std::mem::replace(&mut self.scales, scales)),
                    after: Box::new(self.scales.clone()),
                });
                if step.is_some() {
                    // Every quantity is worked out from its scale.
                    self.measures.remeasure(&self.scales);
                }
                (step, Vec::new())
            }
            Command::SetLayers(layers) => {
                let step = (layers != self.layers).then(|| Step::Layered {
                    before: Box::new(std::mem::replace(&mut self.layers, layers)),
                    after: Box::new(self.layers.clone()),
                });
                (step, Vec::new())
            }
            Command::SetPins(pins) => {
                let step = (pins != self.pins).then(|| Step::Pinned {
                    before: std::mem::replace(&mut self.pins, pins),
                    after: self.pins.clone(),
                });
                (step, Vec::new())
            }
            Command::MovePin { id, position } => {
                let step = self.pins.iter_mut().find(|pin| pin.id == id)
                    .filter(|pin| pin.position != position && position.iter().all(|v| v.is_finite()))
                    .map(|pin| Step::MovedPin { id, before: std::mem::replace(&mut pin.position, position), after: position });
                (step, Vec::new())
            }
            Command::AddMeasure(mut markup) => {
                // Drawn now, so in front of what's on its layer on its page
                // already. Only that page's markups stack with it.
                markup.extras.missing_pdf_name = false;
                let mates: Vec<&MeasureMarkup> = self.measures.on_layer(markup.layer).filter(|m| m.id != markup.id && m.page == markup.page).collect();
                if let Some(z) = markup_model::next_z(&mates) {
                    markup.extras.z = z;
                    return self.perform(Command::ChangeMeasure(markup));
                }
                // No room in front: renumber the run in the same undo step,
                // leaving those that can't be written again where they are.
                let changes = markup_model::placed_in_front(&mates, &[(markup.id, markup.extras.z)], |m| self.pinned_in_place(m));
                let Some(changes) = changes else {
                    // Pinned at the very end of the range: tie with the front.
                    markup.extras.z = mates.iter().map(|m| m.extras.z).max().unwrap_or_default();
                    return self.perform(Command::ChangeMeasure(markup));
                };
                let mut commands = Vec::with_capacity(changes.len());
                for (id, z) in changes {
                    if id == markup.id {
                        markup.extras.z = z;
                    } else if let Some(mate) = self.measures.get(id) {
                        let mut mate = mate.clone();
                        mate.extras.z = z;
                        commands.push(Command::ChangeMeasure(Box::new(mate)));
                    }
                }
                commands.push(Command::ChangeMeasure(markup));
                self.perform(Command::Batch(commands))
            }
            Command::ChangeMeasure(markup) => {
                self.keep_listed(markup.layer);
                let id = markup.id;
                let after = Some(markup.clone());
                let before = self.set_measure(Some(*markup)).map(Box::new);
                let step = (before.as_deref() != after.as_deref()).then_some(Step::Measured { id, before, after });
                (step, Vec::new())
            }
            Command::RemoveMeasure(id) => {
                let before = self.set_measure_by(id, None).map(Box::new);
                (before.map(|before| Step::Measured { id, before: Some(before), after: None }), Vec::new())
            }
            Command::GroupMarkups(ids) => (self.apply_group_change(&ids, true), Vec::new()),
            Command::UngroupMarkups(ids) => (self.apply_group_change(&ids, false), Vec::new()),
            Command::RenameGroup { member, name } => {
                let step = self.rename_members(member, &name).and_then(|ids| self.apply_group_edit(&ids, GroupEdit::Rename(name)));
                (step, Vec::new())
            }
            Command::Batch(commands) => {
                let mut steps = Vec::new();
                let mut added = Vec::new();
                for command in commands {
                    let (step, uids) = self.perform(command);
                    steps.extend(step);
                    added.extend(uids);
                }
                ((!steps.is_empty()).then_some(Step::Batch(steps)), added)
            }
            Command::MoveMarkup { uid, by } => {
                let movable = !self.file.contains_key(&uid) && by != [0.0, 0.0];
                (movable.then(|| self.shift(uid, by)).flatten(), Vec::new())
            }
            Command::Reshape { uid, points } => {
                let before = self.markups.iter().find(|e| e.uid == uid).map(|e| e.markup.points.clone());
                let step = before.filter(|before| !self.file.contains_key(&uid) && *before != points).map(|before| {
                    self.reshape(uid, &points);
                    Step::Reshaped { uid, before, after: points }
                });
                (step, Vec::new())
            }
            Command::Erase(erasure) => {
                let usable = erasure.region.len() >= 3;
                if usable {
                    self.push_erasure(erasure.clone());
                }
                (usable.then(|| Step::Erased(Box::new(erasure))), Vec::new())
            }
        }
    }

    fn apply_group_change(&mut self, ids: &[MarkupId], grouping: bool) -> Option<Step> {
        // Revalidate when applied: menu commands may outlive their selection
        // or the layers' edit permissions.
        let members = self.group_change(ids, grouping)?;
        self.apply_group_edit(&members, GroupEdit::Reset(grouping.then(MarkupGroupId::new)))
    }

    fn apply_group_edit(&mut self, ids: &[MarkupId], after: GroupEdit) -> Option<Step> {
        let before = ids.iter().map(|&id| {
            let m = self.measures.get(id)?;
            Some((id, GroupState { id: m.group_id, name: m.group_name.clone(), angle: m.group_angle }))
        }).collect::<Option<Vec<_>>>()?;
        self.set_groups(&before, Some(&after));
        Some(Step::Grouped { before, after })
    }

    fn set_groups(&mut self, before: &[(MarkupId, GroupState)], edit: Option<&GroupEdit>) {
        for (id, original) in before {
            let (group, name, angle) = match edit {
                Some(GroupEdit::Reset(group)) => (*group, "", 0.0),
                Some(GroupEdit::Rename(name)) => (original.id, name.as_str(), original.angle),
                None => (original.id, original.name.as_str(), original.angle),
            };
            self.measures.set_group(*id, group, name, angle);
        }
    }

    /// Moves a drawn markup by `by`, its points and its box together. Gives
    /// the step that undoes it, or nothing if there is no such markup.
    fn shift(&mut self, uid: u64, by: [f32; 2]) -> Option<Step> {
        let entry = self.markups.iter_mut().find(|e| e.uid == uid)?;
        let m = &mut entry.markup;
        for point in &mut m.points {
            point[0] += by[0];
            point[1] += by[1];
        }
        let b = &mut m.bounds;
        (b.left, b.right, b.bottom, b.top) = (b.left + by[0], b.right + by[0], b.bottom + by[1], b.top + by[1]);
        Some(Step::Moved { uid, by })
    }

    /// Gives a drawn markup `points`, its box following them.
    fn reshape(&mut self, uid: u64, points: &[[f32; 2]]) {
        if let Some(entry) = self.markups.iter_mut().find(|e| e.uid == uid) {
            let m = &mut entry.markup;
            m.points = points.to_vec();
            m.bounds = crate::markup::bounds(m.kind, &m.points, m.width);
        }
    }

    /// Undoes the last change. `false` if there was none.
    pub fn undo(&mut self) -> bool {
        if !self.can_edit() { return false; }
        let Some(step) = self.undo.pop_back() else { return false };
        self.step_back(&step);
        self.redo.push(step);
        self.refresh();
        true
    }

    fn step_back(&mut self, step: &Step) {
        match step {
            Step::PageLabels { before, .. } => self.page_labels = before.clone(),
            Step::Added(uids) => uids.iter().for_each(|&uid| {
                self.take(uid);
            }),
            Step::Removed(uid) => {
                self.restore(*uid);
            }
            Step::Edited { uid, before, .. } => self.set_note(*uid, before.clone()),
            Step::Restyled { uid, before, .. } => self.set_look(*uid, (**before).clone()),
            Step::Scaled { before, .. } => {
                self.scales = (**before).clone();
                self.measures.remeasure(&self.scales);
            }
            Step::Layered { before, .. } => self.layers = (**before).clone(),
            Step::Pinned { before, .. } => self.pins = before.clone(),
            Step::MovedPin { id, before, .. } => {
                if let Some(pin) = self.pins.iter_mut().find(|pin| &pin.id == id) { pin.position = *before; }
            }
            Step::Measured { id, before, .. } => {
                self.set_measure_by(*id, before.as_deref().cloned());
            }
            Step::Grouped { before, .. } => self.set_groups(before, None),
            Step::Erased(erasure) => {
                if let Some(at) = self.erasures.iter().rposition(|e| e == &**erasure) {
                    self.erasures.remove(at);
                }
            }
            Step::StorySheets(_) => {},
            Step::Batch(steps) => steps.iter().rev().for_each(|step| self.step_back(step)),
            Step::Moved { uid, by } => {
                self.shift(*uid, [-by[0], -by[1]]);
            }
            Step::Reshaped { uid, before, .. } => self.reshape(*uid, before),
        }
    }

    /// Redoes the last change undone. `false` if there was none.
    pub fn redo(&mut self) -> bool {
        if !self.can_edit() { return false; }
        let Some(step) = self.redo.pop() else { return false };
        self.step_forward(&step);
        self.undo.push_back(step);
        self.refresh();
        true
    }

    fn step_forward(&mut self, step: &Step) {
        match step {
            Step::PageLabels { after, .. } => self.page_labels = after.clone(),
            Step::Added(uids) => uids.iter().for_each(|&uid| {
                self.restore(uid);
            }),
            Step::Removed(uid) => {
                self.take(*uid);
            }
            Step::Edited { uid, after, .. } => self.set_note(*uid, after.clone()),
            Step::Restyled { uid, after, .. } => self.set_look(*uid, (**after).clone()),
            Step::Scaled { after, .. } => {
                self.scales = (**after).clone();
                self.measures.remeasure(&self.scales);
            }
            Step::Layered { after, .. } => self.layers = (**after).clone(),
            Step::Pinned { after, .. } => self.pins = after.clone(),
            Step::MovedPin { id, after, .. } => {
                if let Some(pin) = self.pins.iter_mut().find(|pin| &pin.id == id) { pin.position = *after; }
            }
            Step::Measured { id, after, .. } => {
                self.set_measure_by(*id, after.as_deref().cloned());
            }
            Step::Grouped { before, after } => self.set_groups(before, Some(after)),
            Step::Erased(erasure) => self.push_erasure((**erasure).clone()),
            Step::StorySheets(_) => {},
            Step::Batch(steps) => steps.iter().for_each(|step| self.step_forward(step)),
            Step::Moved { uid, by } => {
                self.shift(*uid, *by);
            }
            Step::Reshaped { uid, after, .. } => self.reshape(*uid, after),
        }
    }

    /// Forgets removed items no step can bring back and no save needs.
    fn prune(&mut self) {
        fn walk(step: &Step, wanted: &mut HashSet<u64>, measures: &mut HashSet<MarkupId>) {
            match step {
                Step::Added(uids) => wanted.extend(uids),
                Step::Removed(uid) => {
                    wanted.insert(*uid);
                }
                Step::StorySheets(_) | Step::PageLabels { .. } | Step::Edited { .. } | Step::Restyled { .. } | Step::Scaled { .. } | Step::Layered { .. } | Step::Pinned { .. } | Step::MovedPin { .. } | Step::Grouped { .. } | Step::Moved { .. } | Step::Reshaped { .. } | Step::Erased(_) => {}
                Step::Measured { id, .. } => {
                    measures.insert(*id);
                }
                Step::Batch(steps) => steps.iter().for_each(|step| walk(step, wanted, measures)),
            }
        }
        let mut wanted: HashSet<u64> = HashSet::new();
        let mut measures: HashSet<MarkupId> = HashSet::new();
        for step in self.undo.iter().chain(&self.redo) {
            walk(step, &mut wanted, &mut measures);
        }
        let file = &self.file;
        self.removed.retain(|uid, _| wanted.contains(uid) || file.contains_key(uid));
        let in_file = &self.file_measures;
        self.removed_measures.retain(|id, _| measures.contains(id) || in_file.contains_key(id));
    }

    fn new_highlights(&self) -> impl Iterator<Item = &HighlightEntry> {
        self.highlights.iter().filter(|e| e.is_new() && !e.hl.quads.is_empty())
    }

    fn new_markups(&self) -> impl Iterator<Item = &MarkupEntry> {
        self.markups.iter().filter(|e| e.markup.key.is_none() && writable(&e.markup))
    }

    /// Removed uids whose annotations are in the file.
    fn deleted(&self) -> impl Iterator<Item = (u64, AnnotKey)> + '_ {
        self.removed.keys().filter_map(|uid| self.file.get(uid).map(|f| (*uid, f.key)))
    }

    /// Keys of annotations in the file that the next save deletes.
    pub fn pending_deletes(&self) -> Vec<AnnotKey> {
        let mut keys: Vec<AnnotKey> = self.deleted().map(|(_, key)| key).collect();
        keys.sort_by_key(|k| (k.page, k.index));
        keys
    }

    /// The annotations in the file whose note or author no longer matches
    /// what the file holds for them.
    fn edits(&self) -> impl Iterator<Item = AnnotEdit> + '_ {
        let file = &self.file;
        let highlights = self.highlights.iter().map(|e| (e.uid, &e.hl.comment, &e.hl.author));
        let markups = self.markups.iter().map(|e| (e.uid, &e.markup.comment, &e.markup.author));
        highlights.chain(markups).filter_map(move |(uid, comment, author)| {
            let in_file = file.get(&uid)?;
            let changed = in_file.comment != *comment || in_file.author != *author;
            changed.then(|| AnnotEdit { key: in_file.key, comment: comment.clone(), author: author.clone() })
        })
    }

    fn refresh(&mut self) {
        self.revision += 1;
        self.dirty = self.page_labels != self.file_page_labels
            || self.new_highlights().next().is_some()
            || self.new_markups().next().is_some()
            || self.deleted().next().is_some()
            || self.edits().next().is_some()
            || self.scales != self.file_scales
            || self.layers != self.file_layers
            || self.pins != self.file_pins
            || self.measures_to_write(false).next().is_some()
            || self.file_measures.keys().any(|&id| self.measures.get(id).is_none())
            || !self.erasures.is_empty();
        let mut erased: Vec<Markup> = self
            .removed
            .iter()
            .filter(|(uid, _)| self.file.contains_key(uid))
            .filter_map(|(_, item)| match item {
                Item::Markup(m) => Some(m.clone()),
                Item::Highlight(_) => None,
            })
            .collect();
        erased.sort_by_key(|m| order(m.page, m.key));
        self.erased = erased;
    }

    /// Whether a save is under way.
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Changes monotonically across edits, undo, redo and file refreshes.
    pub fn revision(&self) -> u64 { self.revision }

    pub fn block_editing(&mut self, blocked: bool) {
        self.editing_blocked = blocked;
        self.end_merge();
    }

    pub fn set_signature_discovery(&mut self, discovery: crate::domain::SignatureDiscovery) {
        self.signature_read_only = !discovery.allows_document_mutation();
        self.end_merge();
    }

    pub fn is_signature_read_only(&self) -> bool { self.signature_read_only }

    pub fn can_edit(&self) -> bool { !self.editing_blocked && !self.signature_read_only }

    fn push_erasure(&mut self, erasure: Erasure) {
        *self.erasure_versions.entry(erasure.page).or_default() += 1;
        self.erasures.push(erasure);
    }

    pub(crate) fn render_erasure_version(&self, page: usize) -> u64 {
        self.erasure_versions.get(&page).copied().unwrap_or(0)
    }

    /// Rendering saved pixels would reveal content hidden by a live erasure.
    pub(crate) fn has_render_erasure(&self, page: usize) -> bool {
        self.erasures.iter().any(|e| e.page == page)
    }

    /// A read-only delta for an off-screen image. Only highlight edits are
    /// cloned; the remaining differences are reported as categories.
    pub(crate) fn render_changes(&self, page: usize, author: String) -> (Changes, Vec<crate::control::RenderOmission>) {
        use crate::control::RenderOmission as O;
        let mut changes = Changes { author, ..Changes::default() };
        let mut markups = self.markups.iter().any(|e| e.markup.page == page && e.markup.key.is_none());
        let mut measurements = false;
        let mut notes = false;
        for e in self.highlights.iter().filter(|e| e.hl.page == page) {
            let h = &e.hl;
            if e.is_new() {
                if !h.quads.is_empty() {
                    changes.adds.push(NewHighlight { page, quads: h.quads.clone(), color: h.color, comment: h.comment.clone() });
                }
            } else if let Some(saved) = self.file.get(&e.uid).filter(|f| f.comment != h.comment || f.author != h.author) {
                changes.edits.push(AnnotEdit { key: saved.key, comment: h.comment.clone(), author: h.author.clone() });
            }
        }
        for (&uid, item) in &self.removed {
            let Some(saved) = self.file.get(&uid).filter(|f| f.key.page == page) else { continue };
            match item {
                Item::Highlight(_) => changes.deletes.push(saved.key),
                Item::Markup(_) => markups = true,
            }
        }
        for e in self.markups.iter().filter(|e| e.markup.page == page) {
            notes |= self.file.get(&e.uid).is_some_and(|f| f.comment != e.markup.comment || f.author != e.markup.author);
        }
        let scoped = |m: &MeasureMarkup| m.page as usize == page;
        for (m, _) in self.measures.iter().filter(|(m, _)| scoped(m)) {
            if self.file_measures.get(&m.id) != Some(m) {
                if m.kind.is_measurement() { measurements = true; } else { markups = true; }
            }
        }
        for m in self.file_measures.values().filter(|m| scoped(m)) {
            if self.measures.get(m.id).is_none_or(|live| live.page != m.page) {
                if m.kind.is_measurement() { measurements = true; } else { markups = true; }
            }
        }
        let before = self.file_scales.viewports(page as u32);
        let after = self.scales.viewports(page as u32);
        let scales = before != after || after.iter().any(|v| self.scales.scale(v.scale) != self.file_scales.scale(v.scale))
            || (self.scales != self.file_scales && self.measures.iter().filter(|(m, _)| scoped(m) && m.kind.needs_scale()).any(|(m, _)| {
                let at = m.geometry.first_point();
                self.scales.resolve(m.page, at, m.scale_ref).map(|(s, _)| s) != self.file_scales.resolve(m.page, at, m.scale_ref).map(|(s, _)| s)
            }));
        // Visibility can also affect objects not represented in the Session;
        // conservatively report the document-wide change on any requested page.
        let layers = self.layers != self.file_layers;
        let visibility = layers && self.layers.layers().iter().chain(self.file_layers.layers()).any(|l|
            self.layers.is_visible(l.id) != self.file_layers.is_visible(l.id));
        let pins = self.pins.iter().filter(|p| p.page == page).ne(self.file_pins.iter().filter(|p| p.page == page));
        let label = self.page_labels.get(page).and_then(Option::as_ref) != self.file_page_labels.get(page).and_then(Option::as_ref);
        let omissions = [
            (markups, O::Markups), (measurements, O::Measurements),
            (scales, O::Scales), (layers, O::Layers), (visibility, O::LayerVisibility), (pins, O::Pins), (label, O::PageLabel), (notes, O::AnnotationNotes),
        ].into_iter().filter_map(|(changed, kind)| changed.then_some(kind)).collect();
        (changes, omissions)
    }

    /// A write plan shared by saves and transient PDF output; leaves dirty
    /// state and undo history unchanged.
    pub fn changes(&self, author: String) -> Changes {
        let adds: Vec<&HighlightEntry> = self.new_highlights().collect();
        let new_markups: Vec<&MarkupEntry> = self.new_markups().collect();
        let deleted: Vec<(u64, AnnotKey)> = self.deleted().collect();
        let scales_changed = self.scales != self.file_scales;
        let mut written: Vec<_> = self.measures_to_write(scales_changed).cloned().collect();
        if let Some(art) = &self.frame_art {
            // Publish every projection with the same source revision, including
            // continuations whose own editable text hasn't changed.
            let changed: HashSet<_> = written.iter().map(|m| m.id).collect();
            for (m, _) in self.measures.iter() {
                if changed.contains(&m.id) { continue; }
                if markup_model::frames::source(m).is_some() || markup_model::story::words(m).is_some_and(|t| {
                    t.link.as_ref().and_then(|l| l.story.as_ref()).map_or_else(|| t.text().contains("#frame="), |s| s.source.contains("#frame="))
                }) { written.push(m.clone()); }
            }
            for m in &mut written {
                if let Some(latest) = markup_model::frames::source(m).and_then(|id| art.get(&id.to_nm())) {
                    m.extras.clip = Some(latest.clone());
                } else if markup_model::story::words(m).is_some() {
                    m.extras.embedded_frames = Some(art.clone());
                }
            }
        }
        // Back to front by page, as the window draws them; `pdf_io` also
        // restacks what the file already holds on each page written.
        written.sort_by(|a, b| a.page.cmp(&b.page).then_with(|| self.layers.stacking(a, b)));
        let removed = self.measures_to_remove(&written);
        let unchanged_scales = if !scales_changed && !written.is_empty() { self.scales.clone() } else { ScaleStore::default() };
        Changes {
            page_labels: (self.page_labels != self.file_page_labels).then(|| self.page_labels.clone()),
            adds: adds.iter().map(|e| NewHighlight { page: e.hl.page, quads: e.hl.quads.clone(), color: e.hl.color, comment: e.hl.comment.clone() }).collect(),
            markups: new_markups.iter().map(|e| e.markup.clone()).collect(),
            deletes: deleted.iter().map(|(_, key)| *key).collect(),
            edits: self.edits().collect(),
            layers: (self.layers != self.file_layers).then(|| self.layers.clone()),
            pins: (self.pins != self.file_pins).then(|| self.pins.clone()),
            // Only the pages whose viewports changed are written; the rest of
            // the file's /VP arrays are left alone.
            scales: scales_changed.then(|| ScaleChanges {
                pages: scale_pages_changed(&self.file_scales, &self.scales),
                scales: self.scales.clone(),
            }),
            measures: MeasureChanges { written, removed, unchanged_scales },
            erasures: self.erasures.clone(),
            author,
        }
    }

    /// Everything to write, marking a save as under way. `None` if there's
    /// nothing to save or a save is already running.
    pub fn begin_save(&mut self, author: String) -> Option<Changes> {
        if !self.can_edit() || !self.dirty || self.saving.is_some() {
            return None;
        }
        let adds: Vec<&HighlightEntry> = self.new_highlights().collect();
        let new_markups: Vec<&MarkupEntry> = self.new_markups().collect();
        let deleted: Vec<(u64, AnnotKey)> = self.deleted().collect();
        let changes = self.changes(author);

        let pages = changes.pages();
        let mut expected: HashMap<Group, Vec<u64>> = HashMap::new();
        let kept = |uid: &u64| !self.removed.contains_key(uid);
        // What stays in the file, by position: shown items with keys. (Every
        // shown item with a key is in `file`; removed ones are being deleted.)
        for e in self.highlights.iter().filter(|e| e.hl.key.is_some() && pages.contains(&e.hl.page) && kept(&e.uid)) {
            expected.entry((e.hl.page, false)).or_default().push(e.uid);
        }
        for e in self.markups.iter().filter(|e| e.markup.key.is_some() && pages.contains(&e.markup.page) && kept(&e.uid)) {
            expected.entry((e.markup.page, true)).or_default().push(e.uid);
        }
        // Then what's added, in the order written.
        for e in &adds {
            expected.entry((e.hl.page, false)).or_default().push(e.uid);
        }
        for e in &new_markups {
            expected.entry((e.markup.page, true)).or_default().push(e.uid);
        }
        let scales = changes.scales.as_ref().map(|s| Box::new(s.scales.clone()));
        let layers = changes.layers.clone().map(Box::new);
        // Compare the saved editable state, not the temporary publication artwork.
        let measures: Vec<_> = changes.measures.written.iter().filter_map(|m| self.measures.get(m.id).cloned()).collect();
        let measures_removed: Vec<MarkupId> =
            self.file_measures.values().filter(|m| self.measures.get(m.id).is_none()).map(|m| m.id).collect();
        self.saving = Some(Saving {
            page_labels: changes.page_labels.clone(),
            pins: changes.pins.clone(),
            deleted: deleted.into_iter().map(|(uid, _)| uid).collect(),
            expected,
            scales,
            layers,
            measures,
            measures_removed,
            erasures: changes.erasures.clone(),
        });
        Some(changes)
    }

    /// Parts of pages' drawing erased since the last save, in the order they
    /// were: shown as paper until a save writes them into the pages.
    pub fn erasures(&self) -> &[Erasure] {
        &self.erasures
    }

    /// Erasures just written go from those still to save, and from undo and
    /// redo: the page's drawing no longer has what they took out to put
    /// back.
    fn settle_erasures(&mut self, written: &[Erasure]) {
        for erasure in written {
            if let Some(at) = self.erasures.iter().position(|e| e == erasure) {
                self.erasures.remove(at);
            }
        }
        let unwritten = |step: &Step| !matches!(step, Step::Erased(e) if written.contains(e));
        self.undo.retain(unwritten);
        self.redo.retain(unwritten);
    }

    /// The save failed: nothing in the file changed.
    pub fn save_failed(&mut self) {
        self.saving = None;
    }

    /// The save finished, and `highlights` and `markups` are everything now
    /// on `pages`, the pages it changed. Gives `false` if what came back
    /// didn't match what was written -- something else changed the file --
    /// in which case those pages are shown as read and undo history is
    /// cleared.
    pub fn saved(&mut self, pages: &[usize], highlights: Vec<Highlight>, markups: Vec<Markup>) -> bool {
        let Some(saving) = self.saving.take() else {
            self.replace_pages(pages, highlights, markups, &HashSet::new());
            return false;
        };
        // The erasures written are the file's now, whatever else came back.
        self.settle_erasures(&saving.erasures);
        let groups: BTreeSet<Group> = pages.iter().flat_map(|&p| [(p, false), (p, true)]).collect();
        // Each group's keys and notes as read, checked against what was
        // written before anything changes.
        let mut read: HashMap<Group, Vec<Option<(AnnotKey, String, String)>>> = HashMap::new();
        for h in &highlights {
            read.entry((h.page, false)).or_default().push(h.key.map(|k| (k, h.comment.clone(), h.author.clone())));
        }
        for m in &markups {
            read.entry((m.page, true)).or_default().push(m.key.map(|k| (k, m.comment.clone(), m.author.clone())));
        }
        let matches = groups.iter().all(|group| {
            let got = read.get(group).map_or(&[][..], Vec::as_slice);
            let expected = saving.expected.get(group).map_or(0, Vec::len);
            got.len() == expected && got.iter().all(Option::is_some)
        });
        if !matches {
            let written: HashSet<u64> = saving.expected.values().flatten().copied().collect();
            self.replace_pages(pages, highlights, markups, &written);
            return false;
        }

        // Every key that changes, applied in one pass over what's shown and
        // removed rather than a search per annotation.
        let mut keys: HashMap<u64, Option<AnnotKey>> = HashMap::new();
        for uid in &saving.deleted {
            self.file.remove(uid);
            // Restored since the save began: it's no longer in the file.
            keys.insert(*uid, None);
        }
        // A new annotation is written under the name the save was given, so
        // it takes that name here: otherwise what it holds in the file and
        // what it holds here would differ from the moment it is written, and
        // the document would never be clean again. One already in the file
        // keeps whatever it says here, so a name retyped while the save ran
        // is still to save, as a note retyped then is.
        let mut signed: HashMap<u64, String> = HashMap::new();
        for group in &groups {
            let (Some(expected), Some(got)) = (saving.expected.get(group), read.remove(group)) else { continue };
            for (uid, (key, comment, author)) in expected.iter().zip(got.into_iter().flatten()) {
                if !self.file.contains_key(uid) {
                    signed.insert(*uid, author.clone());
                }
                self.file.insert(*uid, InFile { key, comment, author });
                keys.insert(*uid, Some(key));
            }
        }
        for e in &mut self.highlights {
            if let Some(key) = keys.get(&e.uid) {
                e.hl.key = *key;
            }
            if let Some(author) = signed.get(&e.uid) {
                e.hl.author.clone_from(author);
            }
        }
        for e in &mut self.markups {
            if let Some(key) = keys.get(&e.uid) {
                e.markup.key = *key;
            }
            if let Some(author) = signed.get(&e.uid) {
                e.markup.author.clone_from(author);
            }
        }
        for (uid, item) in &mut self.removed {
            if let Some(key) = keys.get(uid) {
                item.set_key(*key);
            }
        }
        self.highlights.sort_by_key(|e| order(e.hl.page, e.hl.key));
        self.markups.sort_by_key(|e| order(e.markup.page, e.markup.key));
        if let Some(scales) = saving.scales {
            self.file_scales = *scales;
        }
        if let Some(layers) = saving.layers {
            self.file_layers = *layers;
        }
        if let Some(labels) = saving.page_labels { self.file_page_labels = labels; }
        if let Some(pins) = saving.pins {
            self.file_pins = pins;
        }
        // The file now holds the measurements written, and holds no more of
        // those taken out.
        for markup in saving.measures {
            self.file_measures.insert(markup.id, markup);
        }
        for id in saving.measures_removed {
            self.file_measures.remove(&id);
        }
        self.prune();
        self.refresh();
        true
    }

    /// Shows `pages` exactly as `highlights` and `markups` read them. What
    /// was on them in the file, or `written` to it, goes; what was added since
    /// stays, unsaved. Undo history, which may refer to what's gone, is
    /// forgotten.
    fn replace_pages(&mut self, pages: &[usize], highlights: Vec<Highlight>, markups: Vec<Markup>, written: &HashSet<u64>) {
        let on = |page: usize| pages.contains(&page);
        let file = &self.file;
        let from_file = |uid: u64| file.contains_key(&uid) || written.contains(&uid);
        self.highlights.retain(|e| !(on(e.hl.page) && from_file(e.uid)));
        self.markups.retain(|e| !(on(e.markup.page) && from_file(e.uid)));
        self.removed.retain(|_, item| !on(item.page()));
        self.file.retain(|_, f| !on(f.key.page));
        self.undo.clear();
        self.redo.clear();
        self.load(highlights, markups);
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{MarkupKind, PdfBox};

    const YELLOW: Rgb = [1.0, 0.93, 0.25];
    const BLUE: Rgb = [0.45, 0.76, 1.0];

    fn quad(y: f32) -> PdfBox {
        PdfBox { left: 72.0, bottom: y, right: 300.0, top: y + 12.0 }
    }

    fn highlight(page: usize, key: Option<usize>, comment: &str) -> Highlight {
        Highlight {
            key: key.map(|index| AnnotKey { page, index }),
            page,
            quads: vec![quad(700.0)],
            color: YELLOW,
            comment: comment.to_owned(),
            author: String::new(),
            snippet: String::new(),
        }
    }

    fn markup(page: usize, key: Option<usize>, points: bool) -> Markup {
        Markup {
            key: key.map(|index| AnnotKey { page, index }),
            page,
            kind: MarkupKind::Rectangle,
            points: if points { vec![[1.0, 1.0], [5.0, 5.0]] } else { Vec::new() },
            bounds: PdfBox { left: 1.0, bottom: 1.0, right: 5.0, top: 5.0 },
            color: [1.0, 0.0, 0.0],
            width: 1.0,
            style: Default::default(),
            name: String::new(),
            comment: String::new(),
            author: String::new(),
        }
    }

    #[test]
    fn signature_protection_survives_failure_and_allows_hydration() {
        use crate::domain::SignatureDiscovery;
        for discovery in [SignatureDiscovery::Present { count: 1 }, SignatureDiscovery::Unknown] {
            let mut s = opened();
            s.apply(Command::AddHighlights(vec![highlight(0, None, "pending")]));
            assert!(s.is_dirty() && s.can_undo());
            s.set_signature_discovery(discovery);
            let count = s.highlights().len();
            assert!(s.apply(Command::AddHighlights(vec![highlight(0, None, "blocked")])).is_empty());
            assert!(s.apply_merged(Command::AddHighlights(vec![highlight(0, None, "blocked")])).is_empty());
            assert_eq!(s.highlights().len(), count);
            assert!(!s.can_undo() && !s.can_redo());
            assert!(!s.undo() && !s.redo());
            assert!(s.begin_save("me".into()).is_none());
            let layers = s.layers().clone();
            s.layer_for_new("must not create", None);
            assert_eq!(s.layers(), &layers);
            s.block_editing(true);
            s.save_failed();
            s.block_editing(false);
            assert!(s.is_signature_read_only() && !s.can_edit());
            s.load_pins(vec![crate::pins::Pin::new(0, [10.0, 20.0], "loaded".into(), [1.0, 0.0, 0.0])]);
            assert_eq!(s.pins().len(), 1, "read-only must not block hydration");
            s.set_signature_discovery(SignatureDiscovery::NoSignaturesDetected);
            assert!(s.can_edit() && s.can_undo());
        }
    }

    /// A page with two saved highlights and a saved markup read from the file.
    fn opened() -> Session {
        let mut s = Session::default();
        s.load(vec![highlight(0, Some(0), "first"), highlight(0, Some(2), "second")], vec![markup(0, Some(1), false)]);
        s
    }

    /// What the worker reads back from the file after writing `changes` to a
    /// file that held `before`, for the pages the changes touch.
    fn read_back(before: &[(usize, char, String)], changes: &Changes) -> (Vec<usize>, Vec<Highlight>, Vec<Markup>) {
        // `before` is (index, 'h' or 'm', comment) on page 0, in /Annots order.
        let mut annots: Vec<(char, String)> = before.iter().map(|(_, k, c)| (*k, c.clone())).collect();
        for edit in &changes.edits {
            annots[edit.key.index].1.clone_from(&edit.comment);
        }
        let mut deletes: Vec<usize> = changes.deletes.iter().map(|k| k.index).collect();
        deletes.sort_unstable_by(|a, b| b.cmp(a));
        for i in deletes {
            annots.remove(i);
        }
        annots.extend(changes.adds.iter().map(|a| ('h', a.comment.clone())));
        annots.extend(changes.markups.iter().map(|m| ('m', m.comment.clone())));
        let (mut highlights, mut markups) = (Vec::new(), Vec::new());
        for (index, (kind, comment)) in annots.into_iter().enumerate() {
            if kind == 'h' {
                highlights.push(highlight(0, Some(index), &comment));
            } else {
                let mut m = markup(0, Some(index), true);
                m.comment = comment;
                markups.push(m);
            }
        }
        (vec![0], highlights, markups)
    }

    fn file_now(s: &Session) -> Vec<(usize, char, String)> {
        let is_highlight = |uid: &u64| s.highlight(*uid).is_some() || matches!(s.removed.get(uid), Some(Item::Highlight(_)));
        let mut all: Vec<(usize, char, String)> =
            s.file.iter().map(|(uid, f)| (f.key.index, if is_highlight(uid) { 'h' } else { 'm' }, f.comment.clone())).collect();
        all.sort();
        all
    }

    fn save(s: &mut Session) -> bool {
        let before = file_now(s);
        let changes = s.begin_save("me".into()).expect("something to save");
        let (pages, highlights, markups) = read_back(&before, &changes);
        s.saved(&pages, highlights, markups)
    }

    #[test]
    fn print_snapshot_preserves_dirty_state_and_undo() {
        let mut s = opened();
        s.apply(Command::AddHighlights(vec![highlight(0, None, "print me")]));
        let snapshot = s.changes("me".into());
        assert_eq!(snapshot.adds.len(), 1);
        assert_eq!(snapshot.adds[0].comment, "print me");
        assert!(s.is_dirty());
        assert!(!s.is_saving());
        assert!(s.undo());
        assert!(!s.is_dirty());
    }

    #[test]
    fn a_new_highlight_can_be_undone_and_redone_and_undoing_leaves_nothing_to_save() {
        let mut s = opened();
        assert!(!s.is_dirty() && !s.can_undo());
        let uids = s.apply(Command::AddHighlights(vec![highlight(0, None, "new")]));
        assert_eq!(uids.len(), 1);
        assert!(s.is_dirty() && s.highlight(uids[0]).unwrap().is_new());
        assert_eq!(s.highlights().last().unwrap().uid, uids[0], "unsaved ones last on the page");

        assert!(s.undo());
        assert!(s.highlight(uids[0]).is_none());
        assert!(!s.is_dirty(), "back to the file as it was");
        assert!(s.redo());
        assert_eq!(s.highlight(uids[0]).unwrap().hl.comment, "new");
        assert!(s.is_dirty());
        assert!(!s.redo());
    }

    #[test]
    fn a_new_change_clears_what_could_be_redone() {
        let mut s = opened();
        s.apply(Command::AddHighlights(vec![highlight(0, None, "a")]));
        s.undo();
        assert!(s.can_redo());
        s.apply(Command::AddMarkup(markup(0, None, true)));
        assert!(!s.can_redo());
    }

    #[test]
    fn a_saved_note_edit_keeps_its_colour_and_undoing_it_leaves_nothing_to_save() {
        let mut s = opened();
        let uid = s.highlights()[0].uid;
        s.apply(Command::EditNote { uid, comment: "changed".into(), color: BLUE });
        let e = s.highlight(uid).unwrap();
        assert_eq!((e.hl.comment.as_str(), e.hl.color), ("changed", YELLOW), "a saved colour stays");
        assert!(s.is_dirty());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.edits, vec![AnnotEdit { key: AnnotKey { page: 0, index: 0 }, comment: "changed".to_owned(), author: String::new() }]);
        s.save_failed();
        s.undo();
        assert!(!s.is_dirty());
        // Editing back to what the file says is no change either.
        s.apply(Command::EditNote { uid, comment: "x".into(), color: YELLOW });
        s.apply(Command::EditNote { uid, comment: "first".into(), color: YELLOW });
        assert!(!s.is_dirty());
    }

    #[test]
    fn a_new_highlight_takes_a_new_colour_and_an_unchanged_note_is_no_step() {
        let mut s = opened();
        let uid = s.apply(Command::AddHighlights(vec![highlight(0, None, "")]))[0];
        s.apply(Command::EditNote { uid, comment: String::new(), color: BLUE });
        assert_eq!(s.highlight(uid).unwrap().hl.color, BLUE);
        s.apply(Command::EditNote { uid, comment: String::new(), color: BLUE });
        s.undo();
        assert_eq!(s.highlight(uid).unwrap().hl.color, YELLOW, "one step, not two");
    }

    #[test]
    fn removing_a_saved_markup_deletes_it_shows_it_crossed_out_and_undo_brings_it_back() {
        let mut s = opened();
        let uid = s.markups()[0].uid;
        s.apply(Command::Remove(uid));
        assert!(s.markup(uid).is_none());
        assert_eq!(s.erased().len(), 1);
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.deletes, vec![AnnotKey { page: 0, index: 1 }]);
        s.save_failed();
        s.undo();
        assert_eq!(s.markup(uid).unwrap().markup.key, Some(AnnotKey { page: 0, index: 1 }));
        assert!(s.erased().is_empty() && !s.is_dirty());
    }

    /// Restyling a markup this session drew is one step, and undo puts back
    /// everything it changed at once.
    #[test]
    fn restyling_a_new_markup_is_one_step_to_undo() {
        let mut s = opened();
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        let before = s.markup(uid).unwrap().markup.clone();
        let look = Look {
            color: [0.0, 0.0, 1.0],
            width: 3.0,
            style: DrawStyle { fill: Some([0.0, 1.0, 0.0]), ..DrawStyle::default() },
            name: "Site hut".to_owned(),
            comment: "for the programme".to_owned(),
        };
        s.apply(Command::Restyle { uid, look: Box::new(look) });
        let after = &s.markup(uid).unwrap().markup;
        assert_eq!((after.color, after.width, after.name.as_str()), ([0.0, 0.0, 1.0], 3.0, "Site hut"));
        assert_eq!(after.style.fill, Some([0.0, 1.0, 0.0]));
        s.undo();
        assert_eq!(s.markup(uid).unwrap().markup, before, "one step, and all of it");
    }

    /// Several things changed at once from the details panel undo together,
    /// and redo together; what the batch didn't change isn't part of it.
    #[test]
    fn a_batch_of_changes_is_one_step_to_undo_and_redo() {
        let mut s = opened();
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        let (a, b) = (measure(100.0), measure(200.0));
        let (a_id, b_id) = (a.id, b.id);
        s.apply(Command::AddMeasure(Box::new(a)));
        s.apply(Command::AddMeasure(Box::new(b)));
        let before = (s.markup(uid).unwrap().markup.clone(), s.measures().get(a_id).unwrap().clone(), s.measures().get(b_id).unwrap().clone());

        let renamed = |s: &Session, id| {
            let mut m = s.measures().get(id).unwrap().clone();
            m.meta.name = "Kerb".to_owned();
            Box::new(m)
        };
        let saved = s.markups()[0].uid;
        let look = |name: &str| Box::new(Look { color: [0.0, 0.0, 1.0], width: 3.0, style: DrawStyle::default(), name: name.to_owned(), comment: String::new() });
        s.apply(Command::Batch(vec![
            Command::ChangeMeasure(renamed(&s, a_id)),
            Command::ChangeMeasure(renamed(&s, b_id)),
            Command::Restyle { uid, look: look("Kerb") },
            // Already in the file, so not restyled: see the test below.
            Command::Restyle { uid: saved, look: look("Kerb") },
        ]));
        let names = |s: &Session| (s.markup(uid).unwrap().markup.name.clone(), s.measures().get(a_id).unwrap().meta.name.clone(), s.measures().get(b_id).unwrap().meta.name.clone());
        assert_eq!(names(&s), ("Kerb".to_owned(), "Kerb".to_owned(), "Kerb".to_owned()));

        assert!(s.undo());
        assert_eq!((s.markup(uid).unwrap().markup.clone(), s.measures().get(a_id).unwrap().clone(), s.measures().get(b_id).unwrap().clone()), before);
        // The two measurements' adding is still there to undo, one by one.
        assert!(s.measures().get(b_id).is_some());
        assert!(s.redo());
        assert_eq!(names(&s), ("Kerb".to_owned(), "Kerb".to_owned(), "Kerb".to_owned()));

        // A batch that changes nothing is nothing to undo.
        assert!(s.undo());
        let unchanged = s.measures().get(a_id).unwrap().clone();
        s.apply(Command::Batch(vec![Command::ChangeMeasure(Box::new(unchanged))]));
        assert!(s.redo(), "nothing new was done, so the batch is still there to redo");
    }

    /// One the file already holds is drawn by the appearance written into it,
    /// which nothing rewrites: restyling it would show one thing and keep
    /// another, so it is left alone.
    #[test]
    fn a_saved_markup_is_not_restyled() {
        let mut s = opened();
        let uid = s.markups()[0].uid;
        let before = s.markup(uid).unwrap().markup.clone();
        let look = Look { color: [0.0, 0.0, 1.0], width: 9.0, style: DrawStyle::default(), name: "x".to_owned(), comment: String::new() };
        s.apply(Command::Restyle { uid, look: Box::new(look) });
        assert_eq!(s.markup(uid).unwrap().markup, before, "the file's own drawing stands");
        assert!(!s.can_undo(), "and nothing to undo");
    }

    #[test]
    fn a_save_keeps_uids_and_undo_still_works_after_it() {
        let mut s = opened();
        let second = s.highlights()[1].uid;
        let markup_uid = s.markups()[0].uid;
        let added = s.apply(Command::AddHighlights(vec![highlight(0, None, "added")]))[0];
        s.apply(Command::Remove(markup_uid));
        assert!(save(&mut s));
        assert!(!s.is_dirty());
        // The markup at index 1 went, so the second highlight moved up, and
        // the new one follows it.
        assert_eq!(s.highlight(second).unwrap().hl.key, Some(AnnotKey { page: 0, index: 1 }));
        assert_eq!(s.highlight(added).unwrap().hl.key, Some(AnnotKey { page: 0, index: 2 }));
        assert!(s.erased().is_empty());

        // Undoing the removal after the save: it's gone from the file now, so
        // it would be added again -- but a markup read from the file has no
        // shape of its own to write, so there's nothing to save.
        s.undo();
        assert!(s.markup(markup_uid).unwrap().markup.key.is_none());
        // Undoing the new highlight after the save deletes it from the file.
        s.undo();
        assert!(s.highlight(added).is_none());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.deletes, vec![AnnotKey { page: 0, index: 2 }]);
        assert!(changes.markups.is_empty());
    }

    #[test]
    fn changes_made_while_a_save_runs_survive_it() {
        let mut s = opened();
        let first = s.highlights()[0].uid;
        let added = s.apply(Command::AddHighlights(vec![highlight(0, None, "added")]))[0];
        let before = file_now(&s);
        let changes = s.begin_save("me".into()).unwrap();
        assert!(s.begin_save("me".into()).is_none(), "one save at a time");

        // Meanwhile: another highlight, the one being saved removed, and a
        // note changed.
        let during = s.apply(Command::AddHighlights(vec![highlight(0, None, "during")]))[0];
        s.apply(Command::Remove(added));
        s.apply(Command::EditNote { uid: first, comment: "edited during".into(), color: YELLOW });

        let (pages, highlights, markups) = read_back(&before, &changes);
        assert!(s.saved(&pages, highlights, markups));
        assert!(s.is_dirty());
        assert!(s.highlight(during).unwrap().is_new());
        let next = s.begin_save("me".into()).unwrap();
        assert_eq!(next.adds.len(), 1);
        assert_eq!(next.deletes, vec![AnnotKey { page: 0, index: 3 }], "the highlight saved, then removed");
        assert_eq!(next.edits, vec![AnnotEdit { key: AnnotKey { page: 0, index: 0 }, comment: "edited during".to_owned(), author: String::new() }]);
    }

    #[test]
    fn a_save_that_reads_back_differently_shows_the_file_and_forgets_history() {
        let mut s = opened();
        s.apply(Command::AddHighlights(vec![highlight(0, None, "added")]));
        let _ = s.begin_save("me".into()).unwrap();
        // Something else wrote the file too: one highlight more than expected.
        let read = vec![highlight(0, Some(0), "first"), highlight(0, Some(2), "second"), highlight(0, Some(3), "added"), highlight(0, Some(4), "stranger")];
        assert!(!s.saved(&[0], read, vec![markup(0, Some(1), false)]));
        assert_eq!(s.highlights().len(), 4);
        assert_eq!(s.markups().len(), 1);
        assert!(!s.is_dirty() && !s.can_undo());
    }

    fn a4() -> markup_model::Rect {
        markup_model::Rect::from_corners(markup_model::Pt::new(0.0, 0.0), markup_model::Pt::new(595.0, 842.0))
    }

    /// Scales holding page 0 at 1:`ratio`.
    fn scales_at(ratio: f64) -> (ScaleStore, markup_model::ScaleId) {
        let mut store = ScaleStore::default();
        let scale = markup_model::Scale::from_ratio(markup_model::ScaleId::new(), ratio).unwrap();
        let id = scale.id;
        store.set_scale(scale);
        store.set_page_scale(0, a4(), id);
        (store, id)
    }

    #[test]
    fn setting_a_scale_is_a_change_that_undoes_like_any_other() {
        let mut s = opened();
        assert!(!s.is_dirty());
        let (store, id) = scales_at(100.0);
        s.apply(Command::SetScales(store));
        assert!(s.is_dirty());
        assert_eq!(s.scales().page_default(0).map(|v| v.scale), Some(id));
        // Setting the same scales again is no change.
        s.apply(Command::SetScales(s.scales().clone()));
        s.undo();
        assert!(s.scales().page_default(0).is_none() && !s.is_dirty(), "one step");
        s.redo();
        assert!(s.scales().page_default(0).is_some() && s.is_dirty());
    }

    #[test]
    fn a_save_writes_the_pages_whose_scales_changed_and_remembers_them() {
        let mut s = opened();
        let (store, id) = scales_at(100.0);
        s.apply(Command::SetScales(store));
        let changes = s.begin_save("me".into()).unwrap();
        let written = changes.scales.expect("scales to write");
        assert_eq!(written.pages, vec![0]);
        assert!(s.saved(&[], Vec::new(), Vec::new()), "no annotations changed");
        assert!(!s.is_dirty(), "the file now holds them");

        // Recalibrating the same scale rewrites every page that uses it.
        let mut store = s.scales().clone();
        store.set_page_scale(3, a4(), id);
        s.apply(Command::SetScales(store));
        let mut store = s.scales().clone();
        let mut scale = store.scale(id).unwrap().clone();
        scale.metres_per_point_x *= 2.0;
        scale.metres_per_point_y *= 2.0;
        store.set_scale(scale);
        s.apply(Command::SetScales(store));
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.scales.unwrap().pages, vec![0, 3]);
        s.save_failed();
        s.undo();
        s.undo();
        assert!(!s.is_dirty(), "back to what the file holds");
    }

    /// The ratio a page measures at.
    fn ratio_of(s: &Session, page: u32) -> Option<f64> {
        let scales = s.scales();
        scales.page_default(page).and_then(|v| scales.scale(v.scale)).and_then(markup_model::Scale::ratio)
    }

    #[test]
    fn a_scale_change_undoes_to_what_the_file_holds() {
        let mut s = opened();
        let (from_file, _) = scales_at(100.0);
        s.load_scales(from_file);
        assert_eq!(ratio_of(&s, 0), Some(100.0));
        assert!(!s.is_dirty(), "the file's scales aren't a change");

        let (mine, _) = scales_at(50.0);
        s.apply(Command::SetScales(mine));
        assert_eq!(ratio_of(&s, 0), Some(50.0));
        assert!(s.is_dirty());
        s.undo();
        assert_eq!(ratio_of(&s, 0), Some(100.0), "back to the file's");
        assert!(!s.is_dirty());
    }

    #[test]
    fn a_scale_changed_before_the_file_was_read_stands_but_cannot_be_undone() {
        let mut s = opened();
        let (mine, _) = scales_at(50.0);
        s.apply(Command::SetScales(mine));
        let (from_file, _) = scales_at(100.0);
        s.load_scales(from_file);
        assert_eq!(ratio_of(&s, 0), Some(50.0), "mine stands");
        assert!(s.is_dirty(), "and still differs from the file");
        // Undoing it would step back to "no scales", which the file never
        // had, so that step is gone.
        assert!(!s.can_undo());
    }

    /// A length measurement on page 0, from (0,0) to (`length`,0).
    fn measure(length: f64) -> MeasureMarkup {
        MeasureMarkup::new(0, markup_model::MarkupKind::Length, markup_model::Geometry::Line { a: markup_model::Pt::new(0.0, 0.0), b: markup_model::Pt::new(length, 0.0) })
    }

    #[test]
    fn save_plan_writes_markups_back_to_front_like_the_window() {
        // PDF readers, print and flattened renders paint /Annots in file order.
        let mut s = opened();
        for z in [6, 2, 5, 0, 3, 1, 4] {
            let mut m = measure(20.0 + z as f64);
            m.extras.z = markup_model::ZOrder(z);
            s.apply(Command::AddMeasure(Box::new(m)));
        }
        let shown: Vec<_> = s.measures().stacked(0, s.layers()).into_iter().map(|m| m.id).collect();
        let written: Vec<_> = s.changes("me".into()).measures.written.iter().map(|m| m.id).collect();
        assert_eq!(written, shown);
    }

    #[test]
    fn written_pdf_stacks_annotations_like_the_window_after_edits_and_layer_moves() {
        use pdf_content::lopdf::Document;
        let names = |bytes: &[u8]| -> Vec<String> {
            let doc = Document::load_mem(bytes).unwrap();
            let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
            let entries = doc.dereference(page.get(b"Annots").unwrap()).unwrap().1.as_array().unwrap();
            entries.iter().map(|e| {
                let dict = doc.dereference(e).unwrap().1.as_dict().unwrap();
                pdf_content::lopdf::decode_text_string(dict.get(b"NM").unwrap()).unwrap()
            }).collect()
        };
        let shown = |s: &Session| -> Vec<String> { s.measures().stacked(0, s.layers()).into_iter().map(|m| m.id.to_nm()).collect() };
        let write = |s: &Session, bytes: Vec<u8>| crate::annots::append_unsaved(bytes, &s.changes("me".into())).unwrap().bytes;
        let save = |s: &mut Session| {
            s.begin_save("me".into()).unwrap();
            assert!(s.saved(&[], Vec::new(), Vec::new()));
        };

        let mut s = opened();
        let mut layers = s.layers().clone();
        let (walls, notes) = (layers.add("Walls"), layers.add("Notes"));
        s.apply(Command::SetLayers(layers));
        let mut ids = Vec::new();
        for layer in [notes, walls, notes, walls] {
            let mut m = measure(30.0 + 10.0 * ids.len() as f64);
            m.layer = layer;
            ids.push(m.id);
            s.apply(Command::AddMeasure(Box::new(m)));
        }
        let bytes = write(&s, pdf_content::fixtures::blank_page_pdf(600, 800));
        assert_eq!(names(&bytes), shown(&s), "new markups");
        save(&mut s);

        // Written again, the backmost keeps its place rather than jumping to the front.
        let back = shown(&s)[0].clone();
        let mut edited = s.measures().iter().map(|(m, _)| m).find(|m| m.id.to_nm() == back).unwrap().clone();
        edited.meta.author = "Changed".into();
        s.apply(Command::ChangeMeasure(Box::new(edited)));
        let bytes = write(&s, bytes);
        assert_eq!(names(&bytes), shown(&s), "after an edit");
        save(&mut s);

        // Moving a layer changes no markup, but does change how the page stacks.
        let before = names(&bytes);
        let mut layers = s.layers().clone();
        let (back_layer, front_layer) = if layers.rank(walls) < layers.rank(notes) { (walls, notes) } else { (notes, walls) };
        assert!(layers.place(back_layer, markup_model::Place::Above(front_layer)));
        s.apply(Command::SetLayers(layers));
        let bytes = write(&s, bytes);
        assert_ne!(names(&bytes), before);
        assert_eq!(names(&bytes), shown(&s), "after a layer move");
    }

    #[test]
    fn grouping_modern_markups_is_one_undoable_membership_edit() {
        let mut s = opened();
        let mut length = measure(20.0);
        length.extras.group = Some("Existing group label".into());
        length.meta.label = "Run".into();
        let mut drawing = measure(30.0);
        drawing.kind = markup_model::MarkupKind::Arrow;
        drawing.extras.z = markup_model::ZOrder(12);
        let (a, b) = (length.id, drawing.id);
        let mut expected = vec![a, b];
        expected.sort_unstable();
        s.load_measures(vec![length.clone(), drawing.clone()]);
        assert!(s.group_members(a).is_empty());
        assert!(s.ungroup_command(&[a, b]).is_none());
        assert!(s.group_command(&[a, a]).is_none());
        assert!(s.group_command(&[a, MarkupId::new()]).is_none());
        let command = s.group_command(&[b, a, b]).unwrap();
        assert!(!s.is_dirty() && !s.can_undo(), "building a command changes nothing");
        s.apply(command);
        assert_eq!(s.group_members(a), expected);
        assert_eq!(s.group_members(b), expected);
        assert!(s.group_command(&[a, b]).is_none(), "already one group");
        let group = s.measures().get(a).unwrap().group_id.unwrap();
        length.group_id = Some(group);
        drawing.group_id = Some(group);
        assert_eq!(s.measures().get(a), Some(&length));
        assert_eq!(s.measures().get(b), Some(&drawing));
        assert!(s.undo() && !s.is_dirty());
        assert!(s.group_members(a).is_empty());
        assert!(s.redo() && s.is_dirty());
        assert_eq!(s.measures().get(a).unwrap().group_id, Some(group));

        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 2);
        assert_eq!(changes.measures.removed.len(), 2);
        assert!(changes.measures.written.iter().all(|m| m.group_id == Some(group)));
        s.apply(s.ungroup_command(&[b]).unwrap());
        assert!(s.saved(&[], Vec::new(), Vec::new()));
        assert!(s.is_dirty(), "ungrouping during the save still needs saving");
        assert!(s.group_members(a).is_empty() && s.group_members(b).is_empty());
        assert!(s.undo() && !s.is_dirty(), "one undo restores the group as saved");
        assert_eq!(s.group_members(a), expected);
        assert!(s.redo());
        assert!(s.group_members(b).is_empty());
    }

    #[test]
    fn regrouping_keeps_existing_groups_whole_and_undo_restores_the_old_group() {
        let mut s = opened();
        let mut a = measure(20.0);
        let mut b = measure(30.0);
        let c = measure(40.0);
        let old_group = MarkupGroupId::new();
        for m in [&mut a, &mut b] {
            m.group_id = Some(old_group);
            m.group_name = "Canopy".into();
            m.group_angle = 0.75;
        }
        let (a_id, b_id, c_id) = (a.id, b.id, c.id);
        s.load_measures(vec![a, b, c]);
        s.apply(s.group_command(&[a_id, c_id]).unwrap());
        assert_ne!(s.measures().get(a_id).unwrap().group_id, Some(old_group));
        let mut expected = vec![a_id, b_id, c_id];
        expected.sort_unstable();
        assert_eq!(s.group_members(b_id), expected);
        for id in [a_id, b_id, c_id] {
            let m = s.measures().get(id).unwrap();
            assert!(m.group_name.is_empty());
            assert_eq!(m.group_angle, 0.0);
        }
        assert!(s.undo() && !s.is_dirty());
        assert!(s.group_members(c_id).is_empty());
        s.apply(s.ungroup_command(&[b_id]).unwrap());
        let check = |s: &Session, group, name, angle| {
            for id in [a_id, b_id] {
                let m = s.measures().get(id).unwrap();
                assert_eq!((m.group_id, m.group_name.as_str(), m.group_angle), (group, name, angle));
            }
        };
        check(&s, None, "", 0.0);
        assert!(s.undo() && !s.is_dirty());
        check(&s, Some(old_group), "Canopy", 0.75);
        assert!(s.redo());
        check(&s, None, "", 0.0);
    }

    #[test]
    fn renaming_is_one_undoable_save_edit_and_preserves_membership_and_angle() {
        let mut s = opened();
        let mut a = measure(20.0);
        let mut b = measure(30.0);
        let mut elsewhere = measure(40.0);
        let group = MarkupGroupId::new();
        for m in [&mut a, &mut b, &mut elsewhere] {
            m.group_id = Some(group);
            m.group_name = "Old name".into();
            m.group_angle = -0.5;
        }
        elsewhere.page = 1;
        a.meta.name = "Member's own name".into();
        let (a_id, b_id, elsewhere_id) = (a.id, b.id, elsewhere.id);
        s.load_measures(vec![a.clone(), b.clone(), elsewhere.clone()]);
        assert!(s.rename_group_command(a_id, "Old name").is_none());
        assert!(s.rename_group_command(MarkupId::new(), "New name").is_none());
        let rename = s.rename_group_command(b_id, "New name").unwrap();
        assert!(!s.is_dirty() && !s.can_undo());
        s.apply(rename);
        for m in [&mut a, &mut b] {
            m.group_name = "New name".into();
            assert_eq!(s.measures().get(m.id), Some(&*m));
        }
        assert_eq!(s.measures().get(elsewhere_id), Some(&elsewhere));
        assert!(s.undo() && !s.is_dirty());
        assert_eq!(s.measures().get(a_id).unwrap().group_name, "Old name");
        assert!(s.redo() && s.is_dirty());
        assert_eq!(s.measures().get(a_id), Some(&a));

        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 2);
        assert!(changes.measures.written.contains(&a) && changes.measures.written.contains(&b));
        assert!(s.saved(&[], Vec::new(), Vec::new()) && !s.is_dirty());
        s.apply(s.rename_group_command(a_id, "").unwrap());
        assert!(s.measures().get(b_id).unwrap().group_name.is_empty());
        assert!(s.undo() && !s.is_dirty());
        assert_eq!(s.measures().get(b_id), Some(&b));
    }

    #[test]
    fn protected_members_are_reported_but_block_group_edits() {
        let mut s = opened();
        let mut a = measure(20.0);
        let mut b = measure(30.0);
        let c = measure(40.0);
        let mut elsewhere = measure(50.0);
        let layer = LayerId::new();
        let group = MarkupGroupId::new();
        a.group_id = Some(group);
        b.group_id = Some(group);
        b.layer = layer;
        elsewhere.page = 1;
        elsewhere.group_id = Some(group);
        let (a, b, c, elsewhere) = {
            let ids = (a.id, b.id, c.id, elsewhere.id);
            s.load_measures(vec![a, b, c, elsewhere]);
            ids
        };
        let mut layers = s.layers().clone();
        layers.insert(markup_model::Layer::new(layer, "Review"));
        s.load_layers(layers.clone());
        assert!(s.group_command(&[c, elsewhere]).is_none());
        assert!(s.ungroup_command(&[a, elsewhere]).is_none());
        let ungroup = s.ungroup_command(&[a]).unwrap();
        let regroup = s.group_command(&[a, c]).unwrap();
        let rename = s.rename_group_command(a, "Protected group").unwrap();
        assert!(s.rename_group_command(c, "Not grouped").is_none());
        let mut expected = vec![a, b];
        expected.sort_unstable();
        for (locked, visible) in [(true, true), (false, false)] {
            layers.set_locked(layer, locked);
            layers.set_visible(layer, visible);
            s.load_layers(layers.clone());
            assert_eq!(s.group_members(a), expected);
            assert_eq!(s.group_members(elsewhere), vec![elsewhere]);
            assert!(s.ungroup_command(&[a]).is_none());
            assert!(s.group_command(&[a, c]).is_none());
            assert!(s.rename_group_command(a, "Protected group").is_none());
            s.apply(ungroup.clone());
            s.apply(regroup.clone());
            s.apply(rename.clone());
            assert_eq!(s.group_members(a), expected, "stale commands cannot modify protected groups");
            assert!(!s.is_dirty() && !s.can_undo());
        }
        layers.set_visible(layer, true);
        s.load_layers(layers);
        s.block_editing(true);
        assert!(s.ungroup_command(&[a]).is_none());
        assert!(s.group_command(&[a, c]).is_none());
        s.block_editing(false);
        s.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
        assert!(s.ungroup_command(&[a]).is_none());
        assert!(s.group_command(&[a, c]).is_none());
        assert!(s.rename_group_command(a, "Read-only").is_none());
        assert_eq!(s.group_members(a), expected);
    }

    #[test]
    fn split_replaces_all_crossed_sources_in_one_step_at_their_stacking_depth() {
        let mut s = Session::default();
        let mut back = measure(5.0);
        back.extras.z = markup_model::ZOrder(0);
        let mut first = measure(30.0);
        first.extras.z = markup_model::ZOrder(1);
        first.extras.foreign_nm = Some("saved-line".into());
        first.meta.label = "First run".into();
        let mut second = measure(40.0);
        second.extras.z = markup_model::ZOrder(2);
        second.meta.label = "Second run".into();
        let mut front = measure(6.0);
        front.extras.z = markup_model::ZOrder(3);
        let originals = vec![back.clone(), first.clone(), second.clone(), front.clone()];
        s.load_measures(originals.clone());
        let stack = |s: &Session| s.measures().stacked(0, s.layers()).into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(stack(&s), originals);

        let cut = [Pt::new(10.0, -10.0), Pt::new(10.0, 10.0)];
        assert_eq!(s.split_page(0, &cut), SplitSummary { split: 2, unsupported: BTreeSet::new() });
        assert!(s.is_dirty());
        let pieces = stack(&s);
        assert_eq!(pieces.len(), 6);
        assert_eq!((&pieces[0], &pieces[5]), (&back, &front));
        for (parts, original) in [(&pieces[1..3], &first), (&pieces[3..5], &second)] {
            for piece in parts {
                assert!(originals.iter().all(|old| old.id != piece.id));
                assert_eq!((&piece.meta, piece.extras.z), (&original.meta, original.extras.z));
                assert!(piece.extras.foreign_nm.is_none());
            }
            assert_ne!(parts[0].id, parts[1].id);
        }
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 4);
        assert_eq!(changes.measures.removed.len(), 2);
        assert!(changes.measures.removed.contains(&(0, "saved-line".into())));
        s.save_failed();
        assert!(s.undo());
        assert!(!s.is_dirty() && !s.can_undo());
        assert_eq!(stack(&s), originals);
        assert!(s.redo());
        assert_eq!(stack(&s), pieces, "redo reuses the same piece IDs");
    }

    #[test]
    fn split_no_op_keeps_redo_and_reports_only_crossed_eligible_markups() {
        let mut s = Session::default();
        let mut layers = LayerStack::default();
        let hidden = layers.add("Hidden");
        layers.set_visible(hidden, false);
        let locked_folder = layers.add("Locked folder");
        let locked = layers.add_in(Some(locked_folder), "Visible child");
        layers.set_locked(locked_folder, true);
        s.load_layers(layers);
        let mut other_page = measure(20.0);
        other_page.page = 1;
        let mut hidden_arrow = measure(20.0);
        hidden_arrow.kind = markup_model::MarkupKind::Arrow;
        hidden_arrow.layer = hidden;
        let mut locked_line = measure(20.0);
        locked_line.layer = locked;
        let mut unnamed = measure(20.0);
        unnamed.extras.missing_pdf_name = true;
        let mut angle = measure(20.0);
        angle.kind = markup_model::MarkupKind::Angle;
        angle.geometry = markup_model::Geometry::Polyline { pts: vec![Pt::new(0.0, 0.0), Pt::new(20.0, 0.0), Pt::new(20.0, 5.0)] };
        let mut grouped = measure(20.0);
        grouped.group_id = Some(MarkupGroupId::new());
        let originals = vec![other_page, hidden_arrow, locked_line, unnamed, angle, grouped];
        s.load_measures(originals.clone());
        s.apply(Command::AddMeasure(Box::new(measure(20.0))));
        assert!(s.undo());
        assert!(!s.is_dirty() && !s.can_undo() && s.can_redo());
        let revision = s.revision;

        let cut = [Pt::new(10.0, -10.0), Pt::new(10.0, 10.0)];
        s.block_editing(true);
        assert_eq!(s.split_page(0, &cut), SplitSummary::default());
        s.block_editing(false);
        assert_eq!(s.split_page(0, &cut[..1]), SplitSummary::default());
        assert_eq!(s.split_page(0, &[Pt::new(-10.0, -10.0), Pt::new(-10.0, 10.0)]), SplitSummary::default());
        assert_eq!(s.split_page(0, &cut), SplitSummary { split: 0, unsupported: BTreeSet::from(["Angle", "Grouped markup (ungroup first)", "Length"]) });
        assert_eq!(s.revision, revision);
        assert!(!s.is_dirty() && !s.can_undo() && s.can_redo());
        for original in &originals {
            assert_eq!(s.measures().get(original.id), Some(original));
        }
        assert!(s.redo());
    }

    #[test]
    fn split_reports_highlight_bands_and_editable_legacy_drawings_without_changing_them() {
        let mut s = Session::default();
        let mut band = highlight(0, Some(0), "text");
        band.quads = vec![PdfBox { left: 1.0, bottom: 3.0, right: 5.0, top: 5.0 }];
        let stored = markup(0, Some(1), false);
        s.load(vec![band], vec![stored.clone()]);
        let drawing = markup(0, None, true);
        let uid = s.apply(Command::AddMarkup(drawing.clone()))[0];
        let revision = s.revision;
        let cut = [Pt::new(3.0, 0.0), Pt::new(3.0, 7.0)];
        assert_eq!(s.split_page(0, &cut), SplitSummary { split: 0, unsupported: BTreeSet::from(["Highlight", "Rectangle"]) });
        assert_eq!(s.highlights().len(), 1);
        assert_eq!(s.markup(uid).unwrap().markup, drawing);
        assert_eq!(s.revision, revision);
        assert!(s.undo(), "the last step is still adding the legacy drawing");
        assert!(!s.is_dirty() && !s.can_undo() && s.can_redo());
        assert_eq!(s.split_page(0, &cut).unsupported, BTreeSet::from(["Highlight"]), "a saved legacy drawing cannot be reshaped");
    }

    #[test]
    fn a_measurement_is_added_written_and_recorded() {
        let mut s = opened();
        s.load_measures(Vec::new());
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        assert!(!s.is_dirty());

        let drawn = measure(283.46);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        assert!(s.is_dirty());
        // 283.46 pt at 1:100 is 10 m.
        let length = s.measures().measured(id).unwrap().result.unwrap().length_m.unwrap();
        assert!((length - 10.0).abs() < 1e-3, "{length}");

        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 1);
        assert!(changes.measures.removed.is_empty());
        assert!(s.saved(&[], Vec::new(), Vec::new()));
        assert!(!s.is_dirty(), "the file holds it now");
    }

    fn erasure(page: usize, at: f32) -> Erasure {
        Erasure { page, region: vec![[at, at], [at + 10.0, at], [at + 10.0, at + 10.0]], layer: None }
    }

    #[test]
    fn an_erasure_undoes_until_it_is_saved_and_then_is_the_file_s() {
        let mut s = opened();
        s.apply(Command::Erase(erasure(0, 0.0)));
        assert!(s.is_dirty());
        assert!(s.undo());
        assert!(s.erasures().is_empty() && !s.is_dirty(), "undone, there's nothing to save");
        assert!(s.redo());
        assert_eq!(s.erasures(), [erasure(0, 0.0)]);

        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.erasures, [erasure(0, 0.0)]);
        // One more while the save runs, which the save doesn't carry.
        s.apply(Command::Erase(erasure(1, 50.0)));
        assert!(s.saved(&[], Vec::new(), Vec::new()));
        assert_eq!(s.erasures(), [erasure(1, 50.0)], "the one written is the file's now");
        assert!(s.undo(), "the one made during the save still undoes");
        assert!(s.erasures().is_empty());
        assert!(!s.undo(), "the one written can't be undone: the page no longer has it");
        assert!(!s.is_dirty());
    }

    #[test]
    fn changing_a_saved_measurement_writes_it_again_in_place() {
        let mut s = opened();
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        let drawn = measure(283.46);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        s.begin_save("me".into()).unwrap();
        s.saved(&[], Vec::new(), Vec::new());

        let mut moved = s.measures().get(id).unwrap().clone();
        moved.geometry = markup_model::Geometry::Line { a: markup_model::Pt::new(0.0, 0.0), b: markup_model::Pt::new(566.92, 0.0) };
        s.apply(Command::ChangeMeasure(Box::new(moved)));
        assert!(s.is_dirty());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 1, "written again");
        assert_eq!(changes.measures.removed.len(), 1, "in place of what was there");
        s.save_failed();

        s.undo();
        assert!(!s.is_dirty(), "back to what the file holds");
        let length = s.measures().measured(id).unwrap().result.unwrap().length_m.unwrap();
        assert!((length - 10.0).abs() < 1e-3, "and measured again: {length}");
    }

    #[test]
    fn removing_a_saved_measurement_takes_it_out_of_the_file() {
        let mut s = opened();
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        let drawn = measure(283.46);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        s.begin_save("me".into()).unwrap();
        s.saved(&[], Vec::new(), Vec::new());

        s.apply(Command::RemoveMeasure(id));
        assert!(s.measures().get(id).is_none() && s.is_dirty());
        let changes = s.begin_save("me".into()).unwrap();
        assert!(changes.measures.written.is_empty());
        assert_eq!(changes.measures.removed.len(), 1);
        assert!(s.saved(&[], Vec::new(), Vec::new()));
        assert!(!s.is_dirty());

        // Undoing after that adds it back, as new.
        s.undo();
        assert!(s.measures().get(id).is_some() && s.is_dirty());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 1);
        assert!(changes.measures.removed.is_empty(), "nothing left in the file to take out");
    }

    #[test]
    fn measurements_read_from_the_file_join_those_already_drawn() {
        let mut s = opened();
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        let mine = measure(100.0);
        let (mine_id, from_file) = (mine.id, measure(200.0));
        let file_id = from_file.id;
        s.apply(Command::AddMeasure(Box::new(mine)));
        s.load_measures(vec![from_file]);
        assert!(s.measures().get(mine_id).is_some() && s.measures().get(file_id).is_some());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.measures.written.len(), 1, "only mine is new");
        assert_eq!(changes.measures.written[0].id, mine_id);
    }

    #[test]
    fn recalibrating_measures_everything_again() {
        let mut s = opened();
        let (scales, id) = scales_at(100.0);
        s.load_scales(scales);
        let drawn = measure(283.46);
        let measure_id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        let mut scales = s.scales().clone();
        let mut scale = scales.scale(id).unwrap().clone();
        scale.metres_per_point_x *= 2.0;
        scale.metres_per_point_y *= 2.0;
        scales.set_scale(scale);
        s.apply(Command::SetScales(scales));
        let length = s.measures().measured(measure_id).unwrap().result.unwrap().length_m.unwrap();
        assert!((length - 20.0).abs() < 1e-3, "{length}");
        s.undo();
        let length = s.measures().measured(measure_id).unwrap().result.unwrap().length_m.unwrap();
        assert!((length - 10.0).abs() < 1e-3, "{length}");
    }

    #[test]
    fn undo_and_redo_a_mixed_run_as_one_placement() {
        use markup_model::{Geometry, Markup, MarkupKind, Pt};
        let mut s = opened();
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        let geometry = Geometry::CurvedPath {
            anchors: vec![Pt::new(0.0, 0.0), Pt::new(50.0, 0.0), Pt::new(100.0, 0.0)],
            controls: vec![None, Some(Pt::new(75.0, 80.0))],
        };
        let run = Markup::new(0, MarkupKind::Polylength, geometry.clone());
        let id = run.id;
        s.apply(Command::AddMeasure(Box::new(run)));
        let length = s.measures().measured(id).unwrap().result.unwrap().length_m.unwrap();
        assert!(s.undo());
        assert!(s.measures().get(id).is_none());
        assert!(s.redo());
        assert_eq!(s.measures().get(id).unwrap().geometry, geometry);
        assert_eq!(s.measures().measured(id).unwrap().result.unwrap().length_m, Some(length));
    }

    #[test]
    fn dragging_a_vertex_is_one_step_to_undo() {
        let mut s = opened();
        let (scales, _) = scales_at(100.0);
        s.load_scales(scales);
        let drawn = measure(100.0);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        // Dragged across the page, a frame at a time.
        for step in 1..=20 {
            let mut moved = s.measures().get(id).unwrap().clone();
            moved.geometry = markup_model::Geometry::Line {
                a: markup_model::Pt::new(0.0, 0.0),
                b: markup_model::Pt::new(100.0 + f64::from(step) * 10.0, 0.0),
            };
            s.apply_merged(Command::ChangeMeasure(Box::new(moved)));
        }
        assert_eq!(s.measures().get(id).unwrap().geometry, markup_model::Geometry::Line { a: markup_model::Pt::new(0.0, 0.0), b: markup_model::Pt::new(300.0, 0.0) });
        s.undo();
        assert_eq!(
            s.measures().get(id).unwrap().geometry,
            markup_model::Geometry::Line { a: markup_model::Pt::new(0.0, 0.0), b: markup_model::Pt::new(100.0, 0.0) },
            "the whole drag undoes at once"
        );
        s.undo();
        assert!(s.measures().get(id).is_none(), "and then the measurement itself");
    }

    /// Everything picked out, deleted together, comes back together.
    #[test]
    fn deleting_several_at_once_is_one_step_to_undo_and_redo() {
        let mut s = opened();
        let drawn = measure(100.0);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        let saved = s.highlights()[0].uid;
        s.apply(Command::Batch(vec![Command::RemoveMeasure(id), Command::Remove(uid), Command::Remove(saved)]));
        assert!(s.measures().get(id).is_none() && s.markup(uid).is_none() && s.highlight(saved).is_none());
        assert_eq!(s.pending_deletes().len(), 1, "the saved highlight is deleted from the file");

        assert!(s.undo());
        assert!(s.measures().get(id).is_some() && s.markup(uid).is_some() && s.highlight(saved).is_some(), "all three are back at once");
        assert!(s.pending_deletes().is_empty());
        assert!(s.redo());
        assert!(s.measures().get(id).is_none() && s.markup(uid).is_none() && s.highlight(saved).is_none(), "and gone again at once");

        // A batch that changes nothing is no step at all.
        let steps = s.undo.len();
        s.apply(Command::Batch(vec![Command::Remove(uid)]));
        assert_eq!(s.undo.len(), steps);
    }

    /// A markup drawn here moves, box and all; one the file holds stays put,
    /// since its own appearance in the file would still show it where it was.
    #[test]
    fn only_a_markup_drawn_here_moves() {
        let mut s = opened();
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        s.apply(Command::MoveMarkup { uid, by: [10.0, -2.0] });
        let moved = &s.markup(uid).unwrap().markup;
        assert_eq!(moved.points, vec![[11.0, -1.0], [15.0, 3.0]]);
        assert_eq!(moved.bounds, PdfBox { left: 11.0, bottom: -1.0, right: 15.0, top: 3.0 });
        s.undo();
        assert_eq!(s.markup(uid).unwrap().markup.points, vec![[1.0, 1.0], [5.0, 5.0]]);

        let saved = s.markups()[0].uid;
        assert!(s.markups()[0].markup.key.is_some());
        let steps = s.undo.len();
        s.apply(Command::MoveMarkup { uid: saved, by: [10.0, 0.0] });
        assert_eq!(s.undo.len(), steps, "a saved markup doesn't move");
        assert_eq!(s.markups()[0].markup.bounds.left, 1.0);
    }

    /// Several things dragged together, a frame at a time, undo in one go.
    #[test]
    fn moving_several_things_at_once_is_one_step_to_undo() {
        let mut s = opened();
        let drawn = measure(100.0);
        let id = drawn.id;
        s.apply(Command::AddMeasure(Box::new(drawn)));
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        for _ in 0..10 {
            let mut moved = s.measures().get(id).unwrap().clone();
            moved.geometry = moved.geometry.moved_by(markup_model::Pt::new(1.0, 0.0));
            s.apply_merged(Command::Batch(vec![Command::ChangeMeasure(Box::new(moved)), Command::MoveMarkup { uid, by: [1.0, 0.0] }]));
        }
        s.end_merge();
        assert_eq!(s.markup(uid).unwrap().markup.points[0], [11.0, 1.0]);
        assert_eq!(s.measures().get(id).unwrap().geometry.bounds().unwrap().min.x, 10.0);

        s.undo();
        assert_eq!(s.markup(uid).unwrap().markup.points[0], [1.0, 1.0], "the whole drag undoes at once");
        assert_eq!(s.measures().get(id).unwrap().geometry.bounds().unwrap().min.x, 0.0);
        assert!(s.markup(uid).is_some() && s.measures().get(id).is_some(), "leaving both where they were drawn");
    }

    #[test]
    fn history_is_capped() {
        let mut s = Session::default();
        for _ in 0..HISTORY + 10 {
            s.apply(Command::AddMarkup(markup(0, None, true)));
        }
        let mut undone = 0;
        while s.undo() {
            undone += 1;
        }
        assert_eq!(undone, HISTORY);
        assert_eq!(s.markups().len(), 10);
        assert_eq!(s.removed.len(), HISTORY, "removed items kept only while a step can bring them back");
    }

    #[test]
    fn removed_items_no_step_can_reach_are_forgotten() {
        let mut s = Session::default();
        let uid = s.apply(Command::AddMarkup(markup(0, None, true)))[0];
        s.undo();
        assert!(s.removed.contains_key(&uid));
        s.apply(Command::AddMarkup(markup(0, None, true)));
        assert!(!s.removed.contains_key(&uid), "redo was cleared, so it can't come back");
    }
}

/// How long the session's work takes on a heavily marked-up document, so a
/// change to it can be checked for speed:
/// `cargo test --release --lib session::timing -- --ignored --nocapture`.
#[cfg(test)]
mod timing {
    use std::time::Instant;

    use super::*;
    use crate::domain::{MarkupKind, PdfBox};

    const PAGES: usize = 500;
    const PER_PAGE: usize = 40;

    fn page(p: usize) -> (Vec<Highlight>, Vec<Markup>) {
        let highlights = (0..PER_PAGE)
            .map(|i| Highlight {
                key: Some(AnnotKey { page: p, index: i * 2 }),
                page: p,
                quads: vec![PdfBox { left: 72.0, bottom: i as f32 * 14.0, right: 400.0, top: i as f32 * 14.0 + 12.0 }],
                color: [1.0, 0.93, 0.25],
                comment: format!("note {i}"),
                author: "someone".into(),
                snippet: "some quoted words from the page".into(),
            })
            .collect();
        let markups = (0..PER_PAGE)
            .map(|i| Markup {
                key: Some(AnnotKey { page: p, index: i * 2 + 1 }),
                page: p,
                kind: MarkupKind::Rectangle,
                points: Vec::new(),
                bounds: PdfBox { left: 1.0, bottom: 1.0, right: 5.0, top: 5.0 },
                color: [1.0, 0.0, 0.0],
                width: 1.0,
                style: Default::default(),
                name: String::new(),
                comment: String::new(),
                author: String::new(),
            })
            .collect();
        (highlights, markups)
    }

    #[test]
    #[ignore]
    fn timing() {
        let pages: Vec<_> = (0..PAGES).map(page).collect();
        let mut s = Session::default();
        let started = Instant::now();
        // Pages arrive one at a time, out of order, as they're viewed and scanned.
        for (highlights, markups) in pages.iter().rev().cloned() {
            s.load(highlights, markups);
        }
        let load = started.elapsed();
        let total = PAGES * PER_PAGE * 2;

        let started = Instant::now();
        let target = s.highlights()[total / 4].uid;
        for i in 0..100 {
            let mut hl = s.highlights()[0].hl.clone();
            hl.key = None;
            hl.page = i % PAGES;
            s.apply(Command::AddHighlights(vec![hl]));
            s.apply(Command::EditNote { uid: target, comment: format!("edit {i}"), color: [0.0; 3] });
        }
        let per_command = started.elapsed() / 200;

        let started = Instant::now();
        for _ in 0..50 {
            s.undo();
        }
        let per_undo = started.elapsed() / 50;

        let started = Instant::now();
        let changes = s.begin_save("me".into()).unwrap();
        let begin = started.elapsed();
        // What the worker reads back for the pages changed.
        let pages_changed: Vec<usize> = changes.pages().into_iter().collect();
        let (mut highlights, mut markups) = (Vec::new(), Vec::new());
        for &p in &pages_changed {
            let (h, m) = page(p);
            let added = changes.adds.iter().filter(|a| a.page == p).count();
            let edited = changes.edits.iter().filter(|e| e.key.page == p);
            let mut h = h;
            for edit in edited {
                if let Some(x) = h.iter_mut().find(|x| x.key == Some(edit.key)) {
                    x.comment.clone_from(&edit.comment);
                    x.author.clone_from(&edit.author);
                }
            }
            for j in 0..added {
                let mut extra = h[0].clone();
                extra.key = Some(AnnotKey { page: p, index: PER_PAGE * 2 + j });
                h.push(extra);
            }
            highlights.extend(h);
            markups.extend(m);
        }
        let started = Instant::now();
        let matched = s.saved(&pages_changed, highlights, markups);
        let saved = started.elapsed();
        assert!(matched);
        println!(
            "{total} annotations over {PAGES} pages: load {load:?}; per command {per_command:?}; per undo {per_undo:?}; begin save {begin:?}; save read back ({} pages) {saved:?}",
            pages_changed.len()
        );
    }
}
