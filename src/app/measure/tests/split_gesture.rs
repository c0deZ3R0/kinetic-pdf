//! Split tool gesture regression: drive the page UI with pointer and keyboard events.
//! PATH: src/app/measure/tests/split_gesture.rs
//! CONSUMED BY: the Gesture test harness in src/app/measure.rs.

use super::*;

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
