//! Portable findings - bounded, visible page pins through normal edit history.
//!
//! A finding is a pin carrying a note and its evidence; the same page and label
//! update it. The total is capped so findings cannot bloat the PDF.
//!
//! PATH: src/app/control/findings.rs
//! CONSUMED BY: src/app/control/pins.rs (`remember`); persistence and removal use the usual Pins paths.
use super::*;
use crate::pins::{Finding, Pin, Source};

/// Longest label and note, in UTF-8 bytes.
const MAX_LABEL: usize = 128;
const MAX_NOTE: usize = 512;
/// Most findings in a document, and their serialized size in all.
const MAX_FINDINGS: usize = 128;
const MAX_FINDING_BYTES: usize = 64 * 1024;
/// A new finding's colour.
const FINDING_COLOUR: [f32; 3] = [0.18, 0.44, 0.75];

/// Refuses findings beyond the budget. Pin data is a hex string in the PDF, so
/// the serialized records are counted (JSON escaping and metadata included),
/// not only the notes.
fn check_budget(pins: &[Pin]) -> Result<(), Error> {
    let over = || invalid("Portable findings budget reached (128 pins / 64 KiB). Remove unneeded findings in Pins.");
    let mut count = 0;
    let mut bytes = 0;
    for pin in pins.iter().filter(|pin| pin.finding.is_some()) {
        count += 1;
        bytes += serde_json::to_vec(pin).map_err(|_| invalid("Invalid pin"))?.len() + 2;
        if count > MAX_FINDINGS || bytes > MAX_FINDING_BYTES {
            return Err(over());
        }
    }
    Ok(())
}

impl App {
    /// Writes or updates a finding and gives its pin's id.
    pub(super) fn remember_finding(&mut self, page: u32, point: [f32; 2], label: String, note: String, source: Source) -> Result<String, Error> {
        self.control_measurements()?;
        let blank = |text: &str| text.trim().is_empty();
        if blank(&label) || label.len() > MAX_LABEL || blank(&note) || note.len() > MAX_NOTE {
            return Err(invalid("Use a nonempty label (max 128 UTF-8 bytes) and note (max 512 bytes)"));
        }
        let sheet = self.control_page(page)?;
        let doc = self.doc.as_mut().unwrap();
        let geometry = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Read or render the page to load its geometry"))?;
        if !point.iter().all(|x| x.is_finite()) || !geometry.bounds.contains(point[0], point[1]) {
            return Err(invalid("Finding must be anchored on the visible page"));
        }
        let file_page = doc.sheet_page(sheet).unwrap();
        let mut pins = doc.session.pins().to_vec();
        let existing = pins.iter().position(|p| p.finding.is_some() && p.page == file_page && p.name == label);
        let layer = existing.map_or_else(|| doc.session.active_layer(), |at| pins[at].layer);
        if doc.session.layers().is_locked(layer) || !doc.session.layers().is_visible(layer) {
            return Err(invalid("Finding layer is hidden or locked"));
        }
        let at = existing.unwrap_or_else(|| {
            let mut pin = Pin::new(file_page, point, label, FINDING_COLOUR);
            pin.layer = layer;
            pins.push(pin);
            pins.len() - 1
        });
        pins[at].position = point;
        pins[at].finding = Some(Finding { note, source });
        check_budget(&pins)?;
        let id = pins[at].id.clone();
        if pins != doc.session.pins() {
            doc.session.apply(Command::SetPins(pins));
        }
        Ok(id)
    }
}
