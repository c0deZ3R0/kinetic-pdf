//! Portable findings - bounded, visible page pins through normal edit history.
//!
//! A finding is a pin carrying a note and its evidence; the same page and label
//! update it. The total is capped so findings cannot bloat the PDF.
//!
//! PATH: src/app/control/findings.rs
//! CONSUMED BY: src/app/control/pins.rs (`remember`); persistence and removal use the usual Pins paths.

use super::*;
use crate::pins::{Finding, Pin, Source};

impl App {
    /// Writes or updates a finding and gives its pin's id.
    pub(super) fn remember_finding(&mut self, page: u32, point: [f32; 2], label: String, note: String, source: Source) -> Result<String, Error> {
        self.control_measurements()?;
        if label.trim().is_empty() || label.len() > 128 || note.trim().is_empty() || note.len() > 512 {
            return Err(invalid("Use a nonempty label (max 128 UTF-8 bytes) and note (max 512 bytes)"));
        }
        let sheet = self.control_page(page)?;
        let doc = self.doc.as_mut().unwrap();
        let geometry = doc.sheet_geometry(sheet).ok_or_else(|| Error::new(ErrorCode::Busy, "Read or render the page to load its geometry"))?;
        if !point.iter().all(|x| x.is_finite()) || !geometry.bounds.contains(point[0],point[1]) { return Err(invalid("Finding must be anchored on the visible page")); }
        let file_page = doc.sheet_page(sheet).unwrap();
        let mut pins = doc.session.pins().to_vec();
        let at = pins.iter().position(|p| p.finding.is_some() && p.page == file_page && p.name == label);
        let layer = at.map_or_else(|| doc.session.active_layer(), |i| pins[i].layer);
        if doc.session.layers().is_locked(layer) || !doc.session.layers().is_visible(layer) { return Err(invalid("Finding layer is hidden or locked")); }
        let at = at.unwrap_or_else(|| {
            let mut pin = Pin::new(file_page, point, label, [0.18,0.44,0.75]); pin.layer = layer;
            pins.push(pin); pins.len()-1
        });
        pins[at].position = point;
        pins[at].finding = Some(Finding { note, source });
        // Page pin data uses a hex string in the PDF. Cap the actual serialized
        // records (including JSON escaping and metadata), not just note lengths.
        let mut count = 0;
        let mut bytes = 0;
        for p in pins.iter().filter(|p| p.finding.is_some()) {
            count += 1; bytes += serde_json::to_vec(p).map_err(|_| invalid("Invalid pin"))?.len() + 2;
            if count > 128 || bytes > 64 * 1024 { return Err(invalid("Portable findings budget reached (128 pins / 64 KiB). Remove unneeded findings in Pins.")); }
        }
        let id = pins[at].id.clone();
        if pins != doc.session.pins() { doc.session.apply(Command::SetPins(pins)); }
        Ok(id)
    }
}
