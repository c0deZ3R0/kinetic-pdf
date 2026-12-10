//! Generated-PDF checks for atomic clip placement, held completions and saved art.
//!
//! PATH: src/app/control/content_batch/tests.rs
//! CONSUMED BY: cargo test --lib app::control::content_batch
use super::*;
use api::content::{PlaceAt, Region, Reply as ContentReply, Request as Content};
use gpu_lines::lopdf::{dictionary, Document, Object, Stream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn setup() -> App {
    let (mut app, _) = crate::app::tests::app_with_a_document();
    let mut file = Document::with_version("1.7");
    let pages = file.new_object_id();
    let kids: Vec<Object> = (0..3).map(|_| {
        let stream = file.add_object(Stream::new(dictionary! {}, b"1 0 0 rg 20 20 20 20 re f 0 0 1 rg 112 112 6 6 re f".to_vec()));
        file.add_object(dictionary! { "Type"=>"Page", "Parent"=>pages, "Contents"=>stream, "MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()], "Resources"=>dictionary!{} }).into()
    }).collect();
    file.objects.insert(pages, Object::Dictionary(dictionary! { "Type"=>"Pages", "Kids"=>kids, "Count"=>3 }));
    let root = file.add_object(dictionary! { "Type"=>"Catalog", "Pages"=>pages });
    file.trailer.set("Root", root);
    let mut bytes = Vec::new();
    file.save_to(&mut bytes).unwrap();
    let doc = app.doc.as_mut().unwrap();
    doc.geometry.fill(Some(PageGeometry { rotation: 0, bounds: PdfBox { left: 0., bottom: 0., right: 200., top: 200. } }));
    doc.snapshot = crate::document::Snapshot::new(bytes);
    doc.measurements = MeasureRead::Ready;
    // Nonempty per-app clipboard; tests never read or modify the Windows clipboard.
    app.hold(crate::app::copying::Copied::clip(
        markup_model::ClipArt::new(vec![42], [1., 1.]),
        [20., 20.],
        [[0., 1.], [1., 1.], [1., 0.], [0., 0.]],
    ));
    app
}
fn unchanged_clipboard(app: &App) {
    let clip = app.clipboard_contents().unwrap();
    let crate::app::copying::Item::Measure(m) = &clip.items[0] else { panic!() };
    assert_eq!(m.extras.clip.as_ref().unwrap().pdf.as_slice(), [42]);
}
fn item(page: u32, dest: u32, offset: f32, at: [f32; 2]) -> Item {
    Item {
        page,
        region: Region::Rect(api::PdfRect { left: offset, bottom: offset, right: offset + 30., top: offset + 30. }),
        place_at: PlaceAt { page: dest, at: Some(at), ..Default::default() },
        layer: None,
    }
}
fn items() -> Vec<Item> {
    vec![item(1, 1, 15., [100., 100.]), item(1, 2, 15., [140., 100.]), item(1, 2, 90., [110., 60.])]
}
fn run(app: &mut App, request: Content) -> api::Result {
    let target = app.control_state().document;
    app.execute_control(api::Request { command: api::Command::Content { request }, target })
}
fn poll(app: &mut App, id: u64) -> api::Response {
    app.execute_control(api::Request { command: api::Command::PollOperation { id }, target: None }).unwrap()
}
fn advance_until(app: &mut App, ready: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !ready(app) {
        assert!(Instant::now() < end, "batch did not advance");
        app.advance_clip_batch();
        std::thread::yield_now();
    }
}
fn start(app: &mut App) -> u64 {
    run(app, Content::PlaceBatch { items: items() }).unwrap().operation.unwrap().id
}
fn placed(app: &mut App) -> Vec<Placed> {
    let id = start(app);
    assert!(poll(app, id).data.is_none());
    advance_until(app, |a| a.control.clip_batches.active.is_none());
    let done = poll(app, id);
    assert_eq!(done.operation.unwrap().status, api::OperationStatus::Complete);
    let Some(api::Data::Content(ContentReply::BatchPlaced { items })) = done.data else { panic!() };
    assert!(matches!(poll(app, id).data, Some(api::Data::Content(ContentReply::BatchPlaced { .. }))));
    items
}
#[test]
fn three_clips_repeat_a_source_return_bounds_and_undo_redo_together() {
    let mut app = setup();
    let rows = placed(&mut app);
    assert_eq!(rows.len(), 3);
    for (i, (row, expected)) in rows.iter().zip(items()).enumerate() {
        let [x, y] = expected.place_at.at.unwrap();
        assert_eq!((row.index, row.page), (i, expected.place_at.page));
        for (actual, want) in
            [row.bounds.left, row.bounds.bottom, row.bounds.right, row.bounds.top].into_iter().zip([x - 15., y - 15., x + 15., y + 15.])
        {
            assert!((actual - want).abs() < 0.01);
        }
    }
    let session = &mut app.doc.as_mut().unwrap().session;
    assert_eq!(session.measures().iter().count(), 3);
    assert!(session.undo());
    assert_eq!(session.measures().iter().count(), 0);
    assert!(session.redo());
    for row in rows {
        assert!(session.measures().get(markup_model::MarkupId::from_nm(&row.id).unwrap()).is_some());
    }
    unchanged_clipboard(&app);
}
#[test]
fn preflight_checks_last_destination_layers_and_both_geometry_budgets_before_capture() {
    let mut app = setup();
    for fault in ["destination", "layer", "count", "scale"] {
        let mut p = items();
        match fault {
            "destination" => p[2].place_at.page = 99,
            "layer" => p[2].layer = Some("missing".into()),
            "count" => p = vec![p[0].clone(); MAX_ITEMS + 1],
            _ => p[2].place_at.scale = Some(0.),
        }
        let e = run(&mut app, Content::PlaceBatch { items: p }).unwrap_err();
        if fault != "count" {
            assert!(e.message.starts_with("items[2]"), "{e:?}");
        }
        assert!(app.control.clip_batches.active.is_none() && app.control.clip_batches.worker.is_none());
    }
    let mut p = items();
    p[2].region = Region::Outline(vec![[1., 1.]; MAX_VERTICES]);
    assert!(run(&mut app, Content::PlaceBatch { items: p }).unwrap_err().message.contains("4000"));
    assert!(app.doc.as_ref().unwrap().session.measures().iter().next().is_none());
    unchanged_clipboard(&app);
}
#[test]
fn a_held_batch_has_no_partial_edits_on_cancel_timeout_target_or_permission_change() {
    for fault in ["cancel", "timeout", "document", "arrangement", "grant", "signature/edit", "bytes", "capture"] {
        let mut app = setup();
        let allow = Arc::new(AtomicBool::new(true));
        let grant = allow.clone();
        app.control.admission = Some(api::Admission::new(move || grant.load(Ordering::Acquire)));
        let id = start(&mut app);
        app.control.admission = None;
        advance_until(&mut app, |a| a.control.clip_batches.active.as_ref().unwrap().staged.len() == 1);
        assert_eq!(app.doc.as_ref().unwrap().session.measures().iter().count(), 0);
        match fault {
            "cancel" => {
                run(&mut app, Content::CancelBatch { id }).unwrap();
            }
            "timeout" => app.control.clip_batches.active.as_mut().unwrap().deadline = Instant::now(),
            "document" => app.doc.as_mut().unwrap().generation += 1,
            "arrangement" => {
                let a = &mut app.doc.as_mut().unwrap().arrange;
                a.insert_blank(0, [90., 90.]);
                assert!(a.undo());
            }
            "grant" => allow.store(false, Ordering::Release),
            "signature/edit" => app.doc.as_mut().unwrap().session.block_editing(true),
            "bytes" => app.control.clip_batches.active.as_mut().unwrap().bytes = MAX_ART_BYTES,
            "capture" => {
                let (send, receive) = mpsc::channel();
                send.send(Err("Capture failed".into())).unwrap();
                app.control.clip_batches.active.as_mut().unwrap().current.0 = receive;
            }
            _ => unreachable!(),
        }
        advance_until(&mut app, |a| a.control.clip_batches.active.is_none());
        let op = poll(&mut app, id).operation.unwrap();
        assert_eq!(op.status, api::OperationStatus::Failed, "{fault}");
        assert!(op.error.unwrap().message.starts_with("items[1]"), "{fault}");
        assert_eq!(app.doc.as_ref().unwrap().session.measures().iter().count(), 0);
        unchanged_clipboard(&app);
    }
    assert_eq!(retained(MAX_ART_BYTES - 1, 1).unwrap(), MAX_ART_BYTES);
    assert!(retained(usize::MAX, 1).is_err());
}

#[test]
fn explicit_layer_is_checked_and_batch_requires_a_target() {
    let mut app = setup();
    let command = api::Command::Content { request: Content::PlaceBatch { items: items() } };
    assert_eq!(app.execute_control(api::Request { command, target: None }).unwrap_err().code, ErrorCode::InvalidParameters);
    let doc = app.doc.as_mut().unwrap();
    let mut layers = doc.session.layers().clone();
    let layer = layers.add("Copies");
    layers.set_locked(layer, true);
    doc.session.apply(Command::SetLayers(layers.clone()));
    let mut p = items();
    p[2].layer = Some("Copies".into());
    assert!(run(&mut app, Content::PlaceBatch { items: p.clone() }).unwrap_err().message.starts_with("items[2]"));
    assert!(app.control.clip_batches.active.is_none());
    layers.set_locked(layer, false);
    app.doc.as_mut().unwrap().session.apply(Command::SetLayers(layers));
    run(&mut app, Content::PlaceBatch { items: p }).unwrap();
    assert_eq!(run(&mut app, Content::PlaceBatch { items: items() }).unwrap_err().code, ErrorCode::Busy);
    advance_until(&mut app, |a| a.control.clip_batches.active.is_none());
    assert_eq!(app.doc.as_ref().unwrap().session.measures().on_layer(layer).count(), 1);
}

#[test]
fn initial_capture_isolation_unsaved_pixels_and_editable_save_as() {
    use crate::protocol::{Reply as Event, Request as Work};
    let mut app = setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.pdf");
    let saved = dir.path().join("result.pdf");
    let doc = app.doc.as_mut().unwrap();
    let original = doc.snapshot.bytes().to_vec();
    doc.path = path.clone();
    std::fs::write(&path, &original).unwrap();
    let wanted = Arc::new(std::sync::Mutex::new(crate::worker::Wanted::default()));
    wanted.lock().unwrap().moving = true;
    let (tx, rx) = crate::worker::spawn(app.ctx.clone(), wanted, crate::pool::Helpers::none(), None);
    app.tx = tx.clone();
    tx.send(Work::Open { generation: 1, path: path.clone() }).unwrap();
    let next = || rx.recv_timeout(Duration::from_secs(10)).expect("worker reply");
    loop {
        match next() {
            Event::Opened { generation: 1, .. } => break,
            Event::OpenFailed { error, .. } | Event::Fatal(error) => panic!("{error}"),
            _ => (),
        }
    }
    let rows = placed(&mut app);
    for include in [true, false] {
        let op = app.control_render(2, None, None, Some(72.), include).unwrap();
        let image = loop {
            if let Event::AssistantRendered { id, result } = next() {
                assert_eq!(id, op.id);
                break result.unwrap();
            }
        };
        let mut png = png::Decoder::new(std::io::Cursor::new(image.png.as_ref())).read_info().unwrap();
        let mut rgb = vec![0; png.output_buffer_size().unwrap()];
        let info = png.next_frame(&mut rgb).unwrap();
        let pixel = |point| {
            let [x, y] = crate::raster::assistant::project(image.plan.pdf_to_pixel, point).map(|v| v.floor() as usize);
            &rgb[(y * info.width as usize + x) * 3..][..3]
        };
        assert_eq!(pixel([140., 100.]), if include { &[255, 0, 0] } else { &[255; 3] });
        // Source 3 overlaps the *destination* of clip 1; the camera never saw that new red clip.
        assert_eq!(pixel([105., 55.]), &[255; 3]);
        assert_eq!(pixel([120., 70.]), if include { &[0, 0, 255] } else { &[255; 3] });
        app.receive_assistant_render(op.id, Ok(image));
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let changes = app.doc.as_ref().unwrap().session.changes(String::new());
    tx.send(Work::SaveAs { generation: 1, path: saved.clone(), changes, arrangement: None, new_pages: Vec::new(), overwrite: false }).unwrap();
    loop {
        match next() {
            Event::Saved { .. } => break,
            Event::SaveFailed { error, .. } | Event::Fatal(error) => panic!("{error}"),
            _ => (),
        }
    }
    assert_eq!(std::fs::read(path).unwrap(), original, "Save As must leave the source unchanged");
    let read = pdf_io::read(&Document::load(&saved).unwrap());
    assert!(read.skipped.is_empty());
    assert_eq!(read.markups.len(), 3);
    let mut reopened = setup();
    reopened.doc.as_mut().unwrap().session.load_measures(read.markups);
    for row in rows {
        let id = markup_model::MarkupId::from_nm(&row.id).unwrap();
        let before = reopened.doc.as_ref().unwrap().session.measures().get(id).unwrap().clone();
        assert!(before.extras.clip.as_ref().unwrap().pdf.starts_with(b"%PDF"));
        let request = serde_json::from_value(
            serde_json::json!({"operation":"reshape","items":[{"id":row.id,"page":row.page,"change":{"type":"move","by":[2,1]}}]}),
        )
        .unwrap();
        reopened
            .execute_control(api::Request { target: reopened.control_state().document, command: api::Command::Markups { request } })
            .unwrap();
        let after = reopened.doc.as_ref().unwrap().session.measures().get(id).unwrap();
        assert_ne!(after.geometry, before.geometry);
        assert_eq!(after.extras.clip, before.extras.clip);
    }
}
