//! MCP tools for the markups area: `kinetic_read_markups` (read-only) and `kinetic_markups`.
//!
//! `kinetic_read_markups` measures proposed text, lists markups with quantities and reads the Quantities
//! table and live properties by ID/selection; `kinetic_markups` copies selected properties and places, replaces, aligns, groups, edits, reshapes, deletes and selects them,
//! previews and commits single shapes, and exports the table as CSV. Maps
//! `{target, request}` onto `control::Command::Markups` through `area::Split`;
//! placement from vector outlines or symbol matches waits while the page's vectors are read.
//!
//! PATH: src/mcp/markups.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::area::Split;
use super::*;
use serde_json::{Map, Value};

const SPLIT: Split = Split {
    read: (
        "kinetic_read_markups",
        "Read everything drawn over the pages (measurements, shapes, text boxes, highlights, older drawings) with quantities (m, m², m³, count, degrees), validity, layer and preset, filtered by page, region, layer, kind, preset or label and paged; text.markdown rows include markdown_source and embedded markdown_theme; markdown_flow reads linked frame order and overflow; list_themes gives reusable CSS and the default; clip rows include source_size and crop in source points; optional totals by preset, layer, page or kind. Use measure_text with a proposed placement for bounds, lines, overflow and font substitution. Use properties for live edit-shaped settings by id or selection, or quantities for table rows. Does not change the PDF.",
    ),
    write: (
        "kinetic_markups",
        "Place many markups, measurements or highlights as one undoable edit (validate_only checks without editing), replace old ids with a new batch and compare totals, copy specified live properties, edit or reshape them by id, align (including distribute_horizontal or distribute_vertical), group or ungroup by ids or current_selection, delete, select or copy them, preview and commit one shape, or export the Quantities table as CSV. Place text.markdown with source in label and opposite corners; style with settings.markdown_theme {name, css?}, edit with markdown_source. Use link_markdown with ordered ids (empty destinations), unlink_markdown or continue_markdown with automatic:true to add pages. Use apply_theme on frames or a document, save_theme only when asked to change the user profile. Reshape an ungrouped clip with set_crop using [left, bottom, right, top] in source points; this hides art without deleting it. Pass the latest target. Never saves the PDF.",
    ),
    reads: &["list", "drawing_frames", "document_automation", "markdown_flow", "list_themes", "measure_text", "properties", "quantities"],
};

pub(super) fn tools() -> Vec<Tool> {
    SPLIT.tools::<control::markups::Request>()
}

pub(super) fn owns(name: &str) -> bool {
    SPLIT.owns(name)
}

impl Handler {
    pub(super) async fn markups_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        // A busy explicit-id request has not edited anything. Never re-resolve
        // a user's live selection during the vector-read retry loop, though.
        use control::markups::{Ids, Request};
        let waits = |r: &Request| r.reads_vectors() && !matches!(r, Request::Replace { ids: Ids::Selected(_), .. });
        self.area_tool_waiting(&SPLIT, name, args, cancel, waits, |request| control::Command::Markups { request }).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::area::tests::{operations, refuses_write_on_read_tool};
    use super::*;

    #[test]
    fn each_tool_lists_only_its_own_operations() {
        let [read, write]: [Tool; 2] = tools().try_into().ok().unwrap();
        assert_eq!(read.annotations.as_ref().and_then(|a| a.read_only_hint), Some(true));
        assert_eq!(operations(&read), ["list", "markdown_flow", "document_automation", "drawing_frames", "list_themes", "measure_text", "properties", "quantities"]);
        let writes = operations(&write);
        assert!(writes.contains(&"place".to_owned()) && writes.contains(&"commit".to_owned()));
        assert!(!writes.contains(&"list".to_owned()));
        assert!(writes.contains(&"group".to_owned()) && writes.contains(&"ungroup".to_owned()));
        assert!(writes.contains(&"align".to_owned()));
        assert!(writes.contains(&"apply_theme".to_owned()) && writes.contains(&"save_theme".to_owned()));
        for op in ["define_frame", "place_frame", "detach_frame", "apply_master", "set_fields", "link_markdown", "unlink_markdown", "continue_markdown", "markdown_report"] { assert!(writes.contains(&op.to_owned())); }
        assert_eq!(writes.len() + operations(&read).len(), 34, "every operation is on exactly one tool");
        let delete = serde_json::json!({"request": {"operation": "delete", "ids": ["1"]}});
        refuses_write_on_read_tool::<control::markups::Request>(&SPLIT, delete);
    }

    /// Answers each request the app is asked in turn: `busy` for each `true`,
    /// then `not_found`; returns how many were asked.
    fn answer(inbox: control::Inbox, busy: Vec<bool>) -> std::thread::JoinHandle<usize> {
        std::thread::spawn(move || {
            let mut asked = 0;
            for busy in busy {
                let deadline = std::time::Instant::now() + Duration::from_millis(500);
                let ticket = loop {
                    if let Some(ticket) = inbox.next() {
                        break ticket;
                    }
                    if std::time::Instant::now() > deadline {
                        return asked;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                asked += 1;
                let code = if busy { control::ErrorCode::Busy } else { control::ErrorCode::NotFound };
                ticket.finish(Err(control::Error::new(code, "answer")));
            }
            asked
        })
    }

    fn place(anchor: Value) -> Map<String, Value> {
        let call = serde_json::json!({"request": {"operation": "place", "validate_only": true, "items": [{"kind": "measure.area", "page": 1, "anchor": anchor}]}});
        let Value::Object(args) = call else { unreachable!() };
        args
    }

    #[test]
    fn placing_from_vector_shapes_waits_while_the_page_is_read_and_other_placing_does_not() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        let answers = answer(inbox, vec![true, true, false]);
        let traced = place(serde_json::json!({"space": "vector_shapes", "ids": ["s"]}));
        let result = runtime.block_on(handler.markups_tool("kinetic_markups", traced, &CancellationToken::new())).unwrap();
        assert_eq!(answers.join().unwrap(), 3);
        assert!(format!("{result:?}").contains("not_found"), "the answer after the waits");

        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        let answers = answer(inbox, vec![true, false]);
        let pointed = place(serde_json::json!({"space": "pdf_points", "points": [[1, 1], [2, 1], [2, 2]]}));
        let result = runtime.block_on(handler.markups_tool("kinetic_markups", pointed, &CancellationToken::new())).unwrap();
        assert_eq!(answers.join().unwrap(), 1, "busy goes straight back to the client");
        assert!(format!("{result:?}").contains("busy"));
    }
}
