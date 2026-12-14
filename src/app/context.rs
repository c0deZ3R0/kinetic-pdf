//! What a right-click offers, and what it does.
//!
//! A right-click is answered by whatever it landed on, not by the page: the
//! target says what can be done to it, and the menu is those things. A target
//! with nothing to offer -- the bare sheet, for now -- shows no menu at all
//! rather than an empty one.
//!
//! Group actions depend on the current selection; image actions depend on
//! the hit clip. Both are revalidated on use. Counts can be selected as a
//! whole or resumed. Supported vectors can become count-tool drafts.
//!
//! PATH: src/app/context.rs
//! CONSUMED BY: app page and sheet context menus.

use markup_model::Restack;

use super::tools::{ToolKey, ToolSettings};
use super::*;

/// What a right-click landed on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// A measurement: a length, an area, a count and the rest.
    Measurement(MarkupId),
    /// Something drawn rather than measured: a pen stroke, a box, an arrow.
    Drawing(u64),
    /// One of several things picked out with the Select tool, which stands
    /// for all of them: what is done to it is done to everything picked out.
    Picked,
    /// The sheet itself, with nothing on it under the pointer.
    Page,
    /// A whole sheet, right-clicked in the sheet view. What the menu offers
    /// is about the sheets picked out, of which this is one; `at` is where a
    /// paste or a blank would go, and `can_paste` whether anything is waiting
    /// to be pasted, since an entry that can do nothing is worse than none.
    Sheet { at: usize, can_paste: bool },
}

/// What a menu entry does when it is chosen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// Keep it as a tool in the creator.
    AddToTools(Target),
    /// Snapshot one shape or a selected group as a count symbol.
    CreateCountTool(Target),
    SelectAllCountItems(MarkupId),
    ContinueCount(MarkupId),
    /// Draw the next one the way this one is drawn.
    MakeItTheTool(MarkupId),
    Delete(Target),
    Group,
    Ungroup,
    DrawingFrames(MarkupId),
    AdjustImage(MarkupId),
    SwapImage(MarkupId),
    CropImage(MarkupId),
    /// Forward or back within its layer; see `layers.rs`.
    Stack(Target, markup_model::Restack),
    /// To a layer, or to one made for it; see `layers.rs`.
    MoveTo(Target, Option<markup_model::LayerId>),
    /// Something done to the sheets picked out in the sheet view; see
    /// `arrange.rs`, which is where it is acted on.
    Sheet(SheetAction),
}

/// One entry of the menu.
pub(super) struct Item {
    pub label: &'static str,
    pub action: Action,
    /// Drawn under a rule, to hold it apart from what is above.
    pub apart: bool,
}

impl Target {
    /// Includes actions that depend on the live markup and edit state.
    pub(super) fn items_for(self, app: &App) -> Vec<Item> {
        let mut items = self.items();
        if let Self::Measurement(id) = self {
            if let Some(doc) = &app.doc {
                if let Some(m) = doc.session.measures().get(id).filter(|m| doc.session.can_edit() && m.group_id.is_none() && doc.session.layers().is_editable(m)) {
                    let label = if markup_model::frames::source(m).is_some() { Some("Detach drawing view…") }
                        else if markup_model::frames::names(m).next().is_some() { Some("Rename drawing frame…") }
                        else if m.kind == markup_model::MarkupKind::Box { Some("Define or place drawing frame…") }
                        else { None };
                    if let Some(label) = label { items.insert(0, Item { label, action: Action::DrawingFrames(id), apart: false }); }
                }
            }
            if app.image_ui_ready() && app.can_replace_image(id) {
                items.insert(0, Item { label: "Adjust image and mask…", action: Action::AdjustImage(id), apart: false });
                items.insert(1, Item { label: "Swap image…", action: Action::SwapImage(id), apart: false });
                if app.can_crop(id) {
                    items.insert(1, Item { label: "Crop image", action: Action::CropImage(id), apart: false });
                }
            }
        }
        items
    }

    /// What this one offers. An empty list means no menu: right-clicking bare
    /// paper should do nothing rather than open something with nothing in it.
    pub fn items(self) -> Vec<Item> {
        match self {
            Target::Measurement(id) => vec![
                Item { label: "Add to tools…", action: Action::AddToTools(self), apart: false },
                Item { label: "Draw the next one like this", action: Action::MakeItTheTool(id), apart: false },
                Item { label: "Bring to front", action: Action::Stack(self, Restack::ToFront), apart: true },
                Item { label: "Bring forward", action: Action::Stack(self, Restack::Forward), apart: false },
                Item { label: "Send backward", action: Action::Stack(self, Restack::Backward), apart: false },
                Item { label: "Send to back", action: Action::Stack(self, Restack::ToBack), apart: false },
                Item { label: "Delete", action: Action::Delete(self), apart: true },
            ],
            Target::Drawing(_) => vec![
                Item { label: "Add to tools…", action: Action::AddToTools(self), apart: false },
                Item { label: "Delete", action: Action::Delete(self), apart: true },
            ],
            // Keeping several as one tool, or drawing the next like several,
            // has no one answer, so only what can be done to all of them.
            Target::Picked => vec![
                Item { label: "Bring to front", action: Action::Stack(self, Restack::ToFront), apart: false },
                Item { label: "Bring forward", action: Action::Stack(self, Restack::Forward), apart: false },
                Item { label: "Send backward", action: Action::Stack(self, Restack::Backward), apart: false },
                Item { label: "Send to back", action: Action::Stack(self, Restack::ToBack), apart: false },
                Item { label: "Delete everything picked out", action: Action::Delete(self), apart: true },
            ],
            Target::Page => Vec::new(),
            Target::Sheet { at, can_paste } => {
                let mut items = vec![
                    Item { label: "Cut", action: Action::Sheet(SheetAction::Cut), apart: false },
                    Item { label: "Copy", action: Action::Sheet(SheetAction::Copy), apart: false },
                ];
                if can_paste {
                    items.push(Item { label: "Paste after this sheet", action: Action::Sheet(SheetAction::Paste(Some(at + 1))), apart: false });
                }
                items.push(Item { label: "Duplicate", action: Action::Sheet(SheetAction::Duplicate), apart: false });
                items.push(Item { label: "Extract to new PDF…", action: Action::Sheet(SheetAction::Extract), apart: true });
                items.push(Item { label: "Rotate 90° clockwise", action: Action::Sheet(SheetAction::Rotate(1)), apart: true });
                items.push(Item { label: "Rotate 90° anticlockwise", action: Action::Sheet(SheetAction::Rotate(-1)), apart: false });
                items.push(Item { label: "Insert a blank sheet after", action: Action::Sheet(SheetAction::InsertBlank(at)), apart: true });
                items.push(Item { label: "Delete", action: Action::Sheet(SheetAction::Delete), apart: true });
                items
            }
        }
    }
}

/// Legacy annotations do not support the same edits after reopening a PDF.
/// Never silently group just the modern subset of a mixed selection.
fn group_edit(session: &Session, rows: &[RowId], action: Action) -> Option<Command> {
    let ids: Vec<_> = rows.iter().map(|row| match row { RowId::Measure(id) => Some(*id), _ => None }).collect::<Option<_>>()?;
    match action {
        Action::Group => session.group_command(&ids),
        Action::Ungroup => session.ungroup_command(&ids),
        _ => None,
    }
}

pub(super) fn picked_group_item(session: &Session, rows: &[RowId]) -> Option<Item> {
    [("Group", Action::Group), ("Ungroup", Action::Ungroup)].into_iter().find_map(|(label, action)| {
        group_edit(session, rows, action).map(|_| Item { label, action, apart: false })
    })
}

impl App {
    /// Does what was chosen from a right-click. Kept apart from drawing the
    /// pages, which borrows the document.
    pub(super) fn act_on_context(&mut self, action: Action) {
        match action {
            Action::DrawingFrames(id) => {
                self.pick(&[RowId::Measure(id)]);
                self.open_drawing_frames();
            }
            Action::AdjustImage(id) => self.adjust_image(id),
            Action::SwapImage(id) => self.pick_image_file(Some(id)),
            Action::CropImage(id) => {
                if self.can_crop(id) { self.start_crop(id); }
            }
            Action::Group | Action::Ungroup => {
                if self.lifecycle.is_structural_save() { return; }
                let rows = self.picked_rows();
                if let Some(doc) = self.doc.as_mut() {
                    if let Some(command) = group_edit(&doc.session, &rows, action) {
                        doc.session.apply(command);
                        if action == Action::Ungroup { self.pick(&rows[..1]); }
                    }
                }
            }
            Action::AddToTools(target) => self.add_to_tools(target),
            Action::CreateCountTool(target) => self.create_count_tool_from(target),
            Action::SelectAllCountItems(id) => self.select_all_count_items(id),
            Action::ContinueCount(id) => {
                if self.lifecycle.is_structural_save() || !self.doc.as_ref().is_some_and(|doc| picked::editable_count_len(&doc.session, id) > 0) { return; }
                // add_count_mark appends to the active count on this page. Do
                // not copy its style into the defaults for subsequent counts.
                self.set_measure_tool(Some(scale::MeasureTool::Count));
                self.pick(&[RowId::Measure(id)]);
                self.popup = None;
                self.toast("Click to add items to this count. Esc finishes it.".into());
            }
            Action::MakeItTheTool(id) => {
                let taken = self.doc.as_ref().and_then(|d| d.session.measures().get(id)).and_then(|m| {
                    let key = ToolKey::of_markup(m)?;
                    Some((key, ToolSettings::of_markup(m)))
                });
                match taken {
                    Some((key, settings)) => {
                        self.tools.set(key, settings);
                        self.toast("The next one is drawn like this one".to_owned());
                    }
                    None => self.toast("Nothing here draws that kind of measurement".to_owned()),
                }
            }
            Action::Delete(Target::Measurement(id)) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.session.apply(crate::session::Command::RemoveMeasure(id));
                }
                if self.active_measure == Some(id) {
                    self.active_measure = None;
                    self.active_vertex = None;
                }
            }
            Action::Delete(Target::Drawing(uid)) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.session.apply(crate::session::Command::Remove(uid));
                }
                if self.active == Some(uid) {
                    self.active = None;
                }
            }
            Action::Delete(Target::Picked) => self.delete_picked(),
            Action::Stack(target, how) => self.restack_target(target, how),
            Action::MoveTo(target, layer) => self.move_target_to_layer(target, layer),
            Action::Delete(Target::Page | Target::Sheet { .. }) => {}
            Action::Sheet(action) => self.act_on_sheets(action),
        }
    }

    /// Starts a new saved tool from what was right-clicked.
    fn add_to_tools(&mut self, target: Target) {
        let from = match target {
            Target::Measurement(id) => {
                self.active_measure = Some(id);
                self.doc
                    .as_ref()
                    .and_then(|d| d.session.measures().get(id))
                    .and_then(|m| Some((ToolKey::of_markup(m)?, ToolSettings::of_markup(m),
                        if m.meta.name.is_empty() { m.meta.label.clone() } else { m.meta.name.clone() })))
            }
            Target::Drawing(uid) => {
                self.active = Some(uid);
                self.doc.as_ref().and_then(|d| d.session.markup(uid)).map(|entry| {
                    let m = &entry.markup;
                    let name = if m.name.is_empty() { m.kind.label().to_owned() } else { m.name.clone() };
                    (ToolKey::Draw(m.kind), ToolSettings::of_drawing(m), name)
                })
            }
            Target::Picked | Target::Page | Target::Sheet { .. } => return,
        };
        if let Some((key, settings, name)) = from {
            self.open_tool_creator_from(key, settings, name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheet_offers_extraction_with_or_without_a_clipboard() {
        for can_paste in [false, true] {
            let items = Target::Sheet { at: 2, can_paste }.items();
            assert!(items.iter().any(|item| item.label == "Extract to new PDF…" && item.action == Action::Sheet(SheetAction::Extract)));
        }
    }

    /// Bare paper offers nothing, so no menu opens on it.
    #[test]
    fn the_page_itself_offers_nothing() {
        assert!(Target::Page.items().is_empty());
    }

    /// Everything that can be drawn on can be kept as a tool.
    #[test]
    fn anything_drawn_can_be_added_to_the_tools() {
        for target in [Target::Measurement(MarkupId::new()), Target::Drawing(1)] {
            let items = target.items();
            assert!(!items.is_empty());
            assert!(
                items.iter().any(|i| matches!(i.action, Action::AddToTools(_))),
                "nothing here keeps it as a tool",
            );
            assert!(items.iter().any(|i| matches!(i.action, Action::Delete(_))));
        }
    }

    /// Several picked out offer only what can be done to them all: order them,
    /// or delete them.
    #[test]
    fn several_picked_out_can_be_deleted_together() {
        let items = Target::Picked.items();
        assert!(items.iter().all(|i| matches!(i.action, Action::Delete(Target::Picked) | Action::Stack(Target::Picked, _))));
        assert!(matches!(items.last().unwrap().action, Action::Delete(Target::Picked)));
    }

    /// Only a measurement can set what the next measurement looks like.
    #[test]
    fn only_a_measurement_sets_what_the_next_one_looks_like() {
        let measured = Target::Measurement(MarkupId::new()).items();
        assert!(measured.iter().any(|i| matches!(i.action, Action::MakeItTheTool(_))));
        let drawn = Target::Drawing(1).items();
        assert!(!drawn.iter().any(|i| matches!(i.action, Action::MakeItTheTool(_))));
    }
}
