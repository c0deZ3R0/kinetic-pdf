//! Changing layers, as the commands a panel or a menu hands the session.
//!
//! Each function works out from the session what one request comes to and
//! gives it back as a single `Command`, so it undoes as one step however
//! many markups it touched -- including any of a layer's markups on that page
//! renumbered when their stacking places run out of room. Other pages, and
//! markups that can't be written again, are left alone. Nothing here changes
//! the session itself.
//!
//! PATH: src/layering.rs
//! CONSUMED BY: the Layers panel, context menus and control markup edits

use std::collections::{BTreeMap, HashMap};

use markup_model::{placed_in_front, restacked, LayerId, LayerStack, MarkupId, Restack};

use crate::domain::MeasureMarkup;
use crate::session::{Command, Session};

/// Resolve a drawing's layer, including any preset path or colour changes.
/// Callers can use a cloned stack to include these changes in undo history.
pub fn target_for_new(layers: &mut LayerStack, active: LayerId, preset: &str, colour: Option<[f32; 3]>) -> LayerId {
    let wanted = if preset.trim().is_empty() { active } else { layers.named_path(preset) };
    if let (Some(colour), Some(layer), false) = (colour, layers.get(wanted), preset.trim().is_empty()) {
        if layer.colour.is_none() {
            layers.set_colour(wanted, Some(colour));
        }
    }
    let usable = |id: LayerId| layers.is_visible(id) && !layers.is_locked(id);
    if usable(wanted) { return wanted; }
    layers.back_to_front().iter().rev().copied().find(|&id| usable(id)).unwrap_or(wanted)
}

/// The layers changed by `change`, as a command. `None` if it changed nothing.
pub fn edit(session: &Session, change: impl FnOnce(&mut LayerStack)) -> Option<Command> {
    let mut layers = session.layers().clone();
    change(&mut layers);
    (&layers != session.layers()).then_some(Command::SetLayers(layers))
}

/// A new layer on top, called `name` or near it, and its ID.
pub fn add(session: &Session, name: &str) -> (Command, LayerId) {
    let mut layers = session.layers().clone();
    let id = layers.add(name);
    (Command::SetLayers(layers), id)
}

/// A new layer at the front of `parent`, or of the top level, and its ID.
pub fn add_in(session: &Session, parent: Option<LayerId>, name: &str) -> (Command, LayerId) {
    let mut layers = session.layers().clone();
    let id = layers.add_in(parent, name);
    (Command::SetLayers(layers), id)
}

/// Takes layer `id` out, and refiles what was on it -- keeping its order --
/// in front on the layer it was inside, or the default layer. What was inside
/// it stays where it was, in what it was inside. `None` for the default
/// layer, which stays.
pub fn remove(session: &Session, id: LayerId) -> Option<Command> {
    let mut layers = session.layers().clone();
    let parent = layers.parent_of(id).unwrap_or(LayerId::DEFAULT);
    layers.remove(id)?;
    let mut refiled = vec![Command::SetLayers(layers)];
    let ids: Vec<MarkupId> = session.measures().on_layer(id).map(|m| m.id).collect();
    refiled.extend(refile(session, &ids, parent));
    if session.pins().iter().any(|pin| pin.layer == id) {
        let mut pins = session.pins().to_vec();
        for pin in &mut pins {
            if pin.layer == id { pin.layer = parent; }
        }
        refiled.push(Command::SetPins(pins));
    }
    Some(Command::Batch(refiled))
}

/// Moves markups to layer `to`, in front of what's there, keeping their order
/// among themselves. `None` if all are on it already.
pub fn move_to_layer(session: &Session, ids: &[MarkupId], to: LayerId) -> Option<Command> {
    let moved: Vec<MarkupId> = ids.iter().copied().filter(|&id| session.measures().get(id).is_some_and(|m| m.layer != to)).collect();
    let commands = refile(session, &moved, to);
    (!commands.is_empty()).then_some(Command::Batch(commands))
}

fn refile(session: &Session, ids: &[MarkupId], to: LayerId) -> Vec<Command> {
    layer_moves(session, ids, to).into_iter().map(|m| Command::ChangeMeasure(Box::new(m))).collect()
}

/// The markups `ids` moved to layer `to`, each in front of what is there on
/// its own page, keeping their order among themselves; with any of `to`'s
/// markups on those pages renumbered to make room. Every changed markup, as
/// it is to be.
pub fn layer_moves(session: &Session, ids: &[MarkupId], to: LayerId) -> Vec<MeasureMarkup> {
    let mut moving: Vec<&MeasureMarkup> = ids.iter().filter_map(|&id| session.measures().get(id)).collect();
    session.layers().sort_back_to_front(&mut moving);
    let mut by_page: BTreeMap<u32, Vec<&MeasureMarkup>> = BTreeMap::new();
    for m in moving {
        by_page.entry(m.page).or_default().push(m);
    }
    let mut out = Vec::new();
    for (page, moving) in by_page {
        let mates: Vec<&MeasureMarkup> = session.measures().on_layer(to).filter(|m| m.page == page && !ids.contains(&m.id)).collect();
        let new: Vec<(MarkupId, markup_model::ZOrder)> = moving.iter().map(|m| (m.id, m.extras.z)).collect();
        let places: HashMap<MarkupId, markup_model::ZOrder> =
            placed_in_front(&mates, &new, |m| session.pinned_in_place(m)).unwrap_or_default().into_iter().collect();
        for m in mates.into_iter().filter(|m| places.contains_key(&m.id)) {
            let mut renumbered = m.clone();
            renumbered.extras.z = places[&m.id];
            out.push(renumbered);
        }
        for m in moving {
            let mut moved = m.clone();
            moved.layer = to;
            if let Some(&z) = places.get(&m.id) {
                moved.extras.z = z;
            }
            out.push(moved);
        }
    }
    out
}

/// Moves markups forward or back within their layers, on their own pages.
/// Several picked together keep their order among themselves. `None` if
/// nothing would move.
pub fn restack(session: &Session, ids: &[MarkupId], how: Restack) -> Option<Command> {
    let mut groups: BTreeMap<(LayerId, u32), Vec<MarkupId>> = BTreeMap::new();
    for &id in ids {
        if let Some(m) = session.measures().get(id) {
            groups.entry((m.layer, m.page)).or_default().push(id);
        }
    }
    let mut commands = Vec::new();
    for ((layer, page), picked) in groups {
        let mates: Vec<&MeasureMarkup> = session.measures().on_layer(layer).filter(|m| m.page == page).collect();
        let Some(changes) = restacked(&mates, &picked, how, |m| session.pinned_in_place(m)) else { continue };
        for (id, z) in changes {
            if let Some(m) = session.measures().get(id) {
                let mut m = m.clone();
                m.extras.z = z;
                commands.push(Command::ChangeMeasure(Box::new(m)));
            }
        }
    }
    (!commands.is_empty()).then_some(Command::Batch(commands))
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::{Geometry, MarkupKind, Pt, ZOrder};

    fn drawn(session: &mut Session, layer: LayerId) -> MarkupId {
        let mut m = MeasureMarkup::new(0, MarkupKind::Length, Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(1.0, 0.0) });
        m.layer = layer;
        let id = m.id;
        session.apply(Command::AddMeasure(Box::new(m)));
        id
    }

    fn stacked(session: &Session) -> Vec<MarkupId> {
        session.measures().stacked(0, session.layers()).into_iter().map(|m| m.id).collect()
    }

    #[test]
    fn a_new_markup_goes_in_front_of_its_layer() {
        let mut s = Session::default();
        let ids: Vec<MarkupId> = (0..3).map(|_| drawn(&mut s, LayerId::DEFAULT)).collect();
        assert_eq!(stacked(&s), ids);
    }

    #[test]
    fn restacking_one_or_several_keeps_their_order_and_undoes_as_one_step() {
        let mut s = Session::default();
        let [a, b, c, d] = [(); 4].map(|_| drawn(&mut s, LayerId::DEFAULT));
        s.apply(restack(&s, &[a], Restack::ToFront).unwrap());
        assert_eq!(stacked(&s), [b, c, d, a]);
        s.apply(restack(&s, &[b, c], Restack::ToFront).unwrap());
        assert_eq!(stacked(&s), [d, a, b, c], "picked together, they keep their order");
        assert!(restack(&s, &[a, d], Restack::ToBack).is_none(), "already at the back, in order");
        s.apply(restack(&s, &[b], Restack::Backward).unwrap());
        assert_eq!(stacked(&s), [d, b, a, c]);
        s.apply(restack(&s, &[b], Restack::Forward).unwrap());
        assert_eq!(stacked(&s), [d, a, b, c]);
        assert!(restack(&s, &[c], Restack::ToFront).is_none(), "already in front");
        assert!(s.undo());
        assert_eq!(stacked(&s), [d, b, a, c], "one step back, however many it moved");
    }

    fn at(page: u32, layer: LayerId, z: i64) -> MeasureMarkup {
        let mut m = MeasureMarkup::new(page, MarkupKind::Length, Geometry::Line { a: Pt::new(0.0, 0.0), b: Pt::new(1.0, 0.0) });
        m.layer = layer;
        m.extras.z = ZOrder(z);
        m
    }

    fn z(session: &Session, id: MarkupId) -> i64 {
        session.measures().get(id).unwrap().extras.z.0
    }

    /// Whether page `page`'s markups of each layer hold distinct places.
    fn no_ties(session: &Session, page: u32) -> bool {
        let mut seen = std::collections::HashSet::new();
        session.measures().iter().map(|(m, _)| m).filter(|m| m.page == page).all(|m| seen.insert((m.layer, m.extras.z)))
    }

    #[test]
    fn drawing_in_front_of_a_full_layer_renumbers_that_page_in_one_undo_step() {
        let mut s = Session::default();
        let (a, b) = (at(0, LayerId::DEFAULT, i64::MAX - 1), at(0, LayerId::DEFAULT, i64::MAX));
        let other = at(1, LayerId::DEFAULT, i64::MAX);
        s.load_measures(vec![a.clone(), b.clone(), other.clone()]);
        let n = drawn(&mut s, LayerId::DEFAULT);
        assert_eq!(stacked(&s), [a.id, b.id, n]);
        assert!(z(&s, b.id) < i64::MAX && no_ties(&s, 0), "renumbered");
        assert_eq!(z(&s, other.id), i64::MAX, "another page is left alone");
        assert!(s.undo());
        assert_eq!((z(&s, a.id), z(&s, b.id)), (i64::MAX - 1, i64::MAX), "one step back restores them");
        assert!(s.measures().get(n).is_none());
        assert!(!s.is_dirty(), "back to the file as it was");
        assert!(s.redo());
        assert_eq!(stacked(&s), [a.id, b.id, n]);
    }

    #[test]
    fn a_markup_that_cannot_be_written_again_keeps_its_place_through_a_renumbering() {
        let mut s = Session::default();
        let mut pinned = at(0, LayerId::DEFAULT, 10);
        pinned.extras.missing_pdf_name = true;
        let (x, y) = (at(0, LayerId::DEFAULT, 11), at(0, LayerId::DEFAULT, 12));
        s.load_measures(vec![pinned.clone(), x.clone(), y.clone()]);
        s.apply(restack(&s, &[y.id], Restack::Backward).unwrap());
        assert_eq!(stacked(&s), [pinned.id, y.id, x.id]);
        assert_eq!(z(&s, pinned.id), 10, "not rewritten");
        assert!(s.changes("me".into()).measures.written.iter().all(|m| m.id != pinned.id));
        assert!(s.undo());
        assert_eq!((z(&s, x.id), z(&s, y.id)), (11, 12));
    }

    #[test]
    fn repeated_moves_into_one_gap_keep_the_order_and_every_step_undoes() {
        let mut s = Session::default();
        let [a, b, c] = [(); 3].map(|_| drawn(&mut s, LayerId::DEFAULT));
        let elsewhere = at(1, LayerId::DEFAULT, 77);
        s.apply(Command::ChangeMeasure(Box::new(elsewhere.clone())));
        let start: Vec<i64> = [a, b, c].map(|id| z(&s, id)).to_vec();
        // Moving the front one back a place halves the gap behind it each
        // time, so it runs out and renumbers, again and again.
        let mut expected = vec![a, b, c];
        let mut renumbered = 0;
        for _ in 0..60 {
            let front = *expected.last().unwrap();
            let before: Vec<i64> = expected.iter().map(|&id| z(&s, id)).collect();
            s.apply(restack(&s, &[front], Restack::Backward).unwrap());
            let n = expected.len();
            expected.swap(n - 1, n - 2);
            assert_eq!(stacked(&s)[..3], expected[..], "order holds");
            assert!(no_ties(&s, 0));
            let after: Vec<i64> = [a, b, c].map(|id| z(&s, id)).to_vec();
            let mut was = before.clone();
            was.sort_unstable();
            renumbered += usize::from(after.iter().filter(|z| !was.contains(z)).count() > 1);
            assert_eq!(z(&s, elsewhere.id), 77, "another page is left alone");
        }
        assert!(renumbered > 0, "the gap ran out at least once");
        for _ in 0..60 {
            assert!(s.undo());
        }
        assert_eq!([a, b, c].map(|id| z(&s, id)).to_vec(), start, "each step undid whole");
        assert_eq!(stacked(&s)[..3], [a, b, c]);
    }

    #[test]
    fn moving_several_to_a_full_layer_renumbers_there_in_one_step() {
        let mut s = Session::default();
        let (cmd, notes) = add(&s, "Notes");
        s.apply(cmd);
        let full = at(0, notes, i64::MAX);
        let other_page = at(1, notes, i64::MAX);
        s.load_measures(vec![full.clone(), other_page.clone()]);
        let [a, b] = [(); 2].map(|_| drawn(&mut s, LayerId::DEFAULT));
        s.apply(move_to_layer(&s, &[b, a], notes).unwrap());
        assert_eq!(stacked(&s), [full.id, a, b], "in front, keeping their order");
        assert!(z(&s, full.id) < i64::MAX && no_ties(&s, 0));
        assert_eq!(z(&s, other_page.id), i64::MAX);
        assert!(s.undo());
        assert_eq!(z(&s, full.id), i64::MAX);
        assert_eq!(stacked(&s), [a, b, full.id], "back on the default layer");
    }

    #[test]
    fn moving_to_a_layer_puts_markups_in_front_there_and_layers_set_the_order() {
        let mut s = Session::default();
        let (cmd, notes) = add(&s, "Notes");
        s.apply(cmd);
        let (a, b) = (drawn(&mut s, LayerId::DEFAULT), drawn(&mut s, LayerId::DEFAULT));
        let n = drawn(&mut s, notes);
        assert_eq!(stacked(&s), [a, b, n], "the layer above draws above");
        s.apply(move_to_layer(&s, &[a], notes).unwrap());
        assert_eq!(stacked(&s), [b, n, a]);
        assert!(move_to_layer(&s, &[a, n], notes).is_none());
        s.apply(edit(&s, |l| {
            l.move_to(notes, 0);
        })
        .unwrap());
        assert_eq!(stacked(&s), [n, a, b]);
    }

    #[test]
    fn taking_a_layer_out_refiles_its_markups_and_undoes_together() {
        let mut s = Session::default();
        let (cmd, notes) = add(&s, "Notes");
        s.apply(cmd);
        let (a, n1, n2) = (drawn(&mut s, LayerId::DEFAULT), drawn(&mut s, notes), drawn(&mut s, notes));
        assert!(remove(&s, LayerId::DEFAULT).is_none());
        s.apply(remove(&s, notes).unwrap());
        assert_eq!(stacked(&s), [a, n1, n2], "in front on the default layer, in their order");
        assert!(s.layers().get(notes).is_none());
        assert!(s.undo());
        assert!(s.layers().get(notes).is_some() && s.measures().get(n1).unwrap().layer == notes);
    }

    #[test]
    fn a_layer_inside_another_is_taken_out_into_it_and_dropping_reorders_and_nests() {
        let mut s = Session::default();
        let (command, outer) = add(&s, "Outer");
        s.apply(command);
        let (command, inner) = add_in(&s, Some(outer), "Inner");
        s.apply(command);
        let (o, i) = (drawn(&mut s, outer), drawn(&mut s, inner));
        assert_eq!(stacked(&s), [o, i], "a folder draws under what is inside it");
        s.apply(remove(&s, inner).unwrap());
        assert_eq!(s.measures().get(i).unwrap().layer, outer, "into the folder it was in");
        assert!(s.undo());
        assert_eq!(s.layers().parent_of(inner), Some(outer));
        s.apply(edit(&s, |l| {
            l.place(inner, markup_model::Place::Above(LayerId::DEFAULT));
        })
        .unwrap());
        assert_eq!(s.layers().parent_of(inner), None);
        assert_eq!(s.layers().path(s.layers().by_path("Outer").unwrap()), "Outer");
    }

    #[test]
    fn hidden_and_locked_layers_are_not_drawn_on() {
        let mut s = Session::default();
        let (cmd, notes) = add(&s, "Notes");
        s.apply(cmd);
        s.set_active_layer(notes);
        assert_eq!(s.layer_for_new("", None), notes);
        s.apply(edit(&s, |l| {
            l.set_locked(notes, true);
        })
        .unwrap());
        assert_eq!(s.layer_for_new("", None), LayerId::DEFAULT, "a locked layer takes nothing new");
        assert_eq!(s.layer_for_new("Structure", Some([0.1, 0.2, 0.3])), s.layers().by_path("Structure").unwrap(), "a preset's layer is made");
        assert_eq!(s.layers().get(s.layers().by_path("Structure").unwrap()).unwrap().colour, Some([0.1, 0.2, 0.3]), "and given the tool's colour");
        s.layer_for_new("Structure", Some([0.9, 0.9, 0.9]));
        assert_eq!(s.layers().get(s.layers().by_path("Structure").unwrap()).unwrap().colour, Some([0.1, 0.2, 0.3]), "a colour it has is not overwritten");
    }

    #[test]
    fn layers_are_unsaved_until_saved_and_a_markup_pasted_from_elsewhere_lists_its_layer() {
        let mut s = Session::default();
        assert!(!s.is_dirty());
        let (cmd, notes) = add(&s, "Notes");
        s.apply(cmd);
        assert!(s.is_dirty());
        let changes = s.begin_save("me".into()).unwrap();
        assert_eq!(changes.layers.as_ref().map(|l| l.layers().len()), Some(2));
        s.save_failed();
        assert!(s.undo() && !s.is_dirty(), "undone back to the file as it is");
        let foreign = LayerId::new();
        drawn(&mut s, foreign);
        assert!(s.layers().get(foreign).is_some(), "listed, so it can be seen and moved");
        let _ = notes;
    }
}
