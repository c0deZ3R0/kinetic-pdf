//! Property fidelity tests using generated items and the real markups dispatcher.
//!
//! PATH: src/app/control/markups/tests/property_cases.rs
//! CONSUMED BY: cargo test (markups area unit tests)
use super::*;
use crate::control::markups::LiveProperties;
use crate::domain::{AnnotKey, DrawStyle, Markup as Drawing, MarkupKind as DrawKind};
use markup_model::{HAlign, MarkupId};
use serde_json::{json, Value};

const WIDTH: &str = "settings.style.width";
const UNIT: &str = "settings.style.width_unit";
const STROKE: &str = "settings.style.stroke";
const FILL: &str = "settings.style.fill";
const ALIGN: &str = "settings.text.align";

fn fields(paths: &[&str]) -> Vec<String> { paths.iter().map(|p| (*p).to_owned()).collect() }

fn read(app: &mut App, ids: &[String], paths: &[&str]) -> Vec<LiveProperties> {
    let Reply::Properties { items } = run(app, Request::Properties { compact: false, ids: Some(ids.to_vec().into()), fields: fields(paths) }).unwrap() else { panic!() };
    items
}

fn one(app: &mut App, id: &str) -> LiveProperties { read(app, &[id.to_owned()], &[]).remove(0) }

fn copy(app: &mut App, source: &str, ids: &[String], paths: &[&str], validate_only: bool) -> Result<Reply, Error> {
    run(app, Request::CopyProperties { source: source.into(), ids: ids.to_vec().into(), fields: fields(paths), validate_only })
}

fn edit_path(app: &mut App, id: &str, path: &str, value: Value) -> Result<Reply, Error> {
    let mut patch = json!({"id":id});
    *slot(&mut patch, path) = value;
    run(app, Request::Edit { items: vec![serde_json::from_value(patch).unwrap()], validate_only: false })
}

fn slot<'a>(mut value: &'a mut Value, path: &str) -> &'a mut Value {
    for key in path.split('.') { value = &mut value[key]; }
    value
}

fn value<'a>(p: &'a LiveProperties, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(&p.values, |v, key| v.get(key))
}

fn legacy(app: &mut App, imported: bool) -> String {
    let points = if imported { vec![] } else { vec![[55., 55.], [80., 75.]] };
    let width = if imported { 0.0 } else { 3.25 };
    let bounds = if imported { CROP } else { crate::markup::bounds(DrawKind::Rectangle, &points, width) };
    let drawing = Drawing {
        key: imported.then_some(AnnotKey { page: 0, index: 0 }), page: 0, kind: DrawKind::Rectangle,
        points, bounds, color: [0.25, 0.5, 0.75], width, style: DrawStyle::default(),
        name: "Legacy".into(), comment: "Description".into(), author: "Author".into(),
    };
    let session = &mut app.doc.as_mut().unwrap().session;
    if imported {
        session.load(vec![], vec![drawing]);
        session.markups().iter().find(|entry| entry.markup.key.is_some()).unwrap().uid.to_string()
    } else {
        session.apply(Command::AddMarkup(drawing))[0].to_string()
    }
}

fn text(left: f32) -> Placement {
    Placement { label: "First paragraph\nAnother paragraph".into(), ..item("text.box", 1, points(&[[left, 100.], [left + 80., 180.]])) }
}

#[test]
fn each_advertised_writable_property_survives_read_edit_read() {
    let mut app = setup();
    let mut ids = place(&mut app, vec![item("measure.area", 1, square(70., 70., 30.)), text(120.), item("highlight", 1, points(&[[60., 60.], [80., 80.]]))]);
    ids.push(legacy(&mut app, false));
    let [area, _, _, older] = &ids[..] else { panic!() };
    for id in [area, older] { edit_path(&mut app, id, FILL, json!([0.25, 0.5, 0.75])).unwrap(); }
    let cases = [
        (STROKE, json!([0.125, 0.875, 0.5])), ("settings.style.opacity", json!(0.375)), (WIDTH, json!(2.625)),
        (UNIT, json!("ScreenPixels")), ("settings.style.dash", json!([3.25, 2.5])),
        (FILL, Value::Null), ("settings.style.fill_opacity", json!(0.625)), ("settings.style.pattern", json!("Cross")),
        ("settings.style.pattern_colour", json!([0.125, 0.5, 0.625])), ("settings.style.pattern_opacity", json!(0.75)),
        ("settings.style.pattern_size", json!(9.625)), (ALIGN, json!("Right")), ("settings.text.valign", json!("Bottom")),
        ("settings.text.padding", json!(2.625)), ("settings.text.fit", json!(false)),
        ("settings.text.format.tracking", json!(0.125)), ("settings.text.flow.line_spacing", json!(1.5)),
        ("settings.text.flow.indent", json!(12.0)), ("settings.text.flow.paragraph_spacing", json!(4.0)),
        ("settings.text.flow.list", json!("Bullets")),
        ("settings.style.gradient", json!({"radial":true, "angle":0.0, "centre":[0.5,0.5], "stops":[
            {"at":0.0, "colour":[1.0,0.0,0.0], "opacity":1.0}, {"at":1.0, "colour":[0.0,1.0,0.0], "opacity":0.0}
        ]})),
        ("depth_m", json!(0.125)), ("slope_degrees", json!(30.0)),
    ];
    let mut covered = std::collections::BTreeSet::new();
    for id in &ids {
        let before = one(&mut app, id);
        for path in &before.writable_fields {
            let (_, expected) = cases.iter().find(|(p, _)| *p == path).unwrap_or_else(|| panic!("no test value for {path}"));
            let expected = if path == FILL && value(&before, path) == Some(&Value::Null) { json!([0.125, 0.5, 0.625]) } else { expected.clone() };
            assert_ne!(value(&before, path), Some(&expected), "fixture must test a change: {id}: {path}");
            edit_path(&mut app, id, path, expected.clone()).unwrap();
            let actual = one(&mut app, id);
            let got = value(&actual, path).unwrap();
            if path == "slope_degrees" {
                assert!((got.as_f64().unwrap() - expected.as_f64().unwrap()).abs() < 1e-9);
            } else {
                assert_eq!(*got, expected, "{id}: {path}");
            }
            let mut only_that_field = before.values.clone();
            *slot(&mut only_that_field, path) = got.clone();
            assert_eq!(actual.values, only_that_field, "unrelated properties on {id} after editing {path}");
            undo(&mut app);
            assert_eq!(one(&mut app, id).values, before.values, "undo {id}: {path}");
            covered.insert(path.as_str().to_owned());
        }
    }
    assert_eq!(covered, cases.iter().map(|(path, _)| (*path).into()).collect());
}

#[test]
fn width_copies_require_matching_units_or_explicitly_transfer_to_a_native_item() {
    let mut app = setup();
    let old = legacy(&mut app, false);
    let second_old = legacy(&mut app, false);
    let [native] = place(&mut app, vec![item("measure.area", 1, square(100., 100., 30.))]).try_into().unwrap();
    edit_path(&mut app, &second_old, WIDTH, json!(5.5)).unwrap();
    let old_before = one(&mut app, &old);
    let native_before = measure(&app, &native);
    assert_eq!(value(&old_before, UNIT), Some(&json!("ScreenPixels")));
    assert!(old_before.supported_fields.contains(&UNIT.to_string()) && !old_before.writable_fields.contains(&UNIT.to_string()));
    for (from, to, paths) in [(&old, &native, &[WIDTH][..]), (&native, &old, &[WIDTH][..]), (&native, &old, &[WIDTH, UNIT][..])] {
        let error = copy(&mut app, from, std::slice::from_ref(to), paths, false).unwrap_err();
        assert!(error.message.contains("ScreenPixels") && error.message.contains("width"), "{}", error.message);
    }
    assert!(edit_path(&mut app, &old, UNIT, json!("Points")).unwrap_err().message.contains("ScreenPixels"));
    assert_eq!(measure(&app, &native), native_before);
    assert_eq!(one(&mut app, &old).values, old_before.values);

    copy(&mut app, &old, std::slice::from_ref(&second_old), &[WIDTH], false).unwrap();
    assert_eq!(value(&one(&mut app, &second_old), WIDTH), Some(&json!(3.25)));
    copy(&mut app, &old, std::slice::from_ref(&native), &[WIDTH, UNIT], false).unwrap();
    let native_after = one(&mut app, &native);
    assert_eq!(value(&native_after, WIDTH), Some(&json!(3.25)));
    assert_eq!(value(&native_after, UNIT), Some(&json!("ScreenPixels")));
    edit_path(&mut app, &native, WIDTH, json!(7.125)).unwrap();
    copy(&mut app, &native, std::slice::from_ref(&second_old), &[WIDTH], false).unwrap();
    assert_eq!(value(&one(&mut app, &second_old), WIDTH), Some(&json!(7.125)));
    assert_eq!(one(&mut app, &old).values, old_before.values);
}

#[test]
fn mixed_null_and_absent_are_distinct_and_mixed_destinations_accept_uniform_alignment() {
    let mut app = setup();
    let ids = place(&mut app, vec![text(100.), text(220.), item("measure.length", 1, points(&[[80., 80.], [150., 80.]]))]);
    let (source, dest, line) = (&ids[0], &ids[1], &ids[2]);
    let mut mixed = measure(&app, dest);
    let box_text = mixed.extras.text.as_mut().unwrap();
    box_text.paragraphs[1].align = HAlign::Right;
    box_text.paragraphs[1].runs[0].format.bold = true;
    app.doc.as_mut().unwrap().session.apply(Command::ChangeMeasure(Box::new(mixed.clone())));
    let readback = read(&mut app, &ids, &[ALIGN, FILL]);
    assert_eq!(value(&readback[0], FILL), Some(&Value::Null));
    assert_eq!(readback[1].mixed_fields, [ALIGN]);
    assert_eq!(value(&readback[1], ALIGN), None);
    assert!(readback[1].writable_fields.contains(&ALIGN.to_string()));
    assert_eq!(readback[2].absent_fields, [ALIGN, FILL]);
    assert_eq!(readback[2].values, json!({}));
    assert!(copy(&mut app, dest, std::slice::from_ref(source), &[ALIGN], false).unwrap_err().message.contains("mixed"));
    assert!(copy(&mut app, line, std::slice::from_ref(source), &[FILL], false).unwrap_err().message.contains("no live property"));
    assert!(run(&mut app, Request::Properties { compact: false, ids: Some(ids.clone().into()), fields: fields(&["settings.style"]) }).unwrap_err().message.contains("Unknown"));

    edit_path(&mut app, source, "settings.text.padding", json!(8.25)).unwrap();
    copy(&mut app, source, std::slice::from_ref(dest), &["settings.text.padding"], false).unwrap();
    mixed.extras.text.as_mut().unwrap().padding = 8.25;
    assert_eq!(measure(&app, dest), mixed, "alignment, runs and other fields must stay the same");

    // The source and destination's first paragraphs were both Left. Explicit
    // align still has to update the destination's second paragraph.
    copy(&mut app, source, std::slice::from_ref(dest), &[ALIGN], false).unwrap();
    mixed.extras.text.as_mut().unwrap().paragraphs[1].align = HAlign::Left;
    assert_eq!(measure(&app, dest), mixed);
    assert_eq!(value(&one(&mut app, dest), ALIGN), Some(&json!("Left")));
}

#[test]
fn one_item_failure_in_a_mixed_batch_never_edits_anything_and_one_undo_restores_success() {
    let mut app = setup();
    let older = legacy(&mut app, false);
    let imported = legacy(&mut app, true);
    let ids = place(&mut app, vec![item("measure.area", 1, square(70., 70., 30.)), text(100.), text(220.)]);
    let (source, open, locked) = (&ids[0], &ids[1], &ids[2]);
    let doc = app.doc.as_mut().unwrap();
    let mut layers = doc.session.layers().clone();
    let layer = layers.named_path("Locked");
    layers.set_locked(layer, true);
    doc.session.apply(Command::SetLayers(layers));
    let mut m = doc.session.measures().get(MarkupId::from_nm(locked).unwrap()).unwrap().clone();
    m.layer = layer;
    doc.session.apply(Command::ChangeMeasure(Box::new(m)));
    edit_path(&mut app, source, STROKE, json!([0.75, 0.125, 0.25])).unwrap();
    let imported_read = read(&mut app, std::slice::from_ref(&imported), &[STROKE, WIDTH, FILL]).remove(0);
    assert_eq!(imported_read.supported_fields, [STROKE]);
    assert_eq!(imported_read.absent_fields, [WIDTH, FILL]);
    assert!(imported_read.writable_fields.is_empty() && !imported_read.writable);
    assert!(one(&mut app, locked).writable_fields.is_empty());
    let copy_imported_width = copy(&mut app, &imported, std::slice::from_ref(open), &[WIDTH], false).unwrap_err();
    assert!(copy_imported_width.message.contains("no live property"));
    let before_source = measure(&app, source);
    let before_native = measure(&app, open);
    let legacy_row = |app: &App| app.doc.as_ref().unwrap().session.markup(older.parse().unwrap()).unwrap().markup.clone();
    let before_older = legacy_row(&app);
    let before_target = app.control_state().document;

    let dest = [open.clone(), older.clone(), locked.clone(), imported];
    let Reply::Validated { valid: false, items } = copy(&mut app, source, &dest, &[STROKE], true).unwrap() else { panic!() };
    assert_eq!(items.len(), 4);
    assert!(items[0].error.is_none() && items[1].error.is_none());
    assert!(items[2].error.as_deref().unwrap().contains("locked"));
    assert!(items[3].error.as_deref().unwrap().contains("file draws"));
    assert_eq!(copy(&mut app, source, &dest, &[STROKE], false).unwrap_err().code, ErrorCode::Unavailable);
    assert_eq!(app.control_state().document, before_target);
    assert_eq!(measure(&app, open), before_native);
    assert_eq!(legacy_row(&app), before_older);

    copy(&mut app, source, &dest[..2], &[STROKE], false).unwrap();
    let mut expect_native = before_native.clone();
    expect_native.style.stroke = before_source.style.stroke;
    let mut expect_older = before_older.clone();
    expect_older.color = before_source.style.stroke;
    assert_eq!(measure(&app, source), before_source);
    assert_eq!(measure(&app, open), expect_native);
    assert_eq!(legacy_row(&app), expect_older);
    undo(&mut app);
    assert_eq!(measure(&app, open), before_native);
    assert_eq!(legacy_row(&app), before_older);
    assert!(app.doc.as_mut().unwrap().session.redo());
    assert_eq!(measure(&app, open), expect_native);
    assert_eq!(legacy_row(&app), expect_older);
}
