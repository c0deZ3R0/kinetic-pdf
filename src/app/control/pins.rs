//! Pins area - list, place, change and remove named page pins.
//!
//! Runs `control::pins::Request` on the UI thread. Placement goes through the
//! markups placement core as `kind: "pin"`, so names, colours, layers and page
//! bounds follow the same rules as any placed markup. Changes and removals apply
//! the Pins panel's rule (`pins::pin_change_refused`) to every pin first, then
//! hand the Session one `SetPins`, so a batch is one undo step. Findings are pins
//! and are written with `remember` (`findings`).
//!
//! PATH: src/app/control/pins.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Pins`)
use super::*;
use crate::app::pins::pin_change_refused;
use crate::control::markups as markups;
use crate::control::pins::{self as contract, Reply, DEFAULT_PINS, MAX_BATCH, MAX_NAME, MAX_PINS};
use crate::control::{text, Paging};
use crate::pins::Pin;

/// A markups validation report as the pins area gives it.
fn validated(reply: markups::Reply) -> Result<Reply, Error> {
    match reply {
        markups::Reply::Validated { valid, items } => Ok(Reply::Validated { valid, items }),
        other => Err(Error::new(ErrorCode::Failed, format!("Expected a validation report, not {other:?}"))),
    }
}

fn checked_batch(count: usize) -> Result<(), Error> {
    if count == 0 || count > MAX_BATCH {
        return Err(invalid(format!("Give between 1 and {MAX_BATCH} pins")));
    }
    Ok(())
}

impl App {
    pub(super) fn control_pins(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        use contract::Request as R;
        let reply = match request {
            R::List { page, findings_only, offset, limit } => self.list_pins(page, findings_only, offset, limit)?,
            R::Place { items, validate_only } => self.place_pins(items, validate_only)?,
            R::Update { items, validate_only } => self.update_pins(items, validate_only)?,
            R::Remove { ids } => self.remove_pins(ids)?,
            R::Remember { page, point, label, note, source } => Reply::Remembered { id: self.remember_finding(page, point, label, note, source)? },
        };
        Ok(api::Data::Pins(reply))
    }

    fn list_pins(&mut self, page: Option<u32>, findings_only: bool, offset: u32, limit: Option<u32>) -> Result<Reply, Error> {
        let limit = limit.unwrap_or(DEFAULT_PINS);
        if limit == 0 || limit > MAX_PINS {
            return Err(invalid(format!("limit must be between 1 and {MAX_PINS}")));
        }
        self.control_measurements_ready()?;
        let sheet = page.map(|page| self.control_page(page)).transpose()?;
        let doc = self.control_document()?;
        let file_page = sheet.and_then(|sheet| doc.sheet_page(sheet));
        let layers = doc.session.layers();
        let shown = |pin: &&Pin| file_page.is_none_or(|page| pin.page == page) && (!findings_only || pin.finding.is_some());
        let mut pins: Vec<&Pin> = doc.session.pins().iter().filter(shown).collect();
        // Displayed order, as the Pins panel lists them; stable within a page.
        pins.sort_by_key(|pin| doc.first_sheet_showing(pin.page).unwrap_or(usize::MAX));
        let row = |at: usize| {
            let pin = pins[at];
            let shown = match sheet {
                Some(sheet) => Some(sheet),
                None => doc.first_sheet_showing(pin.page),
            };
            let listed = contract::Pin {
                id: pin.id.clone(),
                page: shown.map(|sheet| sheet as u32 + 1),
                point: pin.position,
                name: pin.name.clone(),
                colour: pin.colour,
                layer: pin.layer.to_nm(),
                layer_path: layers.path(pin.layer),
                visible: layers.is_visible(pin.layer),
                locked: layers.is_locked(pin.layer),
                jump_to_position: pin.jump_to_position,
                finding: pin.finding.as_ref().map(|f| contract::Finding { note: f.note.clone(), source: f.source }),
            };
            (listed, 1)
        };
        let total = pins.len();
        let (pins, next_offset) = text::window(total, offset as usize, limit as usize, row)?;
        let note = next_offset.map(|end| text::continuation("list", "pins", offset as usize, end, total, "page"));
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: next_offset.is_some(), note };
        Ok(Reply::Listed { pins, paging })
    }

    /// Pins through the markups placement core, so they are named, coloured,
    /// layered and checked as any placed markup is.
    fn place_pins(&mut self, items: Vec<contract::Placement>, validate_only: bool) -> Result<Reply, Error> {
        checked_batch(items.len())?;
        let placements = items
            .into_iter()
            .map(|item| markups::Placement { settings: None, name: None, kind: Some("pin".into()), preset: item.preset, page: item.page, anchor: item.anchor, label: item.name, colour: None })
            .collect();
        match self.place_markups(placements, validate_only)? {
            markups::Reply::Placed { ids, .. } => Ok(Reply::Placed { ids }),
            checked => validated(checked),
        }
    }

    /// A pin as `update` would leave it, checked against the panel's rule.
    fn updated_pin(&self, pins: &[Pin], update: &contract::Update) -> Result<Pin, Error> {
        let doc = self.control_document()?;
        let current = pins
            .iter()
            .find(|pin| pin.id == update.id)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No pin has id {}; list pins again", update.id)))?;
        let mut pin = current.clone();
        if let Some(name) = &update.name {
            if name.trim().is_empty() || name.len() > MAX_NAME {
                return Err(invalid("A pin name must have text and at most 1024 bytes"));
            }
            pin.name = name.trim().to_owned();
        }
        if let Some(colour) = update.colour {
            if !colour.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)) {
                return Err(invalid("colour must be three numbers from 0 to 1"));
            }
            pin.colour = colour;
        }
        if let Some(point) = update.point {
            let geometry = doc
                .geometry
                .get(pin.page)
                .copied()
                .flatten()
                .ok_or_else(|| Error::new(ErrorCode::Busy, "The pin's page geometry is loading; read the page and retry"))?;
            if !point.iter().all(|n| n.is_finite()) || !geometry.bounds.contains(point[0], point[1]) {
                return Err(invalid("The point lies outside the visible page; keep it inside page_bounds"));
            }
            pin.position = point;
        }
        if let Some(layer) = &update.layer {
            pin.layer = self.layer_by_name(layer)?;
        }
        if let Some(jump) = update.jump_to_position {
            pin.jump_to_position = jump;
        }
        if let Some(reason) = pin_change_refused(doc.session.layers(), current, Some(&pin)) {
            return Err(Error::new(ErrorCode::Unavailable, format!("Pin {} cannot change: {reason}", update.id)));
        }
        Ok(pin)
    }

    fn update_pins(&mut self, items: Vec<contract::Update>, validate_only: bool) -> Result<Reply, Error> {
        checked_batch(items.len())?;
        self.control_measurements()?;
        let mut pins = self.control_document()?.session.pins().to_vec();
        let mut failures = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let result = if items[..index].iter().any(|earlier| earlier.id == item.id) {
                Err(invalid("This pin is already changed earlier in the batch; merge the changes"))
            } else {
                self.updated_pin(&pins, item)
            };
            match result {
                Ok(pin) => {
                    let at = pins.iter().position(|p| p.id == pin.id).unwrap();
                    pins[at] = pin;
                }
                Err(error) => failures.push((index, error)),
            }
        }
        if validate_only {
            return validated(super::markups::checks(items.len(), &failures));
        }
        if !failures.is_empty() {
            return Err(super::markups::batch_failure("changed", items.len(), failures));
        }
        self.doc.as_mut().unwrap().session.apply(Command::SetPins(pins));
        Ok(Reply::Updated { ids: items.into_iter().map(|item| item.id).collect() })
    }

    fn remove_pins(&mut self, ids: Vec<String>) -> Result<Reply, Error> {
        checked_batch(ids.len())?;
        self.control_measurements()?;
        let session = &self.control_document()?.session;
        let mut pins = session.pins().to_vec();
        for (index, id) in ids.iter().enumerate() {
            if ids[..index].contains(id) {
                return Err(invalid(format!("Pin {id} is named twice; name each pin once")));
            }
            let at = pins
                .iter()
                .position(|pin| pin.id == *id)
                .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No pin has id {id}; list pins again")))?;
            if let Some(reason) = pin_change_refused(session.layers(), &pins[at], None) {
                return Err(Error::new(ErrorCode::Unavailable, format!("Pin {id} cannot be removed: {reason}")));
            }
            pins.remove(at);
        }
        self.doc.as_mut().unwrap().session.apply(Command::SetPins(pins));
        if self.pins.selected.as_ref().is_some_and(|selected| ids.contains(selected)) {
            self.pins.selected = None;
        }
        Ok(Reply::Removed { ids })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::control::markups::Anchor;
    use crate::control::pins::{Placement, Request, Update};

    fn setup() -> App {
        let (mut app, _) = app_with_a_document();
        app.tools = crate::app::tools::Tools::default();
        let doc = app.doc.as_mut().unwrap();
        doc.measurements = MeasureRead::Ready;
        let bounds = PdfBox { left: 0.0, bottom: 0.0, right: 600.0, top: 800.0 };
        doc.geometry = vec![Some(PageGeometry { rotation: 0, bounds }); 3];
        app
    }

    fn run(app: &mut App, request: Request) -> Result<Reply, Error> {
        let target = app.control_state().document;
        let response = app.execute_control(api::Request { command: api::Command::Pins { request }, target })?;
        match response.data {
            Some(api::Data::Pins(reply)) => Ok(reply),
            other => panic!("not a pins reply: {other:?}"),
        }
    }

    fn pin_at(page: u32, x: f32, y: f32, name: &str) -> Placement {
        Placement { page, anchor: Anchor::PdfPoints { points: vec![[x, y]] }, name: name.into(), preset: None }
    }

    fn place(app: &mut App, items: Vec<Placement>) -> Vec<String> {
        match run(app, Request::Place { items, validate_only: false }).unwrap() {
            Reply::Placed { ids } => ids,
            other => panic!("not placed: {other:?}"),
        }
    }

    fn listed(app: &mut App, page: Option<u32>) -> Vec<contract::Pin> {
        match run(app, Request::List { page, findings_only: false, offset: 0, limit: None }).unwrap() {
            Reply::Listed { pins, .. } => pins,
            other => panic!("not listed: {other:?}"),
        }
    }

    fn change(id: &str) -> Update {
        Update { id: id.into(), name: None, colour: None, point: None, layer: None, jump_to_position: None }
    }

    fn lock_default(app: &mut App) {
        let doc = app.doc.as_mut().unwrap();
        let mut layers = doc.session.layers().clone();
        layers.set_locked(markup_model::LayerId::DEFAULT, true);
        doc.session.apply(Command::SetLayers(layers));
    }

    #[test]
    fn pins_are_placed_as_markups_are_and_listed_in_page_order() {
        let mut app = setup();
        let ids = place(&mut app, vec![pin_at(2, 10.0, 20.0, "Gate"), pin_at(1, 30.0, 40.0, "")]);
        assert_eq!(ids.len(), 2);
        let pins = listed(&mut app, None);
        assert_eq!(pins.iter().map(|p| (p.page, p.name.as_str())).collect::<Vec<_>>(), [(Some(1), "Pin 1"), (Some(2), "Gate")]);
        assert_eq!(listed(&mut app, Some(2)).len(), 1);
        let outside = run(&mut app, Request::Place { items: vec![pin_at(1, 900.0, 40.0, "Far")], validate_only: false });
        assert!(outside.unwrap_err().message.contains("outside the visible page"), "the placement core's page check");
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert!(app.doc.as_ref().unwrap().session.pins().is_empty(), "one undo step places both");
    }

    #[test]
    fn findings_are_pins_and_still_work() {
        let mut app = setup();
        let finding = |note: &str| Request::Remember { page: 1, point: [50.0, 60.0], label: "Legend".into(), note: note.into(), source: crate::pins::Source::VisualInspection };
        place(&mut app, vec![pin_at(1, 10.0, 20.0, "Not a finding")]);
        let Reply::Remembered { id: first } = run(&mut app, finding("Draft")).unwrap() else { panic!() };
        let Reply::Remembered { id } = run(&mut app, finding("Asphalt is grey")).unwrap() else { panic!() };
        assert_eq!(id, first, "the same page and label update the finding");
        let only = |app: &mut App| match run(app, Request::List { page: Some(1), findings_only: true, offset: 0, limit: None }).unwrap() {
            Reply::Listed { pins, .. } => pins,
            other => panic!("{other:?}"),
        };
        let pins = only(&mut app);
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].finding.as_ref().unwrap().note, "Asphalt is grey");
        let id = pins[0].id.clone();
        run(&mut app, Request::Update { items: vec![Update { point: Some([70.0, 80.0]), ..change(&id) }], validate_only: false }).unwrap();
        assert_eq!(only(&mut app)[0].point, [70.0, 80.0]);
        assert_eq!(run(&mut app, finding("")).unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn updates_are_checked_first_and_applied_as_one_step() {
        let mut app = setup();
        let ids = place(&mut app, vec![pin_at(1, 10.0, 20.0, "A"), pin_at(1, 30.0, 40.0, "B")]);
        let walls = {
            let doc = app.doc.as_mut().unwrap();
            let mut layers = doc.session.layers().clone();
            let id = layers.add("Walls");
            doc.session.apply(Command::SetLayers(layers));
            id
        };
        let items = vec![
            Update { name: Some("Gate".into()), colour: Some([0.0, 0.0, 1.0]), jump_to_position: Some(false), ..change(&ids[0]) },
            Update { layer: Some("Walls".into()), point: Some([35.0, 45.0]), ..change(&ids[1]) },
        ];
        let Reply::Updated { ids: updated } = run(&mut app, Request::Update { items, validate_only: false }).unwrap() else { panic!() };
        assert_eq!(updated, ids);
        let pins = app.doc.as_ref().unwrap().session.pins().to_vec();
        assert_eq!((pins[0].name.as_str(), pins[0].colour, pins[0].jump_to_position), ("Gate", [0.0, 0.0, 1.0], false));
        assert_eq!((pins[1].layer, pins[1].position), (walls, [35.0, 45.0]));
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert_eq!(app.doc.as_ref().unwrap().session.pins()[0].name, "A", "one step undoes the batch");
        let bad = vec![Update { name: Some("Fine".into()), ..change(&ids[0]) }, Update { point: Some([9000.0, 0.0]), ..change(&ids[1]) }];
        let Reply::Validated { valid, items } = run(&mut app, Request::Update { items: bad.clone(), validate_only: true }).unwrap() else { panic!() };
        assert!(!valid && items[0].error.is_none() && items[1].error.is_some());
        assert!(run(&mut app, Request::Update { items: bad, validate_only: false }).is_err());
        assert_eq!(app.doc.as_ref().unwrap().session.pins()[0].name, "A", "nothing applied");
        assert_eq!(run(&mut app, Request::Update { items: vec![change("missing")], validate_only: false }).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn locked_pins_are_neither_changed_nor_removed() {
        let mut app = setup();
        let ids = place(&mut app, vec![pin_at(1, 10.0, 20.0, "A")]);
        lock_default(&mut app);
        let rename = Request::Update { items: vec![Update { name: Some("B".into()), ..change(&ids[0]) }], validate_only: false };
        assert_eq!(run(&mut app, rename).unwrap_err().code, ErrorCode::Unavailable);
        assert_eq!(run(&mut app, Request::Remove { ids: ids.clone() }).unwrap_err().code, ErrorCode::Unavailable);
        assert_eq!(app.doc.as_ref().unwrap().session.pins().len(), 1);
    }

    #[test]
    fn removing_is_one_step_and_lets_go_of_the_selection() {
        let mut app = setup();
        let ids = place(&mut app, vec![pin_at(1, 10.0, 20.0, "A"), pin_at(2, 10.0, 20.0, "B")]);
        app.pins.selected = Some(ids[1].clone());
        assert!(run(&mut app, Request::Remove { ids: vec![ids[0].clone(), ids[0].clone()] }).is_err());
        let Reply::Removed { ids: removed } = run(&mut app, Request::Remove { ids: ids.clone() }).unwrap() else { panic!() };
        assert_eq!(removed, ids);
        assert!(app.doc.as_ref().unwrap().session.pins().is_empty() && app.pins.selected.is_none());
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert_eq!(app.doc.as_ref().unwrap().session.pins().len(), 2);
    }
}
