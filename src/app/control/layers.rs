//! Layers area - list, create, change, select, move and delete layers.
//!
//! Runs `control::layers::Request` on the UI thread through `layering`, the same
//! commands the Layers panel hands the Session, so each change is one undo step.
//! Hiding or locking a layer, or deleting it, lets go of what is picked out on it,
//! as the panel does. Writes need an editable document with its layers loaded.
//!
//! PATH: src/app/control/layers.rs
//! CONSUMED BY: src/app/control.rs (dispatch of `Command::Layers`), src/app/control/markups
//! (layer names in filters and edits)
use super::*;
use crate::control::layers::{self as contract, Placement, Reply, DEFAULT_LAYERS, MAX_LAYERS};
use crate::control::{text, Paging};
use crate::layering;
use markup_model::{LayerId, LayerStack, Place};

/// What an `update` changes. `colour: Some(None)` clears the colour.
struct LayerChange {
    name: Option<String>,
    visible: Option<bool>,
    locked: Option<bool>,
    colour: Option<Option<[f32; 3]>>,
}

impl LayerChange {
    fn is_empty(&self) -> bool {
        self.name.is_none() && self.visible.is_none() && self.locked.is_none() && self.colour.is_none()
    }

    /// Makes the change on a stack; false when the name cannot be used.
    fn apply(&self, layers: &mut LayerStack, id: LayerId) -> bool {
        let renamed = self.name.as_deref().is_none_or(|to| layers.rename(id, to));
        if let Some(on) = self.visible {
            layers.set_visible(id, on);
        }
        if let Some(on) = self.locked {
            layers.set_locked(id, on);
        }
        if let Some(colour) = self.colour {
            layers.set_colour(id, colour);
        }
        renamed
    }

    /// Whether it leaves the layer's markups out of reach, so they are let go.
    fn takes_away(&self) -> bool {
        self.visible == Some(false) || self.locked == Some(true)
    }
}

fn checked_colour(colour: [f32; 3]) -> Result<[f32; 3], Error> {
    if colour.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)) {
        Ok(colour)
    } else {
        Err(invalid("colour must be three numbers from 0 to 1"))
    }
}

impl App {
    /// A layer by id or path, as `list` gives them.
    pub(super) fn layer_by_name(&self, name: &str) -> Result<LayerId, Error> {
        let layers = self.control_document()?.session.layers();
        self.control_layer(name)
            .ok()
            .or_else(|| layers.by_path(name))
            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("No layer has id or path {name}; list layers to see them")))
    }

    pub(super) fn control_layers(&mut self, request: contract::Request) -> std::result::Result<api::Data, Error> {
        use contract::Request as R;
        let reply = match request {
            R::List { offset, limit } => self.list_layers(offset, limit)?,
            R::Create { name, parent, select } => self.create_layer(&name, parent.as_deref(), select)?,
            R::Update { layer, name, visible, locked, colour, clear_colour } => {
                let colour = match (colour, clear_colour) {
                    (Some(_), true) => return Err(invalid("Give colour or clear_colour, not both")),
                    (Some(colour), false) => Some(Some(checked_colour(colour)?)),
                    (None, true) => Some(None),
                    (None, false) => None,
                };
                self.update_layer(&layer, LayerChange { name, visible, locked, colour })?
            }
            R::Select { layer } => self.select_layer(&layer)?,
            R::Move { layer, to } => self.move_layer(&layer, to)?,
            R::Delete { layer, confirm } => self.delete_layer(&layer, confirm)?,
        };
        Ok(api::Data::Layers(reply))
    }

    fn list_layers(&mut self, offset: u32, limit: Option<u32>) -> Result<Reply, Error> {
        let limit = limit.unwrap_or(DEFAULT_LAYERS);
        if limit == 0 || limit > MAX_LAYERS {
            return Err(invalid(format!("limit must be between 1 and {MAX_LAYERS}")));
        }
        self.control_measurements_ready()?;
        let session = &self.control_document()?.session;
        let stack = session.layers();
        let rows = stack.top_first();
        let row = |at: usize| {
            let (layer, depth) = rows[at];
            let listed = contract::Layer {
                id: layer.id.to_nm(),
                name: layer.name.clone(),
                path: stack.path(layer.id),
                parent: layer.parent.map(|p| p.to_nm()),
                depth,
                visible: layer.visible,
                locked: layer.locked,
                colour: layer.colour,
                active: session.active_layer() == layer.id,
                markups: session.measures().on_layer(layer.id).count(),
                pins: session.pins().iter().filter(|pin| pin.layer == layer.id).count(),
            };
            (listed, 1)
        };
        let (layers, next_offset) = text::window(rows.len(), offset as usize, limit as usize, row)?;
        let total = rows.len();
        let note = next_offset.map(|end| text::continuation("list", "layers", offset as usize, end, total, "document"));
        let paging = Paging { total, offset: offset as usize, next_offset, truncated: next_offset.is_some(), note };
        Ok(Reply::Listed { layers, paging })
    }

    fn create_layer(&mut self, name: &str, parent: Option<&str>, select: bool) -> Result<Reply, Error> {
        checked_name(name)?;
        self.control_measurements()?;
        let parent = parent.map(|p| self.layer_by_name(p)).transpose()?;
        let session = &mut self.doc.as_mut().unwrap().session;
        let (command, id) = layering::add_in(session, parent, name);
        session.apply(command);
        if select {
            session.set_active_layer(id);
        }
        Ok(Reply::Created { id: id.to_nm() })
    }

    fn update_layer(&mut self, name: &str, change: LayerChange) -> Result<Reply, Error> {
        if change.is_empty() {
            return Err(invalid("Give at least one of name, visible, locked, colour or clear_colour"));
        }
        if let Some(rename) = &change.name {
            checked_name(rename)?;
        }
        self.control_measurements()?;
        let id = self.layer_by_name(name)?;
        let mut trial = self.control_document()?.session.layers().clone();
        if !change.apply(&mut trial, id) {
            return Err(invalid("That name cannot be used for a layer; give some text other than separators"));
        }
        let session = &mut self.doc.as_mut().unwrap().session;
        if let Some(command) = layering::edit(session, |layers| {
            change.apply(layers, id);
        }) {
            session.apply(command);
        }
        if change.takes_away() {
            self.unpick_layer(id);
        }
        Ok(Reply::Updated { id: id.to_nm() })
    }

    fn select_layer(&mut self, name: &str) -> Result<Reply, Error> {
        self.control_measurements()?;
        let id = self.layer_by_name(name)?;
        self.doc.as_mut().unwrap().session.set_active_layer(id);
        Ok(Reply::Selected { id: id.to_nm() })
    }

    fn move_layer(&mut self, name: &str, to: Placement) -> Result<Reply, Error> {
        self.control_measurements()?;
        let id = self.layer_by_name(name)?;
        let place = match to {
            Placement::Above(target) => Place::Above(self.layer_by_name(&target)?),
            Placement::Below(target) => Place::Below(self.layer_by_name(&target)?),
            Placement::Into(target) => Place::Into(self.layer_by_name(&target)?),
        };
        let session = &mut self.doc.as_mut().unwrap().session;
        let command = layering::edit(session, |layers| {
            layers.place(id, place);
        });
        let Some(command) = command else {
            return Err(invalid("The layer cannot go there: not into itself or a layer inside it, and the default layer stays at the top level"));
        };
        session.apply(command);
        if let Place::Into(folder) = place {
            self.layers_folded.remove(&folder);
        }
        Ok(Reply::Moved { id: id.to_nm() })
    }

    fn delete_layer(&mut self, name: &str, confirm: bool) -> Result<Reply, Error> {
        self.control_measurements()?;
        let id = self.layer_by_name(name)?;
        let session = &self.doc.as_ref().unwrap().session;
        let stack = session.layers();
        if id == LayerId::DEFAULT {
            return Err(invalid("The default layer cannot be deleted"));
        }
        let destination = stack.parent_of(id).unwrap_or(LayerId::DEFAULT);
        let moved_to = stack.path(destination);
        let markups = session.measures().on_layer(id).count();
        let pins = session.pins().iter().filter(|pin| pin.layer == id).count();
        if !confirm {
            let path = stack.path(id);
            let message = format!("Deleting {path} moves its {markups} markups and {pins} pins to {moved_to}; repeat with confirm: true");
            return Err(Error::new(ErrorCode::NeedsConfirmation, message));
        }
        let command = layering::remove(session, id).ok_or_else(|| invalid("This layer cannot be deleted"))?;
        self.doc.as_mut().unwrap().session.apply(command);
        self.unpick_layer(id);
        Ok(Reply::Deleted { id: id.to_nm(), markups, pins, moved_to })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app_with_a_document;
    use crate::control::layers::Request;

    fn setup() -> App {
        let (mut app, _) = app_with_a_document();
        app.doc.as_mut().unwrap().measurements = MeasureRead::Ready;
        app
    }

    fn run(app: &mut App, request: Request) -> Result<Reply, Error> {
        let target = app.control_state().document;
        let response = app.execute_control(api::Request { command: api::Command::Layers { request }, target })?;
        match response.data {
            Some(api::Data::Layers(reply)) => Ok(reply),
            other => panic!("not a layers reply: {other:?}"),
        }
    }

    fn create(app: &mut App, name: &str, parent: Option<&str>) -> String {
        let request = Request::Create { name: name.into(), parent: parent.map(Into::into), select: false };
        match run(app, request).unwrap() {
            Reply::Created { id } => id,
            other => panic!("not created: {other:?}"),
        }
    }

    fn listed(app: &mut App) -> Vec<contract::Layer> {
        match run(app, Request::List { offset: 0, limit: None }).unwrap() {
            Reply::Listed { layers, .. } => layers,
            other => panic!("not listed: {other:?}"),
        }
    }

    /// An update request, built with struct update syntax.
    #[derive(Default)]
    struct Change {
        name: Option<String>,
        visible: Option<bool>,
        locked: Option<bool>,
        colour: Option<[f32; 3]>,
    }

    impl Change {
        fn on(self, layer: &str) -> Request {
            let Change { name, visible, locked, colour } = self;
            Request::Update { layer: layer.into(), name, visible, locked, colour, clear_colour: false }
        }
    }

    fn update(layer: &str) -> Request {
        Change::default().on(layer)
    }

    fn line_on(app: &mut App, layer: LayerId) -> markup_model::MarkupId {
        let geometry = markup_model::Geometry::Line { a: markup_model::Pt::new(0.0, 0.0), b: markup_model::Pt::new(10.0, 0.0) };
        let mut line = markup_model::Markup::new(0, markup_model::MarkupKind::Line, geometry);
        line.layer = layer;
        let id = line.id;
        app.doc.as_mut().unwrap().session.apply(Command::AddMeasure(Box::new(line)));
        id
    }

    #[test]
    fn layers_are_created_inside_folders_listed_front_first_and_selected() {
        let mut app = setup();
        let site = create(&mut app, "Site", None);
        let walls = create(&mut app, "Walls", Some("Site"));
        let layers = listed(&mut app);
        assert_eq!(layers.iter().map(|l| l.path.as_str()).collect::<Vec<_>>(), ["Site", "Site/Walls", "Default"]);
        let row = layers.iter().find(|l| l.id == walls).unwrap();
        assert_eq!((row.parent.as_deref(), row.depth, row.markups), (Some(site.as_str()), 1, 0));
        create(&mut app, "Site", None);
        assert!(listed(&mut app).iter().any(|l| l.path == "Site 2"), "a taken name is numbered, not refused");
        assert!(matches!(run(&mut app, Request::Select { layer: "Site/Walls".into() }).unwrap(), Reply::Selected { .. }));
        assert!(listed(&mut app).iter().find(|l| l.id == walls).unwrap().active);
        assert_eq!(run(&mut app, Request::Select { layer: "Nowhere".into() }).unwrap_err().code, ErrorCode::NotFound);
        assert!(app.doc.as_mut().unwrap().session.undo(), "creating is an undoable edit");
    }

    #[test]
    fn an_update_is_one_step_and_hiding_lets_go_of_what_is_picked_out() {
        let mut app = setup();
        let id = create(&mut app, "Notes", None);
        let layer = LayerId::from_nm(&id).unwrap();
        let line = line_on(&mut app, layer);
        app.pick(&[crate::app::quantities::RowId::Measure(line)]);
        let change = Change { name: Some("Remarks".into()), visible: Some(false), colour: Some([0.2, 0.4, 0.6]), ..Change::default() }.on("Notes");
        run(&mut app, change).unwrap();
        let row = listed(&mut app).into_iter().find(|l| l.id == id).unwrap();
        assert_eq!((row.name.as_str(), row.visible, row.colour, row.markups), ("Remarks", false, Some([0.2, 0.4, 0.6]), 1));
        assert!(app.picked_rows().is_empty(), "nothing stays picked out on a hidden layer");
        assert!(app.doc.as_mut().unwrap().session.undo());
        let row = listed(&mut app).into_iter().find(|l| l.id == id).unwrap();
        assert_eq!((row.name.as_str(), row.visible, row.colour), ("Notes", true, None), "one step undoes every field");
        assert!(run(&mut app, update(&id)).is_err(), "an update needs a change");
        assert!(run(&mut app, Change { colour: Some([2.0, 0.0, 0.0]), ..Change::default() }.on(&id)).is_err());
        assert!(run(&mut app, Change { name: Some("   ".into()), ..Change::default() }.on(&id)).is_err());
    }

    #[test]
    fn moves_follow_the_panel_rules() {
        let mut app = setup();
        create(&mut app, "Outer", None);
        let inner = create(&mut app, "Inner", None);
        let into = |target: &str| Placement::Into(target.into());
        run(&mut app, Request::Move { layer: "Inner".into(), to: into("Outer") }).unwrap();
        assert!(listed(&mut app).iter().any(|l| l.id == inner && l.path == "Outer/Inner"));
        assert!(run(&mut app, Request::Move { layer: "Outer".into(), to: into("Outer/Inner") }).is_err(), "not into its own folder");
        assert!(run(&mut app, Request::Move { layer: "Default".into(), to: into("Outer") }).is_err(), "the default layer stays at the top");
        run(&mut app, Request::Move { layer: "Outer/Inner".into(), to: Placement::Below("Default".into()) }).unwrap();
        assert_eq!(listed(&mut app).last().unwrap().id, inner);
    }

    #[test]
    fn deleting_needs_confirmation_and_refiles_markups_as_the_panel_does() {
        let mut app = setup();
        let id = create(&mut app, "Temporary", None);
        let layer = LayerId::from_nm(&id).unwrap();
        let line = line_on(&mut app, layer);
        let delete = |confirm| Request::Delete { layer: "Temporary".into(), confirm };
        let asked = run(&mut app, delete(false)).unwrap_err();
        assert_eq!(asked.code, ErrorCode::NeedsConfirmation);
        assert!(asked.message.contains("1 markups and 0 pins to Default"), "{}", asked.message);
        let Reply::Deleted { markups, moved_to, .. } = run(&mut app, delete(true)).unwrap() else { panic!() };
        assert_eq!((markups, moved_to.as_str()), (1, "Default"));
        let session = &app.doc.as_ref().unwrap().session;
        assert_eq!(session.measures().get(line).unwrap().layer, LayerId::DEFAULT);
        assert!(app.doc.as_mut().unwrap().session.undo());
        assert_eq!(app.doc.as_ref().unwrap().session.measures().get(line).unwrap().layer, layer, "undo puts both back");
        let default = Request::Delete { layer: "Default".into(), confirm: true };
        assert_eq!(run(&mut app, default).unwrap_err().code, ErrorCode::InvalidParameters);
    }

    #[test]
    fn protected_documents_list_but_refuse_layer_edits() {
        let mut app = setup();
        app.doc.as_mut().unwrap().session.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
        assert!(run(&mut app, Request::List { offset: 0, limit: None }).is_ok());
        let create = Request::Create { name: "New".into(), parent: None, select: false };
        assert_eq!(run(&mut app, create).unwrap_err().code, ErrorCode::Busy);
        let no_target = app.execute_control(api::Request { command: api::Command::Layers { request: update("Default") }, target: None });
        assert_eq!(no_target.unwrap_err().code, ErrorCode::InvalidParameters);
    }
}
