//! Split tool gesture regression: drive the page UI with pointer and keyboard events.
//! PATH: src/app/measure/tests/split_gesture.rs
//! CONSUMED BY: the Gesture test harness in src/app/measure.rs.

use super::*;

#[test]
fn split_places_on_press_and_never_moves_the_anchor_on_drag_or_release() {
    let mut ui = Gesture::new(Some(MeasureTool::Split));
    let (a, b, c) = (ui.at(0.2, 0.15), ui.at(0.4, 0.28), ui.at(0.65, 0.35));
    let expected = [ui.app.pdf_point(0, a).unwrap(), ui.app.pdf_point(0, b).unwrap()];
    ui.button(a, true, Modifiers::NONE);
    assert_eq!(ui.app.placing.as_ref().unwrap().points, expected[..1]);
    ui.run(Modifiers::NONE, vec![egui::Event::PointerMoved(b)]);
    ui.button(b, false, Modifiers::NONE);
    assert_eq!(ui.app.placing.as_ref().unwrap().points, expected[..1]);
    // Fast motion can arrive in the same frame as the button press.
    ui.run(Modifiers::NONE, vec![
        egui::Event::PointerButton { pos: b, pressed: true, button: egui::PointerButton::Primary, modifiers: Modifiers::NONE },
        egui::Event::PointerMoved(c),
    ]);
    assert_eq!(ui.app.placing.as_ref().unwrap().points, expected);
    ui.button(c, false, Modifiers::NONE);
    assert_eq!(ui.app.placing.as_ref().unwrap().points, expected);
    ui.key(Key::Backspace, Modifiers::NONE);
    assert_eq!(ui.app.placing.as_ref().unwrap().points, expected[..1]);
}

#[test]
fn split_double_click_finishes_only_at_a_repeated_endpoint() {
    let mut ui = Gesture::new(Some(MeasureTool::Split));
    ui.app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
    let (a, b) = (ui.at(0.2, 0.15), ui.at(0.6, 0.35));
    ui.click(a, Modifiers::NONE);
    ui.click(b, Modifiers::NONE);
    assert_eq!(ui.app.placing.as_ref().unwrap().points.len(), 2);
    ui.click(b + vec2(1., 0.), Modifiers::NONE);
    assert!(ui.app.placing.is_none());
    assert!(ui.saved().is_empty());
}

#[test]
fn one_split_gesture_partitions_a_curved_run_and_area_and_undo_restores_both() {
    let mut ui = Gesture::new(Some(MeasureTool::Split));
    let at = |x, y| ui.pdf(ui.at(x, y));
    let run = Geometry::CurvedPath { anchors: vec![at(0.2, 0.22), at(0.8, 0.22)], controls: vec![Some(at(0.5, 0.12))] };
    let area = Geometry::polygon_with_controls(
        vec![at(0.2, 0.30), at(0.8, 0.30), at(0.8, 0.44), at(0.2, 0.44)],
        vec![Some(at(0.5, 0.26)), None, None, None], vec![], vec![],
    );
    let doc = ui.app.doc.as_mut().unwrap();
    doc.measurements = MeasureRead::Ready;
    doc.session.load_measures(vec![markup_model::Markup::new(0, MarkupKind::Polylength, run), markup_model::Markup::new(0, MarkupKind::Area, area)]);
    let original = ui.saved();
    ui.click(ui.at(0.5, 0.10), Modifiers::NONE);
    ui.click(ui.at(0.5, 0.52), Modifiers::NONE);
    ui.key(Key::Enter, Modifiers::NONE);
    let pieces = ui.saved();
    assert_eq!(pieces.iter().filter(|(_, g)| matches!(g, Geometry::CurvedPath { .. })).count(), 2);
    assert_eq!(pieces.iter().filter(|(_, g)| matches!(g, Geometry::CurvedPolygon { .. })).count(), 2);
    ui.app.undo_step(false);
    assert_eq!(ui.saved().len(), 2);
    assert!(original.iter().all(|m| ui.saved().contains(m)));
    ui.app.undo_step(true);
    assert_eq!(ui.saved().len(), 4);
    assert!(pieces.iter().all(|m| ui.saved().contains(m)));
}

#[test]
fn split_open_draft_cancel_finish_and_undo_through_page_ui() {
    let mut ui = Gesture::new(Some(MeasureTool::Length));
    // The synthetic viewer has no PDF worker to deliver its measurement reply.
    ui.app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
    let normal = Modifiers::NONE;
    let (a, b) = (ui.at(0.2, 0.28), ui.at(0.8, 0.28));
    ui.click(a, normal);
    ui.click(b, normal);
    let original = ui.saved();
    assert_eq!(original.len(), 1);
    ui.app.set_measure_tool(Some(MeasureTool::Split));
    let (p, q, r) = (ui.at(0.3, 0.15), ui.at(0.5, 0.38), ui.at(0.7, 0.15));
    ui.click(p, normal);
    ui.click(q, normal);
    ui.key(Key::Escape, normal);
    assert_eq!(ui.saved(), original);

    ui.app.set_measure_tool(Some(MeasureTool::Split));
    for at in [p, q, r] { ui.click(at, normal); }
    assert_eq!(ui.saved(), original, "draft must not edit the page");
    ui.key(Key::Enter, normal);
    let pieces = ui.saved();
    assert_eq!(pieces.len(), 3, "both arms of the open cutter cross the length");
    assert!(pieces.iter().all(|(kind, _)| *kind == MarkupKind::Length));
    ui.app.undo_step(false);
    assert_eq!(ui.saved(), original);
    ui.app.undo_step(true);
    assert_eq!(ui.saved(), pieces);
}
