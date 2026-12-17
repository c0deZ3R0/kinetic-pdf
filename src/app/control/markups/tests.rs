//! Tests for the markups area: operation guards, properties and undo.
//!
//! PATH: src/app/control/markups/tests.rs
//! CONSUMED BY: cargo test (unit tests of src/app/control/markups.rs and submodules)
#[path = "tests/property_cases.rs"]
mod property_cases;

use super::*;
use crate::app::tests::app_with_a_document;
use crate::app::tools::{ToolKey, Tools};
use crate::control::markups::{Anchor, Edit, GeometryChange, GroupBy, Placement, PresetRef, Request, Reshape};
use markup_model::{Geometry, Markup, MarkupKind as Kind, Pt};

const CROP: PdfBox = PdfBox { left: 30.0, bottom: 50.0, right: 430.0, top: 650.0 };

fn setup() -> App {
    let (mut app, _) = app_with_a_document();
    app.tools = Tools::default();
    let doc = app.doc.as_mut().unwrap();
    doc.measurements = MeasureRead::Ready;
    doc.geometry[0] = Some(PageGeometry { rotation: 0, bounds: CROP });
    doc.geometry[1] = Some(PageGeometry { rotation: 0, bounds: CROP });
    app
}

fn run(app: &mut App, request: Request) -> Result<Reply, Error> {
    let target = app.control_state().document;
    let response = app.execute_control(api::Request { command: api::Command::Markups { request }, target })?;
    match response.data {
        Some(api::Data::Markups(reply)) => Ok(reply),
        other => panic!("not a markups reply: {other:?}"),
    }
}

fn points(points: &[[f32; 2]]) -> Anchor {
    Anchor::PdfPoints { points: points.to_vec() }
}

fn item(kind: &str, page: u32, anchor: Anchor) -> Placement {
    Placement { settings: None, name: None, kind: Some(kind.into()), preset: None, page, anchor, label: String::new(), colour: None }
}

fn square(left: f32, bottom: f32, side: f32) -> Anchor {
    points(&[[left, bottom], [left + side, bottom], [left + side, bottom + side], [left, bottom + side]])
}

fn place(app: &mut App, items: Vec<Placement>) -> Vec<String> {
    match run(app, Request::Place { items, validate_only: false }).unwrap() {
        Reply::Placed { ids, .. } => ids,
        other => panic!("not placed: {other:?}"),
    }
}

#[test]
fn automation_fields_masters_mixed_rotations_detach_and_undo() {
    use markup_model::automation as model;
    let mut app = setup();
    app.doc.as_mut().unwrap().geometry[1] = Some(PageGeometry { rotation: 1, bounds: PdfBox { left: 20., bottom: 100., right: 620., top: 900. } });
    let mut text = item("text.markdown", 1, points(&[[50., 70.], [210., 140.]]));
    text.label = "{{Project}} {{page}}/{{pages}}".into();
    let id = place(&mut app, vec![text]).remove(0);
    let fields = |dry| Request::SetFields { ids: vec![id.clone()], values: [("Project".into(), "Road".into())].into(), reset: false, validate_only: dry };
    run(&mut app, fields(true)).unwrap();
    assert!(model::fields(&measure(&app, &id)).is_none());
    run(&mut app, fields(false)).unwrap();
    let master = |dry| Request::ApplyMaster { id: id.clone(), name: "Footer".into(), sheets: vec![2], detach: false, validate_only: dry };
    run(&mut app, master(true)).unwrap();
    assert_eq!(measures(&app), 1);
    let Reply::Edited { ids } = run(&mut app, master(false)).unwrap() else { panic!() };
    let copy = measure(&app, &ids[1]);
    let bounds = copy.geometry.bounds().unwrap();
    assert!((bounds.min.x - 530.).abs() < 0.01 && (bounds.min.y - 120.).abs() < 0.01, "{bounds:?}");
    assert_eq!(model::resolve(&copy, copy.extras.text.as_ref().unwrap(), 1, 2).unwrap().text(), "Road 2/2");
    let Reply::DocumentAutomation { values, bound, masters } = run(&mut app, Request::DocumentAutomation).unwrap() else { panic!() };
    assert_eq!(values["Project"], "Road");
    assert_eq!(bound.len(), 2);
    assert_eq!(masters["Footer"].len(), 2);
    run(&mut app, Request::SetFields { ids: vec![], values: Default::default(), reset: true, validate_only: false }).unwrap();
    assert_eq!(model::fields(&measure(&app, &ids[1])).unwrap()["Project"], "");
    undo(&mut app);
    run(&mut app, Request::ApplyMaster { id: ids[1].clone(), name: String::new(), sheets: vec![], detach: true, validate_only: false }).unwrap();
    assert!(model::master(&measure(&app, &ids[1])).is_none());
    undo(&mut app);
    assert_eq!(model::master(&measure(&app, &ids[1])), Some("Footer"));
    undo(&mut app);
    assert_eq!(measures(&app), 1);
}

fn measures(app: &App) -> usize {
    app.doc.as_ref().unwrap().session.measures().len()
}

fn measure(app: &App, id: &str) -> Markup {
    let id = markup_model::MarkupId::from_nm(id).unwrap();
    app.doc.as_ref().unwrap().session.measures().get(id).unwrap().clone()
}

fn undo(app: &mut App) {
    assert!(app.doc.as_mut().unwrap().session.undo());
}

fn listed(app: &mut App, request: Request) -> (Vec<contract::Item>, Option<Vec<contract::Total>>, crate::control::Paging) {
    match run(app, request).unwrap() {
        Reply::Listed { items, totals, paging, .. } => (items, totals, paging),
        other => panic!("not listed: {other:?}"),
    }
}

/// A list request, built with struct update syntax.
#[derive(Default)]
struct Query {
    page: Option<u32>,
    region: Option<api::PdfRect>,
    layer: Option<String>,
    kinds: Vec<String>,
    preset: Option<String>,
    label: Option<String>,
    vertices: bool,
    totals: Option<GroupBy>,
    offset: u32,
    limit: Option<u32>,
}

impl Query {
    fn request(self) -> Request {
        let Query { page, region, layer, kinds, preset, label, vertices, totals, offset, limit } = self;
        Request::List { page, region, layer, kinds, preset, label, vertices, totals, offset, limit }
    }
}

fn list_all() -> Request {
    Query::default().request()
}

fn save_preset(app: &mut App, name: &str, kind: &str, settings: serde_json::Value) -> PresetRef {
    app.control_save_preset(name.into(), "Tests".into(), kind.into(), Some(settings), false).unwrap();
    PresetRef { name: name.into(), group: "Tests".into() }
}

fn lock_active_layer(app: &mut App) {
    let doc = app.doc.as_mut().unwrap();
    let mut layers = doc.session.layers().clone();
    layers.set_locked(doc.session.active_layer(), true);
    doc.session.apply(Command::SetLayers(layers));
}

/* ------------------------------------------------------------------ *
 * Place
 * ------------------------------------------------------------------ */

#[test]
fn builtins_never_inherit_the_last_identity_in_preview_commit_or_place() {
    let mut app = setup();
    let key = ToolKey::from_stored("measure.area").unwrap();
    let mut settings = app.tools.settings(key);
    settings.defaults.name = "Previous job".into();
    settings.defaults.description = "Previous label".into();
    settings.style.width = 3.0;
    app.tools.set(key,settings);
    let anchor = square(60.0,70.0,10.0);
    let draft = preview(&mut app,"measure.area",anchor.clone());
    assert_eq!(draft.name, "");
    let Reply::Placed { names, .. } = commit(&mut app,&draft.id).unwrap() else { panic!() };
    assert_eq!(names, [""]);
    let r = Request::Place { items: vec![item("measure.area",1,anchor)], validate_only: false };
    let Reply::Placed { names, ids, .. } = run(&mut app,r).unwrap() else { panic!() };
    let shape = measure(&app,&ids[0]);
    assert_eq!((names, shape.meta.name, shape.meta.label,shape.style.width), (vec![String::new()],String::new(),String::new(),3.0));
    assert_eq!(app.tools.settings(key).defaults.name, "Previous job");
}

#[test]
fn current_selection_deletes_only_the_selected_row_and_undo_restores_it() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.area",1,square(60.,70.,20.)), item("measure.area",1,square(160.,170.,20.))]);
    run(&mut app, Request::Select { ids: vec![ids[1].clone()].into(), reveal: false }).unwrap();
    let delete = serde_json::from_value(serde_json::json!({"operation":"delete","ids":"current_selection"})).unwrap();
    let Reply::Deleted { ids: removed } = run(&mut app, delete).unwrap() else { panic!() };
    assert_eq!(removed, ids[1..]);
    assert_eq!(measure(&app, &ids[0]).id.to_nm(), ids[0]);
    undo(&mut app);
    assert_eq!(measures(&app), 2);
}

#[test]
fn inline_settings_and_name_are_one_guarded_placement() {
    let mut app = setup();
    let p = Placement { name: Some("Sample".into()), settings: Some(serde_json::json!({"style":{"width":7}})),
        ..item("measure.area", 1, square(60.,70.,20.)) };
    let bad = Placement { settings: Some(serde_json::json!({"unknown":true})), ..p.clone() };
    assert!(run(&mut app, Request::Place { items: vec![p.clone(), bad], validate_only: false }).is_err());
    assert_eq!(measures(&app), 0);
    let ids = place(&mut app, vec![p]);
    let shape = measure(&app, &ids[0]);
    assert_eq!((shape.meta.name.as_str(), shape.style.width), ("Sample", 7.));
    let projected = app.markup_properties(Some(ids.clone()), &["settings.style.width".into()], true).unwrap();
    let projected = serde_json::to_value(projected).unwrap();
    assert_eq!(projected["items"][0]["values"]["settings"]["style"]["width"], 7.0);
    assert!(projected["items"][0].get("supported_fields").is_none());
    let Reply::Properties { items } = app.markup_properties(Some(ids), &[], false).unwrap() else { panic!() };
    assert!(items[0].geometry_changes.iter().any(|c| c == "add_cutout"));
    assert!(!items[0].geometry_changes.iter().any(|c| c == "set_rotation"));
    undo(&mut app);
    assert_eq!(measures(&app), 0);
}

#[test]
fn replacement_validates_totals_and_restores_the_original_ids_in_one_undo() {
    let mut app = setup();
    let ids = place(&mut app,vec![item("measure.area",1,square(60.0,70.0,20.0))]);
    let split = |x| item("measure.area",1,points(&[[x,70.0],[x+10.0,70.0],[x+10.0,90.0],[x,90.0]]));
    let replace = |ids: Vec<String>, validate_only| Request::Replace { ids: ids.into(), items:vec![split(60.0),split(70.0)], validate_only };
    let before = app.control_state().document;
    let Reply::Replaced { ids: trial, old, new, .. } = run(&mut app,replace(ids.clone(),true)).unwrap() else { panic!() };
    assert!(trial.is_empty());
    assert_eq!((old.plan_area_pt2,new.plan_area_pt2),(400.0,400.0));
    assert_eq!(app.control_state().document,before);
    assert!(run(&mut app,replace(vec![ids[0].clone();2],false)).is_err());
    assert!(run(&mut app,Request::Replace { ids: ids.clone().into(), items:vec![item("measure.area",1,points(&[]))],validate_only:false }).is_err());
    assert_eq!(app.control_state().document,before);
    let Reply::Replaced { removed, ids: made, .. } = run(&mut app,replace(ids.clone(),false)).unwrap() else { panic!() };
    assert_eq!(removed,ids);
    assert_eq!((made.len(),measures(&app)),(2,2));
    undo(&mut app);
    assert_eq!(measure(&app,&ids[0]).id.to_nm(),ids[0]);
    assert_eq!(measures(&app),1);
    lock_active_layer(&mut app);
    assert!(run(&mut app,replace(ids,false)).is_err());
}

#[test]
fn a_mixed_batch_is_placed_as_one_undo_step_with_ids_in_order() {
    let mut app = setup();
    let slab = save_preset(&mut app, "Slab", "measure.area", serde_json::json!({"defaults": {"layer": "Pavement"}}));
    let area = Placement { settings: None, name: None, kind: None, preset: Some(slab), page: 1, anchor: square(100.0, 100.0, 50.0), label: "North".into(), colour: None };
    let items = vec![
        area,
        item("measure.count", 1, points(&[[60.0, 60.0], [70.0, 70.0]])),
        item("highlight", 2, points(&[[60.0, 60.0], [90.0, 80.0]])),
        Placement { label: "Gate".into(), ..item("pin", 1, points(&[[200.0, 300.0]])) },
    ];
    let ids = place(&mut app, items);
    assert_eq!(ids.len(), 4);
    let area = measure(&app, &ids[0]);
    assert_eq!((area.kind, area.meta.name.as_str(), area.meta.label.as_str()), (Kind::Area, "Slab", "North"));
    let doc = app.doc.as_ref().unwrap();
    assert_eq!(doc.session.layers().path(area.layer), "Pavement");
    assert_eq!(measure(&app, &ids[1]).kind, Kind::Count);
    let highlight: u64 = ids[2].parse().unwrap();
    assert_eq!(doc.session.highlight(highlight).unwrap().hl.page, 1);
    assert_eq!(doc.session.pins()[0].id, ids[3]);
    assert_eq!(doc.session.pins()[0].name, "Gate");
    undo(&mut app);
    let session = &app.doc.as_ref().unwrap().session;
    assert!(session.measures().is_empty() && session.highlights().is_empty() && session.pins().is_empty());
    assert!(session.layers().by_path("Pavement").is_none(), "the preset's new layer is part of the same step");
}

#[test]
fn a_bad_item_fails_the_whole_batch_and_validate_only_reports_every_item() {
    let mut app = setup();
    let bow_tie = points(&[[100.0, 100.0], [200.0, 200.0], [200.0, 100.0], [100.0, 200.0]]);
    let items = vec![
        item("measure.length", 1, points(&[[60.0, 60.0], [160.0, 60.0]])),
        item("measure.area", 1, bow_tie),
        item("measure.length", 1, points(&[[0.0, 0.0], [10.0, 10.0]])),
    ];
    let error = run(&mut app, Request::Place { items: items.clone(), validate_only: false }).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParameters);
    assert!(error.message.contains("2 of 3 items failed") && error.message.contains("Item 1: Area: the outline crosses itself"), "{}", error.message);
    assert_eq!(measures(&app), 0);
    let Reply::Validated { valid, items: checked } = run(&mut app, Request::Place { items, validate_only: true }).unwrap() else { panic!() };
    assert!(!valid);
    assert!(checked[0].error.is_none() && checked[1].error.is_some());
    assert!(checked[2].error.as_deref().unwrap().contains("outside the visible page"));
    assert_eq!(measures(&app), 0);
    assert!(!app.has_unsaved_work(), "validation never edits");
}

#[test]
fn placement_limits_layers_and_protection_are_enforced() {
    let mut app = setup();
    assert!(run(&mut app, Request::Place { items: Vec::new(), validate_only: false }).is_err());
    let too_many = vec![item("measure.count", 1, points(&[[60.0, 60.0]])); contract::MAX_BATCH + 1];
    assert!(run(&mut app, Request::Place { items: too_many, validate_only: false }).is_err());
    let dense: Vec<[f32; 2]> = (0..(contract::MAX_VERTICES as u32 + 1)).map(|i| [60.0 + (i % 300) as f32, 60.0]).collect();
    assert!(run(&mut app, Request::Place { items: vec![item("measure.count", 1, points(&dense))], validate_only: false }).is_err());
    lock_active_layer(&mut app);
    let error = run(&mut app, Request::Place { items: vec![item("draw.line", 1, points(&[[60.0, 60.0], [90.0, 90.0]]))], validate_only: false }).unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);
    let mut app = setup();
    app.doc.as_mut().unwrap().session.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
    let error = run(&mut app, Request::Place { items: vec![item("measure.count", 1, points(&[[60.0, 60.0]]))], validate_only: true }).unwrap_err();
    assert_eq!(error.code, ErrorCode::Busy);
    let no_target = app.execute_control(api::Request { command: api::Command::Markups { request: Request::Delete { ids: vec!["1".into()].into() } }, target: None });
    assert_eq!(no_target.unwrap_err().code, ErrorCode::InvalidParameters);
}

/* ------------------------------------------------------------------ *
 * Preview and commit
 * ------------------------------------------------------------------ */

fn preview(app: &mut App, kind: &str, anchor: Anchor) -> contract::Preview {
    let item = Placement { label: "Demo note".into(), ..item(kind, 1, anchor) };
    match run(app, Request::Preview { item }).unwrap() {
        Reply::Previewed { preview } => preview,
        other => panic!("not previewed: {other:?}"),
    }
}

fn commit(app: &mut App, id: &str) -> Result<Reply, Error> {
    run(app, Request::Commit { preview: id.into() })
}

#[test]
fn every_placeable_tool_commits_its_native_object() {
    let anchors = [[0.2, 0.2], [0.4, 0.4], [0.6, 0.2]];
    let tools = [
        ("measure.area", 3), ("measure.angle", 3), ("measure.count", 1), ("measure.polylength", 3), ("measure.radius", 2),
        ("measure.diameter", 2), ("measure.length", 2), ("text.box", 2), ("text.callout", 3), ("pin", 1),
    ];
    for (kind, n) in tools {
        let mut app = setup();
        let proposal = preview(&mut app, kind, Anchor::PageFractions { points: anchors[..n].to_vec() });
        assert!(!app.has_unsaved_work(), "preview must not edit");
        commit(&mut app, &proposal.id).unwrap();
        let session = &app.doc.as_ref().unwrap().session;
        if kind == "pin" {
            assert_eq!(session.pins()[0].name, "Demo note");
            continue;
        }
        let m = session.measures().iter().next().unwrap().0;
        assert_eq!(ToolKey::of_markup(m).unwrap().stored(), kind);
        if let Some(text) = &m.extras.text {
            assert_eq!(text.text(), "Demo note");
        }
    }
}

#[test]
fn a_self_crossing_area_is_refused_at_preview() {
    let mut app = setup();
    let bow_tie = Anchor::PageFractions { points: vec![[0.2, 0.2], [0.6, 0.6], [0.6, 0.2], [0.2, 0.6]] };
    let error = run(&mut app, Request::Preview { item: item("measure.area", 1, bow_tie) }).unwrap_err();
    assert!(error.message.contains("crosses"), "{}", error.message);
    assert!(app.control.draft.is_none());
}

#[test]
fn drawing_previews_commit_once_and_undo_on_every_rotation() {
    for rotation in 0..4 {
        for kind in ["draw.rectangle", "draw.ellipse", "draw.line", "draw.arrow", "draw.pen"] {
            let mut app = setup();
            app.doc.as_mut().unwrap().geometry[0].as_mut().unwrap().rotation = rotation;
            let proposal = preview(&mut app, kind, Anchor::PageFractions { points: vec![[0.2, 0.3], [0.8, 0.9]] });
            commit(&mut app, &proposal.id).unwrap();
            assert_eq!(app.doc.as_ref().unwrap().session.measures().iter().next().unwrap().0.meta.label, "Demo note");
            assert_eq!(commit(&mut app, &proposal.id).unwrap_err().code, ErrorCode::NotFound);
            let target = app.control_state().document;
            let command = api::Command::Invoke { action: api::Action::Undo };
            app.execute_control(api::Request { command, target }).unwrap();
            assert_eq!(measures(&app), 0);
            assert!(!app.has_unsaved_work());
        }
    }
}

#[test]
fn a_preview_paints_on_the_requested_duplicate_with_its_rotation() {
    for rotation in 0..4 {
        let mut app = setup();
        let doc = app.doc.as_mut().unwrap();
        doc.arrange.click(0, false, false);
        assert!(doc.arrange.duplicate());
        doc.arrange.rotate(rotation);
        let line = Placement { page: 2, ..item("draw.line", 2, Anchor::PageFractions { points: vec![[0.2, 0.3], [0.8, 0.9]] }) };
        run(&mut app, Request::Preview { item: line }).unwrap();
        // Only the duplicate is visible; the original has no screen rectangle.
        app.page_rects.clear();
        app.page_rects.insert(1, Rect::from_min_size(pos2(200.0, 100.0), vec2(600.0, 400.0)));
        app.viewer_rect = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let ctx = app.ctx.clone();
        let raw = egui::RawInput { screen_rect: Some(app.viewer_rect), ..Default::default() };
        let mut output = ctx.run_ui(raw, |_ui| app.paint_control_preview());
        output.textures_delta.clear();
        let painted = output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Path(path) if path.points.len() == 2 => Some(path.points.clone()),
            _ => None,
        });
        let painted = painted.expect("the preview must show on the duplicate");
        for (actual, expected) in painted.iter().zip([pos2(320.0, 220.0), pos2(680.0, 460.0)]) {
            assert!(actual.distance(expected) < 0.01, "rotation {rotation}: {actual:?} != {expected:?}");
        }
    }
}

#[test]
fn a_commit_restores_preset_layers_and_colours_together_on_undo_and_redo() {
    for existing in [false, true] {
        let mut app = setup();
        if existing {
            let doc = app.doc.as_mut().unwrap();
            let mut layers = doc.session.layers().clone();
            layers.named_path("Structure/Walls");
            doc.session.load_layers(layers);
        }
        let before = app.doc.as_ref().unwrap().session.layers().clone();
        let wall = save_preset(&mut app, "Wall", "draw.line", serde_json::json!({"defaults": {"layer": "Structure/Walls", "layer_colour": [0.2, 0.4, 0.6]}}));
        let item = Placement { settings: None, name: None, kind: Some("draw.line".into()), preset: Some(wall), page: 1, anchor: points(&[[60.0, 100.0], [200.0, 300.0]]), label: String::new(), colour: None };
        let Reply::Previewed { preview } = run(&mut app, Request::Preview { item }).unwrap() else { panic!() };
        commit(&mut app, &preview.id).unwrap();
        let session = &mut app.doc.as_mut().unwrap().session;
        let committed = session.layers().clone();
        let shape = session.measures().iter().next().unwrap().0;
        assert_eq!(committed.get(shape.layer).unwrap().colour, Some([0.2, 0.4, 0.6]));
        assert_ne!(committed, before);
        session.undo();
        assert_eq!(session.layers(), &before);
        assert!(session.measures().is_empty() && !session.is_dirty());
        session.redo();
        assert_eq!(session.layers(), &committed);
        assert_eq!(session.measures().len(), 1);
    }
}

#[test]
fn a_preview_freezes_preset_settings_and_a_locked_layer_refuses_commit() {
    let mut app = setup();
    let configure = |width: f64, replace| {
        let spec = api::workspace::SavePreset { name: "Demo line".into(), group: "Tests".into(), kind: "draw.line".into(), settings: Some(serde_json::json!({"style": {"width": width}})), replace };
        api::Command::Workspace { request: api::workspace::Request::SavePreset(spec) }
    };
    app.execute_control(api::Request { command: configure(9.0, false), target: None }).unwrap();
    let preset = PresetRef { name: "Demo line".into(), group: "Tests".into() };
    let line = Placement { settings: None, name: None, kind: None, preset: Some(preset), page: 1, anchor: points(&[[60.0, 100.0], [200.0, 300.0]]), label: String::new(), colour: None };
    let Reply::Previewed { preview: proposal } = run(&mut app, Request::Preview { item: line }).unwrap() else { panic!() };
    app.execute_control(api::Request { command: configure(3.0, true), target: None }).unwrap();
    commit(&mut app, &proposal.id).unwrap();
    assert_eq!(app.doc.as_ref().unwrap().session.measures().iter().next().unwrap().0.style.width, 9.0);
    lock_active_layer(&mut app);
    let proposal = preview(&mut app, "draw.rectangle", points(&[[60.0, 100.0], [200.0, 300.0]]));
    assert_eq!(commit(&mut app, &proposal.id).unwrap_err().code, ErrorCode::Unavailable);
    assert_eq!(measures(&app), 1);
    assert!(app.control.draft.is_some(), "a refused commit keeps the preview to retry");
}

#[test]
fn a_preview_needs_the_same_document_and_can_be_discarded() {
    let mut app = setup();
    let proposal = preview(&mut app, "draw.rectangle", points(&[[60.0, 100.0], [200.0, 300.0]]));
    app.doc.as_mut().unwrap().session.apply(Command::SetPageLabels(vec![Some("Changed".into()), None, None]));
    assert_eq!(commit(&mut app, &proposal.id).unwrap_err().code, ErrorCode::StaleDocument);
    assert_eq!(measures(&app), 0);
    assert!(matches!(run(&mut app, Request::Discard).unwrap(), Reply::Discarded));
    assert!(app.control.draft.is_none());
}

#[test]
fn text_quotes_anchor_highlights_and_invalid_shapes_never_edit() {
    let mut app = setup();
    let chars = "wall"
        .chars()
        .enumerate()
        .map(|(i, ch)| TextChar {
            ch,
            bounds: Some(PdfBox { left: 60.0 + i as f32 * 12.0, bottom: 100.0, right: 70.0 + i as f32 * 12.0, top: 120.0 }),
            ink_bounds: None,
        })
        .collect();
    app.doc.as_mut().unwrap().text.insert(0, chars);
    let quote = Anchor::Text { quote: "wall".into(), occurrence: 1 };
    let proposal = preview(&mut app, "highlight", quote.clone());
    assert!(!proposal.quads.is_empty());
    commit(&mut app, &proposal.id).unwrap();
    assert_eq!(app.doc.as_ref().unwrap().session.highlights().len(), 1);
    let refused = run(&mut app, Request::Preview { item: item("draw.line", 1, quote) }).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unsupported);
    let flat = run(&mut app, Request::Preview { item: item("draw.rectangle", 1, points(&[[60.0, 100.0], [60.0, 300.0]])) });
    assert_eq!(flat.unwrap_err().code, ErrorCode::InvalidParameters);
    assert_eq!(measures(&app), 0);
}

#[test]
fn a_highlight_from_two_corners_previews_as_its_band() {
    let mut app = setup();
    let proposal = preview(&mut app, "highlight", points(&[[90.0, 80.0], [60.0, 60.0]]));
    assert_eq!(proposal.quads, [api::PdfRect { left: 60.0, bottom: 60.0, right: 90.0, top: 80.0 }]);
    let Reply::Placed { ids, .. } = commit(&mut app, &proposal.id).unwrap() else { panic!() };
    let uid: u64 = ids[0].parse().unwrap();
    let quads = &app.doc.as_ref().unwrap().session.highlight(uid).unwrap().hl.quads;
    assert_eq!(quads[0], PdfBox { left: 60.0, bottom: 60.0, right: 90.0, top: 80.0 });
}

/* ------------------------------------------------------------------ *
 * List
 * ------------------------------------------------------------------ */

#[test]
fn align_and_distribute_validate_and_undo_by_id() {
    use contract::{Alignment::*, AlignReference::*};
    let mut app = setup();
    let ids = place(&mut app, [80., 115., 320.].map(|x| item("draw.rectangle", 1, points(&[[x, x], [x + 20., x + 20.]]))).to_vec());
    let request = |mode, reference, key_id, validate_only| Request::Align { ids: ids.clone().into(), page: 1, mode, reference, key_id, validate_only };
    let at = |app: &App, i: usize| measure(app, &ids[i]).geometry.bounds().unwrap().min;
    run(&mut app, request(DistributeHorizontal, Selection, None, true)).unwrap();
    assert_eq!(at(&app, 1).x, 115.);
    run(&mut app, request(DistributeHorizontal, Selection, None, false)).unwrap();
    assert!((at(&app, 1).x - 200.).abs() < 0.001);
    undo(&mut app);
    assert_eq!(at(&app, 1).x, 115.);
    run(&mut app, request(Top, Key, Some(ids[1].clone()), false)).unwrap();
    assert!((at(&app, 2).y - 115.).abs() < 0.001);
    assert!(run(&mut app, request(Left, Key, None, false)).is_err());
}

#[test]
fn markdown_report_preflight_inserts_editable_tables_and_undo_restores_the_document() {
    let mut app = setup();
    let original = app.doc.as_ref().unwrap().arrange.sheets().len();
    let source = format!("# Cover\n\n<!-- pagebreak -->\n\n| Item | Total |\n| --- | ---: |\n| {} | 452 |\n\n<div>literal</div>", "wrapped ".repeat(180));
    let request = |margin, validate_only| Request::MarkdownReport {
        source: source.clone(), size: Some([300., 240.]), margin: Some(margin), after: Some(1),
        theme: Some("Report".into()), css: None, validate_only,
    };
    assert!(run(&mut app, request(130., false)).is_err());
    let Reply::MarkdownReport { sheets, warnings, ids, .. } = run(&mut app, request(24., true)).unwrap() else { panic!() };
    assert_eq!(sheets[0], 2);
    assert!(sheets.len() > 2 && !warnings.is_empty() && ids.is_empty());
    assert_eq!(app.doc.as_ref().unwrap().arrange.sheets().len(), original);
    assert_eq!(measures(&app), 0);
    let Reply::MarkdownReport { sheets: actual, ids, .. } = run(&mut app, request(24., false)).unwrap() else { panic!() };
    assert_eq!(actual, sheets);
    assert_eq!(ids.len(), actual.len());
    let head = measure(&app, &ids[0]);
    assert_eq!(head.extras.text.as_ref().unwrap().text(), source);
    assert!(!stories::inspect(app.doc.as_ref().unwrap(), head.id).unwrap().overflow);
    app.undo(false);
    assert_eq!(measures(&app), 0);
    assert_eq!(app.doc.as_ref().unwrap().arrange.sheets().len(), original);
    assert!(app.undo_sheets(true));
    assert_eq!(measures(&app), ids.len());
}

#[test]
fn markdown_columns_share_source_and_respond_to_edits_resize_and_deletion() {
    let mut app = setup();
    let source = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
    let frame = |page, x, y, right, top, s: &str| Placement { label: s.into(), ..item("text.markdown", page, points(&[[x,y],[right,top]])) };
    let ids = place(&mut app, vec![frame(1,50.,500.,185.,566.,source), frame(1,195.,500.,330.,566.,""), frame(2,50.,200.,380.,590.,"")]);
    let link = |ids: Vec<String>, validate_only| Request::LinkMarkdown { ids, validate_only };
    assert!(run(&mut app, link(vec![ids[0].clone(),ids[2].clone(),ids[1].clone()], false)).is_err());
    assert!(run(&mut app, link(vec![ids[0].clone(),ids[0].clone()], false)).is_err());
    run(&mut app, link(ids.clone(), true)).unwrap();
    assert!(markup_model::story::link(&measure(&app, &ids[0])).is_none());
    run(&mut app, link(ids.clone(), false)).unwrap();
    let text = |app: &App, n: usize| -> String {
        let m = measure(app, &ids[n]);
        let laid = text_layout::markdown::linked(m.extras.text.as_ref().unwrap()).unwrap();
        laid.lines.iter().flat_map(|l| &l.words).map(|w| w.text.as_str()).collect()
    };
    let all = |app: &App| (0..3).map(|n| text(app, n)).collect::<String>();
    let before = text(&app, 1);
    assert_eq!(all(&app), source);
    let change = |source: &str| Request::Edit { items: vec![Edit { markdown_source: Some(source.into()), ..edit(&ids[0]) }], validate_only: false };
    run(&mut app, change(&format!("First paragraph.\n\n{source}"))).unwrap();
    assert_ne!(text(&app, 1), before);
    assert_eq!(all(&app), format!("First paragraph.{source}"));
    undo(&mut app);
    assert_eq!(text(&app, 1), before);
    let mut narrow = measure(&app, &ids[0]);
    let Geometry::Polygon { pts, .. } = &mut narrow.geometry else { panic!() };
    pts[1].x -= 70.; pts[2].x -= 70.;
    app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(narrow)));
    assert_ne!(text(&app, 1), before);
    assert_eq!(all(&app), source);
    undo(&mut app);
    assert_eq!(text(&app, 1), before);
    let forced = "Intro\n\n<!-- pagebreak -->\n\nFinal sheet";
    run(&mut app, change(forced)).unwrap();
    assert_eq!(text(&app, 1), "");
    assert_eq!(text(&app, 2), "Final sheet");
    let last = measure(&app, &ids[2]).id;
    app.edit_text(last);
    assert_eq!(app.text_editing.as_ref().unwrap().text, forced);
    app.finish_text_edit();
    run(&mut app, Request::Delete { ids: vec![ids[0].clone()].into() }).unwrap();
    assert_eq!(measure(&app, &ids[1]).extras.text.unwrap().text(), forced);
    undo(&mut app);
    assert_eq!(text(&app, 2), "Final sheet");
    run(&mut app, Request::UnlinkMarkdown { id: ids[2].clone(), validate_only: false }).unwrap();
    assert!(markup_model::story::link(&measure(&app, &ids[0])).is_none());
    assert_eq!(measure(&app, &ids[0]).extras.text.unwrap().text(), forced);
    undo(&mut app);
    assert_eq!(text(&app, 2), "Final sheet");
}

#[test]
fn markdown_continuation_dry_run_and_joint_page_undo() {
    let mut app = setup();
    let id = place(&mut app, vec![Placement { label: "Intro\n\n<!-- pagebreak -->\n\nTwo\n\n<!-- pagebreak -->\n\nThree".into(), ..item("text.markdown", 1, points(&[[70.,70.],[280.,210.]])) }]).remove(0);
    let flow = || Request::MarkdownFlow { id: id.clone() };
    let more = |validate_only| Request::ContinueMarkdown { id: id.clone(), size: Some([450.,650.]), margin: Some(42.), automatic: true, validate_only };
    let pages = |app: &App| app.doc.as_ref().unwrap().arrange.len();
    let initial = pages(&app);
    assert!(matches!(run(&mut app, flow()).unwrap(), Reply::MarkdownFlow { overflow: true, .. }));
    assert!(matches!(run(&mut app, more(true)).unwrap(), Reply::MarkdownFlow { new_pages: 2, .. }));
    assert_eq!(pages(&app), initial);
    run(&mut app, more(false)).unwrap();
    assert_eq!(pages(&app), initial+2);
    assert_eq!(measures(&app), 3);
    assert!(matches!(run(&mut app, flow()).unwrap(), Reply::MarkdownFlow { overflow: false, .. }));
    app.undo(false);
    assert_eq!(pages(&app), initial);
    assert_eq!(measures(&app), 1);
    assert!(app.undo_sheets(true));
    assert_eq!(pages(&app), initial+2);
    assert_eq!(measures(&app), 3);
    assert!(app.undo_sheets(false));
    assert_eq!(measures(&app), 1);
}

#[test]
fn markdown_themes_preflight_place_inherit_and_undo_atomically() {
    let mut app = setup();
    let Reply::Themes { themes, default } = run(&mut app, Request::ListThemes).unwrap() else { panic!() };
    assert_eq!(default, "Kinetic");
    assert!(themes.contains_key("Report"));
    let frame = Placement { label: "# Report".into(), ..item("text.markdown", 1, points(&[[70.,70.],[280.,210.]])) };
    let styled = Placement { settings: Some(serde_json::json!({"markdown_theme":{"name":"Report"}})), ..frame.clone() };
    assert!(matches!(run(&mut app, Request::MeasureText { item: styled.clone() }), Ok(Reply::TextMeasured { overflow: false, .. })));
    let ids = place(&mut app, vec![styled, Placement { page: 2, ..frame.clone() }]);
    let request = |css: &str, validate_only| Request::ApplyTheme { name: "Office".into(), css: Some(css.into()), ids: None, document: true, validate_only };
    let css = "h1 { color:#202060; font-size:17pt; }";
    let name = |app: &App, id: &str| measure(app, id).extras.text.unwrap().markdown_theme.unwrap().name;
    assert!(run(&mut app, request("@import 'file';", false)).is_err());
    run(&mut app, request(css, true)).unwrap();
    assert_eq!(name(&app, &ids[0]), "Report");
    run(&mut app, request(css, false)).unwrap();
    assert!(listed(&mut app, list_all()).0.iter().all(|i| i.markdown_theme.as_ref().unwrap().css == css));
    run(&mut app, Request::ApplyTheme { name: "Compact".into(), css: None, ids: Some(ids.clone().into()), document: false, validate_only: false }).unwrap();
    let next = place(&mut app, vec![frame]);
    assert_eq!(name(&app, &next[0]), "Office");
    undo(&mut app);
    undo(&mut app);
    assert!(ids.iter().all(|id| name(&app, id) == "Office"));
    undo(&mut app);
    assert_eq!(name(&app, &ids[0]), "Report");
    assert_eq!(name(&app, &ids[1]), "Kinetic");
}

#[test]
fn markdown_source_can_be_read_validated_and_changed_without_moving_its_box() {
    let mut app = setup();
    let frame = Placement { label: "# Before".into(), ..item("text.markdown", 1, points(&[[70.,70.],[280.,210.]])) };
    assert!(matches!(run(&mut app, Request::MeasureText { item: frame.clone() }), Ok(Reply::TextMeasured { overflow: false, .. })));
    assert_eq!(measures(&app), 0);
    let id = place(&mut app, vec![frame]).remove(0);
    let geometry = measure(&app, &id).geometry;
    assert_eq!(listed(&mut app, list_all()).0[0].tool.as_deref(), Some("text.markdown"));
    let request = |validate_only| Request::Edit { items: vec![Edit { markdown_source: Some("# After\n\n*Done*".into()), ..edit(&id) }], validate_only };
    run(&mut app, request(true)).unwrap();
    assert_eq!(listed(&mut app, list_all()).0[0].markdown_source.as_deref(), Some("# Before"));
    run(&mut app, request(false)).unwrap();
    assert_eq!(listed(&mut app, list_all()).0[0].markdown_source.as_deref(), Some("# After\n\n*Done*"));
    assert_eq!(measure(&app, &id).geometry, geometry);
    app.undo(false);
    assert_eq!(listed(&mut app, list_all()).0[0].markdown_source.as_deref(), Some("# Before"));
}

#[test]
fn listing_filters_measures_reports_problems_and_totals_by_preset() {
    let mut app = setup();
    run_ok(&mut app, api::Command::SetUnverifiedPageScale { page: 1, horizontal: 100.0, vertical: None });
    let slab = save_preset(&mut app, "Slab", "measure.area", serde_json::json!({}));
    let ids = place(&mut app, vec![
        Placement { settings: None, name: None, kind: None, preset: Some(slab.clone()), page: 1, anchor: square(100.0, 100.0, 72.0), label: "North bay".into(), colour: None },
        Placement { settings: None, name: None, kind: None, preset: Some(slab), page: 1, anchor: square(250.0, 100.0, 72.0), label: "South bay".into(), colour: None },
        item("measure.count", 1, points(&[[60.0, 60.0], [70.0, 70.0], [80.0, 80.0]])),
        item("measure.length", 2, points(&[[60.0, 60.0], [132.0, 60.0]])),
    ]);
    // A self-crossing area read from a file is listed with the panel's reason.
    let bow_tie = vec![Pt::new(100.0, 400.0), Pt::new(200.0, 500.0), Pt::new(200.0, 400.0), Pt::new(100.0, 500.0)];
    let crossed = Markup::new(0, Kind::Area, Geometry::Polygon { pts: bow_tie, holes: Vec::new() });
    app.doc.as_mut().unwrap().session.apply(Command::AddMeasure(Box::new(crossed)));

    let (all, _, paging) = listed(&mut app, list_all());
    assert_eq!((all.len(), paging.total, paging.truncated), (5, 5, false));
    let north = all.iter().find(|i| i.id == ids[0]).unwrap();
    let metres = 72.0 / 72.0 * 0.0254 * 100.0;
    assert!((north.quantities.area_m2.unwrap() - metres * metres).abs() < 1e-9);
    assert_eq!((north.kind.as_str(), north.tool.as_deref(), north.name.as_str()), ("area", Some("measure.area"), "Slab"));
    assert!(north.vertices.is_none() && north.problem.is_none());
    assert_eq!(all.iter().find(|i| i.id == ids[2]).unwrap().quantities.count, Some(3));
    assert!(all.iter().find(|i| i.id == ids[3]).unwrap().quantities.uncalibrated, "page 2 has no scale");
    let problem = all.iter().find_map(|i| i.problem.clone()).unwrap();
    assert!(problem.contains("crosses itself"));

    let filtered = Request::List {
        page: Some(1), region: None, layer: None, kinds: vec!["measure.area".into()], preset: Some("Slab".into()),
        label: Some("north".into()), vertices: true, totals: None, offset: 0, limit: None,
    };
    let (items, _, _) = listed(&mut app, filtered);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].vertices.as_ref().unwrap()[0].len(), 4);
    let in_region = Request::List {
        page: Some(1), region: Some(api::PdfRect { left: 240.0, bottom: 90.0, right: 260.0, top: 110.0 }), layer: None, kinds: Vec::new(),
        preset: None, label: None, vertices: false, totals: None, offset: 0, limit: None,
    };
    assert_eq!(listed(&mut app, in_region).0.iter().map(|i| i.id.clone()).collect::<Vec<_>>(), vec![ids[1].clone()]);

    let totals = Query { totals: Some(GroupBy::Preset), limit: Some(1), ..Query::default() }.request();
    let (page_one, totals, paging) = listed(&mut app, totals);
    assert_eq!((page_one.len(), paging.next_offset), (1, Some(1)));
    let totals = totals.unwrap();
    let slab = totals.iter().find(|t| t.group == "Slab").unwrap();
    assert_eq!((slab.included, slab.excluded), (2, 0));
    assert!((slab.area_m2 - 2.0 * metres * metres).abs() < 1e-9);
    let unnamed = totals.iter().find(|t| t.group == "Unnamed").unwrap();
    assert_eq!(unnamed.excluded, 2, "uncalibrated and invalid items are counted, not summed");
}

#[test]
fn listing_checks_its_filters() {
    let mut app = setup();
    let region_only = Query { region: Some(api::PdfRect { left: 0.0, bottom: 0.0, right: 1.0, top: 1.0 }), ..Query::default() }.request();
    assert!(run(&mut app, region_only).is_err());
    assert!(run(&mut app, Query { kinds: vec!["areaa".into()], ..Query::default() }.request()).is_err());
    assert!(run(&mut app, Query { kinds: vec!["box".into(), "draw.rectangle".into()], ..Query::default() }.request()).is_ok());
    assert_eq!(run(&mut app, Query { layer: Some("Nowhere".into()), ..Query::default() }.request()).unwrap_err().code, ErrorCode::NotFound);
    assert!(run(&mut app, Query { limit: Some(contract::MAX_ITEMS + 1), ..Query::default() }.request()).is_err());
    app.doc.as_mut().unwrap().session.set_signature_discovery(crate::domain::SignatureDiscovery::Present { count: 1 });
    assert!(run(&mut app, list_all()).is_ok(), "reads work on a protected document");
}

fn run_ok(app: &mut App, command: api::Command) {
    let target = app.control_state().document;
    app.execute_control(api::Request { command, target }).unwrap();
}

/* ------------------------------------------------------------------ *
 * Delete, edit, reshape, select
 * ------------------------------------------------------------------ */

#[test]
fn highlights_take_quads_from_the_reads_and_a_colour_of_their_own() {
    let mut app = setup();
    let band = api::PdfRect { left: 60.0, bottom: 100.0, right: 200.0, top: 112.0 };
    let quads = || Anchor::Quads { quads: vec![band] };
    let blue = Placement { label: "Checked".into(), colour: Some([0.0, 0.0, 1.0]), ..item("highlight", 1, quads()) };
    let ids = place(&mut app, vec![blue]);
    let session = &app.doc.as_ref().unwrap().session;
    let placed = &session.highlight(ids[0].parse().unwrap()).unwrap().hl;
    assert_eq!((placed.color, placed.comment.as_str(), placed.quads.len()), ([0.0, 0.0, 1.0], "Checked", 1));
    let refused = |app: &mut App, item| run(app, Request::Place { items: vec![item], validate_only: false }).unwrap_err().code;
    assert_eq!(refused(&mut app, item("draw.rectangle", 1, quads())), ErrorCode::Unsupported, "quads only anchor highlights");
    assert_eq!(refused(&mut app, Placement { colour: Some([2.0, 0.0, 0.0]), ..item("highlight", 1, quads()) }), ErrorCode::InvalidParameters);
    let off_page = Anchor::Quads { quads: vec![api::PdfRect { left: 0.0, bottom: 0.0, right: 20.0, top: 20.0 }] };
    assert_eq!(refused(&mut app, item("highlight", 1, off_page)), ErrorCode::InvalidParameters);
    let backwards = Anchor::Quads { quads: vec![api::PdfRect { left: 200.0, bottom: 100.0, right: 60.0, top: 112.0 }] };
    assert_eq!(refused(&mut app, item("highlight", 1, backwards)), ErrorCode::InvalidParameters);
}

#[test]
fn copied_items_go_on_the_clipboard_for_the_content_area_to_paste_on_another_page() {
    use crate::control::content::{PlaceAt, Request as Content};
    let mut app = setup();
    let ids = place(&mut app, vec![
        item("measure.area", 1, square(100.0, 100.0, 50.0)),
        item("measure.count", 1, points(&[[200.0, 200.0]])),
        item("highlight", 1, points(&[[100.0, 400.0], [200.0, 420.0]])),
        item("measure.count", 2, points(&[[200.0, 200.0]])),
    ]);
    let Reply::Copied { ids: copied } = run(&mut app, Request::Copy { ids: ids[..2].to_vec().into() }).unwrap() else { panic!() };
    assert_eq!(copied, ids[..2]);
    assert_eq!(measures(&app), 3, "copying is not an edit");
    let paste = Content::Paste { place_at: PlaceAt { page: 2, at: Some([300.0, 300.0]), ..Default::default() } };
    run_ok(&mut app, api::Command::Content { request: paste });
    let on_page_two = app.doc.as_ref().unwrap().session.measures().iter().filter(|(m, _)| m.page == 1).count();
    assert_eq!(on_page_two, 3, "both copies land on the second page");

    let refused = |app: &mut App, ids: Vec<String>| run(app, Request::Copy { ids: ids.into() }).unwrap_err().code;
    assert_eq!(refused(&mut app, vec![ids[2].clone()]), ErrorCode::Unsupported, "highlights follow their text");
    assert_eq!(refused(&mut app, vec![ids[0].clone(), ids[3].clone()]), ErrorCode::InvalidParameters, "one page at a time");
}

#[test]
fn grouping_by_selection_and_ungrouping_by_member_are_atomic() {
    let mut app = setup();
    let line = |page, y| item("draw.line", page, points(&[[60.0, y], [110.0, y]]));
    let ids = place(&mut app, vec![line(1, 100.0), line(1, 150.0), line(2, 200.0)]);
    assert!(run(&mut app, Request::Group { ids: ids.clone().into() }).is_err());
    let original = measure(&app, &ids[0]);
    run(&mut app, Request::Select { ids: ids[..2].to_vec().into(), reveal: false }).unwrap();
    let group: Request = serde_json::from_value(serde_json::json!({"operation":"group", "ids":"current_selection"})).unwrap();
    assert!(group.requires_target() && group.mutates());
    assert!(matches!(run(&mut app, group), Ok(Reply::Grouped { ids }) if ids.len() == 2));
    let grouped = measure(&app, &ids[0]);
    assert!(grouped.group_id.is_some());
    assert_eq!(grouped.group_id, measure(&app, &ids[1]).group_id);
    let ungroup = || Request::Ungroup { ids: vec![ids[1].clone()].into() };
    assert!(matches!(run(&mut app, ungroup()), Ok(Reply::Ungrouped { ids }) if ids.len() == 2));
    assert_eq!(measure(&app, &ids[0]), original);
    undo(&mut app);
    assert_eq!(measure(&app, &ids[0]), grouped);
    lock_active_layer(&mut app);
    assert!(run(&mut app, ungroup()).is_err());
    assert_eq!(measure(&app, &ids[0]), grouped);
}

#[test]
fn deleting_removes_measures_and_highlights_in_one_step_and_respects_locks() {
    let mut app = setup();
    let ids = place(&mut app, vec![
        item("measure.count", 1, points(&[[60.0, 60.0]])),
        item("highlight", 1, points(&[[60.0, 60.0], [90.0, 80.0]])),
    ]);
    assert_eq!(run(&mut app, Request::Delete { ids: vec!["KPDF-missing".into()].into() }).unwrap_err().code, ErrorCode::NotFound);
    assert!(run(&mut app, Request::Delete { ids: vec![ids[0].clone(), ids[0].clone()].into() }).is_err());
    let Reply::Deleted { ids: deleted } = run(&mut app, Request::Delete { ids: ids.clone().into() }).unwrap() else { panic!() };
    assert_eq!(deleted, ids);
    let session = &app.doc.as_ref().unwrap().session;
    assert!(session.measures().is_empty() && session.highlights().is_empty());
    undo(&mut app);
    assert_eq!(measures(&app), 1);
    assert_eq!(app.doc.as_ref().unwrap().session.highlights().len(), 1, "one step restores both");
    lock_active_layer(&mut app);
    assert_eq!(run(&mut app, Request::Delete { ids: vec![ids[0].clone()].into() }).unwrap_err().code, ErrorCode::Unavailable);
    assert_eq!(measures(&app), 1);
}

fn edit(id: &str) -> Edit {
    Edit { id: id.into(), preset: None, settings: None, markdown_source: None, label: None, name: None, author: None, item_code: None, layer: None, depth_m: None, slope_degrees: None }
}

#[test]
fn selective_copy_checks_every_destination_and_preserves_unrelated_markup_fields() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.area",1,square(70.,70.,30.)),
        item("draw.rectangle",1,points(&[[160.,100.],[210.,150.]])),
        item("draw.rectangle",1,points(&[[220.,100.],[270.,150.]])),
        item("measure.length",1,points(&[[300.,100.],[360.,100.]]))]);
    let settings=serde_json::json!({"style":{"fill":null,"fill_opacity":0.625}});
    run(&mut app,Request::Edit{items:vec![Edit{settings:Some(settings),..edit(&ids[0])}],validate_only:false}).unwrap();
    let clone_rows=|app:&App| ids.iter().map(|id| measure(app,id).clone()).collect::<Vec<_>>();
    let before=clone_rows(&app);
    let copy=|dest:&[String],dry| Request::CopyProperties{source:ids[0].clone(),ids:dest.to_vec().into(),fields:vec!["settings.style.fill".into(),"settings.style.fill_opacity".into()],validate_only:dry};
    assert!(run(&mut app,copy(&ids[1..],false)).is_err()); // last destination is a line
    run(&mut app,copy(&ids[1..3],true)).unwrap(); assert_eq!(before,clone_rows(&app));
    run(&mut app,copy(&ids[1..3],false)).unwrap();
    let mut expected=before.clone();
    for m in &mut expected[1..3] {m.style.fill=None; m.style.fill_opacity=0.625;}
    assert_eq!(expected,clone_rows(&app)); undo(&mut app); assert_eq!(before,clone_rows(&app));
    run(&mut app,Request::Select{ids:vec![ids[0].clone()].into(),reveal:false}).unwrap();
    let Reply::Properties{items}=run(&mut app,Request::Properties{ids:None,compact:false,fields:vec!["settings.style.fill".into()]}).unwrap() else {panic!()};
    assert_eq!(items.len(),1); assert_eq!(items[0].id,ids[0]); assert_eq!(items[0].values,serde_json::json!({"settings":{"style":{"fill":null}}}));
}

#[test]
fn edits_change_columns_depth_slope_layer_and_preset_as_one_step() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.area", 1, square(100.0, 100.0, 50.0)), item("measure.length", 1, points(&[[60.0, 60.0], [160.0, 60.0]]))]);
    let walls = {
        let doc = app.doc.as_mut().unwrap();
        let mut layers = doc.session.layers().clone();
        let id = layers.named_path("Walls");
        doc.session.apply(Command::SetLayers(layers));
        id
    };
    let red = save_preset(&mut app, "Red area", "measure.area", serde_json::json!({"style": {"stroke": [1, 0, 0]}}));
    let items = vec![
        Edit { preset: Some(red), label: Some("Kerb".into()), item_code: Some("A-120".into()), depth_m: Some(0.2), layer: Some("Walls".into()), ..edit(&ids[0]) },
        Edit { slope_degrees: Some(30.0), name: Some("Run".into()), ..edit(&ids[1]) },
    ];
    let Reply::Edited { ids: edited } = run(&mut app, Request::Edit { items, validate_only: false }).unwrap() else { panic!() };
    assert_eq!(edited, ids);
    let area = measure(&app, &ids[0]);
    assert_eq!((area.kind, area.extras.depth_m, area.layer), (Kind::Volume, Some(0.2), walls));
    assert_eq!((area.meta.name.as_str(), area.meta.label.as_str(), area.meta.item_code.as_deref()), ("Red area", "Kerb", Some("A-120")));
    assert_eq!(area.style.stroke, [1.0, 0.0, 0.0]);
    let run_length = measure(&app, &ids[1]);
    assert!((run_length.extras.slope.unwrap().degrees() - 30.0).abs() < 1e-9);
    undo(&mut app);
    let area = measure(&app, &ids[0]);
    assert_eq!((area.kind, area.extras.depth_m, area.meta.label.as_str()), (Kind::Area, None, ""));
    assert!(measure(&app, &ids[1]).extras.slope.is_none(), "one step undoes the whole batch");
}

#[test]
fn a_layer_move_that_needs_room_renumbers_only_that_page_in_the_same_undo_step() {
    use markup_model::{MarkupId, ZOrder};
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.length", 1, points(&[[60.0, 60.0], [160.0, 60.0]])), item("measure.length", 1, points(&[[60.0, 80.0], [160.0, 80.0]]))]);
    let ids: Vec<MarkupId> = ids.iter().map(|id| MarkupId::from_nm(id).unwrap()).collect();
    let line = |page| Markup::new(page, Kind::Length, Geometry::Line { a: Pt::new(10.0, 10.0), b: Pt::new(90.0, 10.0) });
    let (full, elsewhere, walls) = {
        let doc = app.doc.as_mut().unwrap();
        let mut layers = doc.session.layers().clone();
        let walls = layers.named_path("Walls");
        doc.session.apply(Command::SetLayers(layers));
        // Walls already holds markups at the very front of the range, on
        // this page and another.
        let (mut full, mut elsewhere) = (line(0), line(1));
        for m in [&mut full, &mut elsewhere] {
            m.layer = walls;
            m.extras.z = ZOrder(i64::MAX);
            doc.session.apply(Command::ChangeMeasure(Box::new(m.clone())));
        }
        (full.id, elsewhere.id, walls)
    };
    let z = |app: &App, id| app.doc.as_ref().unwrap().session.measures().get(id).unwrap().extras.z;
    let items = ids.iter().map(|id| Edit { layer: Some("Walls".into()), ..edit(&id.to_nm()) }).collect();
    run(&mut app, Request::Edit { items, validate_only: false }).unwrap();
    let session = &app.doc.as_ref().unwrap().session;
    let order: Vec<MarkupId> = session.measures().stacked(0, session.layers()).into_iter().filter(|m| m.layer == walls).map(|m| m.id).collect();
    assert_eq!(order, [full, ids[0], ids[1]], "in front, in their order");
    assert!(z(&app, full) < ZOrder(i64::MAX), "renumbered to make room");
    assert_eq!(z(&app, elsewhere), ZOrder(i64::MAX), "another page is left alone");
    undo(&mut app);
    assert_eq!(z(&app, full), ZOrder(i64::MAX), "one undo puts the renumbered one back too");
    assert!(ids.iter().all(|&id| app.doc.as_ref().unwrap().session.measures().get(id).unwrap().layer != walls));
}

#[test]
fn edits_are_checked_first_and_refuse_mismatched_presets_and_locked_layers() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.length", 1, points(&[[60.0, 60.0], [160.0, 60.0]]))]);
    let area_preset = save_preset(&mut app, "Area", "measure.area", serde_json::json!({}));
    let items = vec![Edit { label: Some("Fine".into()), ..edit(&ids[0]) }, Edit { preset: Some(area_preset), ..edit(&ids[0]) }];
    let Reply::Validated { valid, items: checked } = run(&mut app, Request::Edit { items: items.clone(), validate_only: true }).unwrap() else { panic!() };
    assert!(!valid && checked[0].error.is_none() && checked[1].error.is_some());
    assert!(run(&mut app, Request::Edit { items, validate_only: false }).is_err());
    assert_eq!(measure(&app, &ids[0]).meta.label, "", "nothing applied");
    assert!(run(&mut app, Request::Edit { items: vec![Edit { depth_m: Some(1.0), ..edit(&ids[0]) }], validate_only: false }).is_err());
    lock_active_layer(&mut app);
    let locked = run(&mut app, Request::Edit { items: vec![Edit { label: Some("x".into()), ..edit(&ids[0]) }], validate_only: false });
    assert_eq!(locked.unwrap_err().code, ErrorCode::Unavailable);
}

#[test]
fn explicitly_clearing_an_unknown_count_marker_removes_preserved_pdf_metadata() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.count", 1, points(&[[100.0, 100.0]]))]);
    let mut imported = measure(&app, &ids[0]);
    let key = b"CountMarker".to_vec();
    imported.extras.raw_kpdf.insert(key.clone(), markup_model::markup::RawValue::Integer(99));
    app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(imported)));
    let patch = |settings| Request::Edit { items: vec![Edit { settings: Some(settings), ..edit(&ids[0]) }], validate_only: false };
    run(&mut app, patch(serde_json::json!({"style": {"width": 2}}))).unwrap();
    assert!(measure(&app, &ids[0]).extras.raw_kpdf.contains_key(&key), "unrelated edits retain unknown artwork");
    run(&mut app, patch(serde_json::json!({"style": {"count_marker": null}}))).unwrap();
    assert!(!measure(&app, &ids[0]).extras.raw_kpdf.contains_key(&key));
    undo(&mut app);
    assert!(measure(&app, &ids[0]).extras.raw_kpdf.contains_key(&key));
}

#[test]
fn new_count_placement_normalizes_legacy_settings_and_rejects_invisible_marks() {
    let mut app = setup();
    let key = ToolKey::from_stored("measure.count").unwrap();
    let mut legacy = app.tools.settings(key);
    legacy.style.count_marker = None;
    let normalized = super::super::tools::configured_tool(key, legacy, None).unwrap();
    assert_eq!(normalized.style.count_marker, Some(markup_model::count::CountMarker::default()));

    let mut count = item("measure.count", 1, points(&[[100.0, 100.0]]));
    count.settings = Some(serde_json::json!({"style":{"count_marker": null, "width": 0}}));
    assert!(run(&mut app, Request::Preview { item: count.clone() }).is_err());
    assert!(run(&mut app, Request::Place { items: vec![count.clone()], validate_only: false }).is_err());
    assert_eq!(measures(&app), 0);
    count.settings = Some(serde_json::json!({"style":{"count_marker": null}}));
    let ids = place(&mut app, vec![count.clone()]);
    assert_eq!(measure(&app, &ids[0]).style.count_marker, Some(markup_model::count::CountMarker::default()));
    count.settings = Some(serde_json::json!({"style":{"count_marker":{"symbol":{"kind":"circle"}}, "fill":[0,0,1], "width":0}}));
    let ids = place(&mut app, vec![count]);
    assert_eq!(measure(&app, &ids[0]).style.width, 0.0, "a visible fill needs no stroke");
}

#[test]
fn count_preset_placement_and_restyle_keep_centres_quantities_and_undo() {
    let mut app = setup();
    let preset = save_preset(&mut app, "Targets", "measure.count", serde_json::json!({"style": {
        "count_marker": {"size_pt": 20, "symbol": {"kind": "diamond"}}, "width": 1.5
    }}));
    let ids = place(&mut app, vec![Placement {
        kind: None, preset: Some(preset), ..item("measure.count", 1, points(&[[100.0, 100.0], [150.0, 150.0]]))
    }]);
    let before = measure(&app, &ids[0]);
    assert_eq!(before.geometry, Geometry::Points { pts: vec![Pt::new(100.0, 100.0), Pt::new(150.0, 150.0)] });
    assert_eq!(markup_model::quantity::quantities(&before, None).unwrap().count, Some(2));
    run(&mut app, Request::Edit { items: vec![Edit { settings: Some(serde_json::json!({"style": {
        "count_marker": {"size_pt": 32, "symbol": {"kind": "circle"}}, "width": 3
    }})), ..edit(&ids[0]) }], validate_only: false }).unwrap();
    let after = measure(&app, &ids[0]);
    assert_eq!(after.geometry, before.geometry);
    assert_eq!(markup_model::quantity::quantities(&after, None).unwrap().count, Some(2));
    assert_eq!(after.style.count_marker.as_ref().unwrap().size_pt, 32.0);
    undo(&mut app);
    assert_eq!(measure(&app, &ids[0]).style, before.style);
    assert!(app.doc.as_mut().unwrap().session.redo());
    assert_eq!(measure(&app, &ids[0]).style, after.style);
    undo(&mut app);
    undo(&mut app);
    assert_eq!(measures(&app), 0);
}

#[test]
fn a_settings_patch_restyles_only_what_it_names_and_is_validated_as_presets_are() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.area", 1, square(100.0, 100.0, 50.0))]);
    let before = measure(&app, &ids[0]);
    let patch = |settings: serde_json::Value| Request::Edit { items: vec![Edit { settings: Some(settings), ..edit(&ids[0]) }], validate_only: false };
    run(&mut app, patch(serde_json::json!({}))).unwrap();
    assert_eq!(measure(&app, &ids[0]), before, "an empty patch changes nothing");
    run(&mut app, patch(serde_json::json!({"style": {"stroke": [0, 0, 1], "width": 2.5}}))).unwrap();
    let after = measure(&app, &ids[0]);
    assert_eq!((after.style.stroke, after.style.width), ([0.0, 0.0, 1.0], 2.5));
    assert_eq!((after.style.fill, after.geometry.clone(), after.meta.label.clone()), (before.style.fill, before.geometry.clone(), before.meta.label.clone()));
    for bad in [
        serde_json::json!({"style": {"widht": 3}}),
        serde_json::json!({"style": {"opacity": 2}}),
        serde_json::json!({"depth_m": 0.2}),
        serde_json::json!({"defaults": {"layer": "Walls"}}),
        serde_json::json!([1, 2]),
    ] {
        assert_eq!(run(&mut app, patch(bad)).unwrap_err().code, ErrorCode::InvalidParameters);
    }
    assert_eq!(measure(&app, &ids[0]), after, "refused patches change nothing");
    undo(&mut app);
    assert_eq!(measure(&app, &ids[0]).style.stroke, before.style.stroke);
}

#[test]
fn drawing_frames_capture_edit_rename_embed_publish_and_detach_without_cycles() {
    use markup_model::frames as model;
    use pdf_content::lopdf::Document;
    let mut app = setup();
    let page = pdf_io::markdown::Page::new("Existing page", [450.,680.], 32.).unwrap();
    app.doc.as_mut().unwrap().snapshot = crate::document::Snapshot::new(page.bytes().to_vec());
    let frame = item("draw.rectangle", 1, points(&[[60.,90.],[230.,210.]]));
    let line = item("draw.line", 1, points(&[[85.,105.],[185.,155.]]));
    let dest = item("draw.rectangle", 1, points(&[[230.,100.],[400.,220.]]));
    let mut report = item("text.markdown", 1, points(&[[60.,265.],[400.,595.]]));
    report.label = "# Detail\n\n![[Drawing.pdf#frame=Pit]]\n\nEnd".into();
    let ids = place(&mut app, vec![frame,line,dest,report]);
    let define = |name:&str, validate_only| Request::DefineFrame { id:ids[0].clone(),name:name.into(),validate_only };
    run(&mut app, define("Pit", true)).unwrap();
    assert!(model::names(&measure(&app, &ids[0])).next().is_none());
    run(&mut app, define("Pit", false)).unwrap();
    let refresh = |app: &mut App| {
        for _ in 0..500 {
            app.refresh_frames();
            if app.frames_ready() { return; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("frame did not become ready");
    };
    refresh(&mut app);
    let art = |app: &App| app.doc.as_ref().unwrap().session.frame_art.as_ref().unwrap()["Pit"].clone();
    let initial = art(&app);
    run(&mut app, Request::PlaceFrame { id: ids[2].clone(), name: "Pit".into(), validate_only:false }).unwrap();
    assert_eq!(model::source(&measure(&app,&ids[2])), Some(measure(&app,&ids[0]).id));
    refresh(&mut app);
    run(&mut app, define("New name", false)).unwrap();
    reshaped(&mut app, vec![reshape(&ids[1], GeometryChange::Replace { anchor: points(&[[90.,100.],[110.,200.]]) })]).unwrap();
    refresh(&mut app);
    assert_ne!(initial.id, art(&app).id);
    let Reply::DrawingFrames { ready, names, missing, .. } = run(&mut app, Request::DrawingFrames).unwrap() else { panic!() };
    assert!(ready && missing.is_empty(), "{missing:?}");
    assert_eq!(names["Pit"], names["New name"]);
    let changes = app.doc.as_ref().unwrap().session.changes(String::new());
    let refs: Vec<_> = changes.measures.written.iter().collect();
    let changes = pdf_io::write::Changes { markups:&refs, removed:&[], viewport_pages:&[], layers:None };
    let pdf = pdf_io::append(page.bytes().to_vec(), &markup_model::ScaleStore::default(), &changes, 1).unwrap();
    let reopened = Document::load_mem(&pdf).unwrap();
    let restored = pdf_io::read(&reopened);
    assert_eq!(restored.markups.iter().filter_map(model::source).count(), 1);
    assert!(reopened.objects.values().any(|o| o.as_stream().ok().is_some_and(|s| {
        let bytes = s.decompressed_content().unwrap_or_else(|_|s.content.clone());
        String::from_utf8_lossy(&bytes).contains("/View0 Do")
    })), "embedded drawing missing from the actual appearance");
    run(&mut app,Request::DetachFrame { id:ids[2].clone(),validate_only:false }).unwrap();
    assert!(model::source(&measure(&app,&ids[2])).is_none());
    undo(&mut app);
    assert!(model::source(&measure(&app,&ids[2])).is_some());
}

#[test]
fn scratchpad_anchor_is_an_explicit_bounded_opt_in_and_undoable() {
    let mut app = setup();
    let working = |x| Anchor::ScratchpadPoints { points: vec![[x,200.], [x+50.,250.]] };
    let id = place(&mut app, vec![item("draw.line", 1, working(-120.))]).remove(0);
    let before = measure(&app, &id).geometry;
    let replace = |anchor| reshape(&id, GeometryChange::Replace { anchor });
    assert!(reshaped(&mut app, vec![replace(working(-2_000_000.))]).is_err());
    let below = Anchor::ScratchpadPoints { points: vec![[40., 0.], [90., 20.]] };
    assert!(reshaped(&mut app, vec![replace(points(&[[40., 0.], [90., 20.]]))]).is_err());
    reshaped(&mut app, vec![replace(below)]).unwrap();
    assert_eq!(measure(&app, &id).geometry.bounds().unwrap().min.y, 0.);
    undo(&mut app);
    assert_eq!(measure(&app, &id).geometry, before);
    reshaped(&mut app, vec![replace(working(-4000.))]).unwrap();
    undo(&mut app);
    assert!(reshaped(&mut app, vec![replace(points(&[[-160.,200.],[-110.,250.]]))]).is_err());
    reshaped(&mut app, vec![replace(working(15.))]).unwrap();
    assert_ne!(measure(&app, &id).geometry, before);
    undo(&mut app);
    assert_eq!(measure(&app, &id).geometry, before);
}

fn reshape(id: &str, change: GeometryChange) -> Reshape {
    Reshape { id: id.into(), page: 1, change }
}

fn reshaped(app: &mut App, items: Vec<Reshape>) -> Result<Reply, Error> {
    run(app, Request::Reshape { items, validate_only: false })
}

#[test]
fn reshapes_move_replace_cut_out_and_count_with_placement_rules() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.area", 1, square(100.0, 100.0, 100.0)), item("measure.count", 1, points(&[[60.0, 60.0]]))]);
    let cutout = GeometryChange::AddCutout { anchor: square(120.0, 120.0, 20.0) };
    let marks = GeometryChange::AddMarks { anchor: points(&[[70.0, 70.0], [80.0, 80.0]]) };
    reshaped(&mut app, vec![reshape(&ids[0], cutout), reshape(&ids[1], marks)]).unwrap();
    let Geometry::Polygon { holes, .. } = measure(&app, &ids[0]).geometry else { panic!() };
    assert_eq!(holes.len(), 1);
    let Geometry::Points { pts } = measure(&app, &ids[1]).geometry else { panic!() };
    assert_eq!(pts.len(), 3);

    reshaped(&mut app, vec![reshape(&ids[0], GeometryChange::Replace { anchor: square(110.0, 110.0, 80.0) })]).unwrap();
    let Geometry::Polygon { pts, holes } = measure(&app, &ids[0]).geometry else { panic!() };
    assert_eq!((pts[0], holes.len()), (Pt::new(110.0, 110.0), 1), "the outline changes and the cutout stays");
    let outside_cutout = GeometryChange::Replace { anchor: square(300.0, 300.0, 50.0) };
    let error = reshaped(&mut app, vec![reshape(&ids[0], outside_cutout)]).unwrap_err();
    assert!(error.message.contains("cutout 1"), "{}", error.message);

    reshaped(&mut app, vec![reshape(&ids[0], GeometryChange::Move { by: [10.0, 5.0] })]).unwrap();
    let Geometry::Polygon { pts, .. } = measure(&app, &ids[0]).geometry else { panic!() };
    assert_eq!(pts[0], Pt::new(120.0, 115.0));
    let off_page = reshaped(&mut app, vec![reshape(&ids[0], GeometryChange::Move { by: [1000.0, 0.0] })]);
    assert!(off_page.unwrap_err().message.contains("off the visible page"));
    reshaped(&mut app, vec![reshape(&ids[0], GeometryChange::RemoveCutout { number: 1 })]).unwrap();
    assert!(reshaped(&mut app, vec![reshape(&ids[0], GeometryChange::RemoveCutout { number: 1 })]).is_err());
    assert!(reshaped(&mut app, vec![reshape(&ids[1], GeometryChange::RemoveCutout { number: 1 })]).is_err());
    assert!(reshaped(&mut app, vec![Reshape { page: 2, ..reshape(&ids[0], GeometryChange::Move { by: [1.0, 1.0] }) }]).is_err());
    undo(&mut app);
    let Geometry::Polygon { holes, .. } = measure(&app, &ids[0]).geometry else { panic!() };
    assert_eq!(holes.len(), 1, "undo restores the cutout");
}

#[test]
fn selecting_picks_items_for_the_user_and_skips_locked_layers() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.count", 1, points(&[[60.0, 60.0]])), item("measure.count", 1, points(&[[90.0, 90.0]]))]);
    let before = app.control_state().document;
    let Reply::Selected { ids: picked } = run(&mut app, Request::Select { ids: ids.clone().into(), reveal: true }).unwrap() else { panic!() };
    assert_eq!(picked, ids);
    assert_eq!(app.control_state().document, before, "selection is not an edit");
    lock_active_layer(&mut app);
    let Reply::Selected { ids: picked } = run(&mut app, Request::Select { ids: ids.into(), reveal: false }).unwrap() else { panic!() };
    assert!(picked.is_empty());
}

/* ------------------------------------------------------------------ *
 * Quantities table
 * ------------------------------------------------------------------ */

#[test]
fn the_quantities_table_is_read_and_exported_without_overwriting() {
    let mut app = setup();
    let ids = place(&mut app, vec![item("measure.count", 1, points(&[[60.0, 60.0], [70.0, 70.0]]))]);
    let Reply::Quantities { rows, paging } = run(&mut app, Request::Quantities { offset: 0, limit: None }).unwrap() else { panic!() };
    assert_eq!((rows.len(), paging.total), (1, 1));
    assert_eq!((rows[0].id.as_str(), rows[0].quantities.count, rows[0].page), (ids[0].as_str(), Some(2), Some(1)));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("takeoff.csv");
    let export = |overwrite| Request::ExportCsv { path: path.to_string_lossy().into_owned(), overwrite };
    let Reply::Exported { rows, .. } = run(&mut app, export(false)).unwrap() else { panic!() };
    assert_eq!(rows, 1);
    assert!(std::fs::read_to_string(&path).unwrap().contains("Count"));
    assert_eq!(run(&mut app, export(false)).unwrap_err().code, ErrorCode::NeedsConfirmation);
    assert!(run(&mut app, export(true)).is_ok());
    let relative = Request::ExportCsv { path: "takeoff.csv".into(), overwrite: true };
    assert_eq!(run(&mut app, relative).unwrap_err().code, ErrorCode::InvalidParameters);
}
