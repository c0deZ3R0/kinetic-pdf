//! Assistant coverage manifest - what an assistant can reach of each app action
//! and document command, and why the rest is not offered.
//!
//! Every palette action (`Action::catalog`) and every `session::Command` variant
//! needs a row here: mapped to the control operations that do the same work,
//! deliberately not exposed (the reasons agreed in `docs/MCP-COVERAGE-PLAN.md`
//! section 6, or presentation-only), or planned with the plan section that will
//! cover it. The tests fail when a feature is added without a decision, or when a
//! row outlives its feature. Test-only: nothing is built into the app.
//!
//! PATH: src/app/control/coverage.rs
//! CONSUMED BY: cargo test (maintainers adding actions or session commands)
use Exposure::{Mapped, NotExposed, Planned};

/// How an assistant reaches a feature.
#[derive(Debug)]
enum Exposure {
    /// The control commands or area operations that do it.
    Mapped(&'static str),
    /// Deliberately not offered to assistants, and why.
    NotExposed(&'static str),
    /// Not offered yet: the plan section that will cover it.
    Planned(&'static str),
}

const SIGNING: &str = "A signature asserts a person's intent; the safety gates assume a human at the dialog (plan §6)";
const PRINT: &str = "Sends data to a device outside the app; the dialog stays manual (plan §6)";
const QUIT: &str = "The assistant must not end the session or control its own access (plan §6)";
const ERASE: &str = "Destroys the drawing itself; needs an explicit confirmation design first (plan §6)";
const PRESENTATION: &str = "Presentation only: shows the user information an assistant gets from inspect and the reads";

/// Palette actions, by their `Debug` name.
const ACTIONS: &[(&str, Exposure)] = &[
    ("NewPdf", Planned("§3.4 files: new PDF")),
    ("Open", Mapped("open")),
    ("Save", Mapped("save")),
    ("SaveAs", Mapped("save_as")),
    ("Print", NotExposed(PRINT)),
    ("ExportCsv", Mapped("markups export_csv")),
    ("ZoomIn", Mapped("invoke zoom_in, set_zoom")),
    ("ZoomOut", Mapped("invoke zoom_out, set_zoom")),
    ("FitWidth", Mapped("invoke fit_width")),
    ("FitPage", Mapped("invoke fit_page")),
    ("ShrinkWide", Planned("§3.4 preferences: layout modes")),
    ("GoToPage", Mapped("go_to_page, invoke go_to")),
    ("FirstPage", Mapped("invoke first_page")),
    ("LastPage", Mapped("invoke last_page")),
    ("NextPage", Mapped("invoke next_page")),
    ("PreviousPage", Mapped("invoke previous_page")),
    ("Find", Mapped("find, kinetic_search")),
    ("FindNext", Mapped("invoke find_next, go_to_result")),
    ("FindPrevious", Mapped("invoke find_previous, go_to_result")),
    ("Undo", Mapped("invoke undo; sheets undo")),
    ("Redo", Mapped("invoke redo; sheets redo")),
    ("PickAll", Mapped("markups list with page, then markups select")),
    ("DeletePicked", Mapped("markups delete")),
    ("Details", Mapped("invoke details")),
    ("KeptTools", Mapped("invoke tools, list_tools")),
    ("Scale", Mapped("get_page_scale, verify_page_scale, set_page_scale, set_unverified_page_scale")),
    ("Quantities", Mapped("invoke quantities, markups quantities")),
    ("About", NotExposed(PRESENTATION)),
    ("Settings", Planned("§3.4 preferences: units, precision and author (assistant access itself is §6)")),
    ("WhatsNew", NotExposed(PRESENTATION)),
    ("Select", Mapped("invoke select")),
    ("Highlighter", Mapped("add_highlights, markups place with kind highlight")),
    ("Text(false)", Mapped("markups place with kind text.box")),
    ("Text(true)", Mapped("markups place with kind text.callout")),
    ("Compare", Planned("§3.4 files: start and leave compare")),
    ("Area(Clip)", Planned("§2 clip and copy: copy a region as an image")),
    ("Area(Cut)", NotExposed(ERASE)),
    ("Area(Erase)", NotExposed(ERASE)),
    ("Paste", Planned("§2 clip and copy: copy and paste markups")),
    ("PasteInPlace", Planned("§2 clip and copy: copy and paste markups")),
    ("Quit", NotExposed(QUIT)),
    ("SideBySide", Planned("§3.4 preferences: layout modes")),
    ("Pin", Mapped("pins place")),
    ("Pins", Mapped("pins list")),
    ("Signatures", NotExposed(SIGNING)),
    ("Draw(Pen)", Mapped("markups place with kind draw.pen")),
    ("Draw(Rectangle)", Mapped("markups place with kind draw.rectangle")),
    ("Draw(Ellipse)", Mapped("markups place with kind draw.ellipse")),
    ("Draw(Line)", Mapped("markups place with kind draw.line")),
    ("Draw(Arrow)", Mapped("markups place with kind draw.arrow")),
    ("Measure(Calibrate)", Mapped("verify_page_scale, set_page_scale")),
    ("Measure(CalibrateVertical)", Mapped("verify_page_scale with a vertical ratio, set_page_scale")),
    ("Measure(Verify)", Mapped("verify_page_scale without a calibration")),
    ("Measure(Length)", Mapped("markups place with kind measure.length")),
    ("Measure(Polylength)", Mapped("markups place with kind measure.polylength")),
    ("Measure(Area)", Mapped("markups place with kind measure.area, from points or vector_shapes")),
    ("Measure(Cutout)", Mapped("markups reshape add_cutout")),
    ("Measure(Count)", Mapped("markups place with kind measure.count; reshape add_marks")),
    ("Measure(Angle)", Mapped("markups place with kind measure.angle")),
    ("Measure(Radius)", Mapped("markups place with kind measure.radius")),
    ("Measure(Diameter)", Mapped("markups place with kind measure.diameter")),
];

/// `session::Command` variants, by name.
const SESSION_COMMANDS: &[(&str, Exposure)] = &[
    ("SetPageLabels", Mapped("sheets set_label")),
    ("SetPins", Mapped("pins place, update, remove; remember_pdf_finding")),
    ("MovePin", Mapped("pins update with point")),
    ("AddHighlights", Mapped("add_highlights, markups place with kind highlight")),
    ("AddMarkup", Planned("§2 clip and copy: pasting drawings held the older way")),
    ("EditNote", Mapped("edit_note")),
    ("SetAuthor", Planned("§3.1 edit many: the author of highlights and older drawings")),
    ("Remove", Mapped("markups delete with a numeric id")),
    ("Restyle", Planned("§3.1 edit many: style of drawings held the older way")),
    ("SetScales", Mapped("set_page_scale, set_unverified_page_scale")),
    ("SetLayers", Mapped("layers create, update, move, delete")),
    ("AddMeasure", Mapped("markups place, commit; pins place")),
    ("ChangeMeasure", Mapped("markups edit, reshape; layers delete refiles")),
    ("RemoveMeasure", Mapped("markups delete")),
    ("Batch", Mapped("every bulk write, as one undo step")),
    ("MoveMarkup", Planned("§3.1 geometry: moving drawings held the older way")),
    ("Reshape", Planned("§3.1 geometry: reshaping drawings held the older way")),
    ("Erase", NotExposed(ERASE)),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::Action;
    use std::collections::BTreeSet;

    /// The variant names of `session::Command`, read from its source so that
    /// variants with any payload are listed without building one.
    fn session_command_names() -> BTreeSet<String> {
        let source = include_str!("../../session.rs");
        let body = source.split_once("pub enum Command {").expect("session::Command").1;
        let body = &body[..body.find("\n}").expect("end of session::Command")];
        body.lines()
            .filter_map(|line| line.strip_prefix("    "))
            .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
            .map(|line| line.split(|c: char| !c.is_alphanumeric()).next().unwrap().to_owned())
            .collect()
    }

    /// Fails naming what is missing a row and which rows name nothing.
    fn assert_complete(what: &str, present: &BTreeSet<String>, table: &[(&str, Exposure)]) {
        let rows: BTreeSet<String> = table.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(rows.len(), table.len(), "{what}: a row is listed twice");
        let undecided: Vec<_> = present.difference(&rows).collect();
        let stale: Vec<_> = rows.difference(present).collect();
        assert!(undecided.is_empty(), "{what} without an assistant decision; add a row to src/app/control/coverage.rs: {undecided:?}");
        assert!(stale.is_empty(), "rows in src/app/control/coverage.rs for {what} that no longer exist: {stale:?}");
        for (name, exposure) in table {
            let (Mapped(text) | NotExposed(text) | Planned(text)) = exposure;
            assert!(!text.trim().is_empty(), "{name} needs its operations, reason or plan section");
            if let Planned(section) = exposure {
                assert!(section.starts_with('§'), "{name}: name the plan section, such as §3.4");
            }
        }
    }

    #[test]
    fn every_palette_action_has_an_assistant_decision() {
        let actions: BTreeSet<String> = Action::catalog().into_iter().map(|action| format!("{action:?}")).collect();
        assert_complete("Palette actions", &actions, ACTIONS);
    }

    #[test]
    fn every_document_command_has_an_assistant_decision() {
        let commands = session_command_names();
        assert!(commands.contains("AddMeasure") && commands.contains("Erase"), "the source scan finds the variants: {commands:?}");
        assert_complete("Session commands", &commands, SESSION_COMMANDS);
    }
}
