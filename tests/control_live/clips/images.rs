//! Binary and JSON uploads, insert, crop, swap and save through the real broker and viewer.
//!
//! PATH: tests/control_live/clips/images.rs
//! CONSUMED BY: tests/control_live/clips.rs
use super::*;
use kinetic_pdf::control::{content::Reply as ContentReply, markups::Item as MarkupItem};
use serde_json::Value;

const CENTRE: [f64; 2] = [300.0, 370.0];
const IMAGE_REGION: PdfRect = PdfRect { left: 100.0, bottom: 160.0, right: 485.0, top: 480.0 };
const ART: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="64" viewBox="0 0 72 48">
<rect x="4" y="22" width="4" height="4" fill="#0000ff"/>
<rect x="64" y="22" width="4" height="4" fill="#ff0000"/>
<rect x="34" y="4" width="4" height="4" fill="#00ff00"/>
<rect x="34" y="40" width="4" height="4" fill="#ffff00"/>
<rect x="34" y="22" width="4" height="4" fill="#ff00ff"/>
</svg>"##;

fn wait_image(live: &mut Live, initial: &Value) -> Response {
    let id = initial["operation"]["id"].as_u64().expect("image operation id");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let response = live.call(Command::PollOperation { id }, false);
        if response.operation.as_ref().unwrap().status != OperationStatus::Pending { return response; }
        assert!(Instant::now() < deadline, "image operation never finished");
    }
}

fn image_edit(live: &mut Live, request: Value) -> String {
    let initial = tool(live, "kinetic_content", request);
    let response = wait_image(live, &initial);
    assert_eq!(response.operation.as_ref().unwrap().status, OperationStatus::Complete, "{:?}", response.operation);
    let Some(Data::Content(ContentReply::BatchPlaced { mut items })) = response.data else { panic!("missing placement receipt") };
    assert_eq!(items.len(), 1);
    let item = items.remove(0);
    assert_eq!((item.index, item.page), (0, 1));
    item.id
}

fn insert(image: Value, at: [f64; 2], width: f64, angle: Option<f64>) -> Value {
    json!({"operation":"insert_image","page":1,"image":image,"at":at,"width":width,"rotation":angle})
}

fn open(live: &mut Live, path: &std::path::Path) {
    let op = live.call(Command::Open { path: path.to_string_lossy().into_owned() }, false);
    live.wait(op);
    live.read(1, TextDetail::Lines, None);
}

fn render(live: &mut Live, unsaved: bool) -> (RenderRead, Vec<u8>) {
    let (_, meta, rgb) = image_result(&live.call_raw(Command::RenderPage {
        page: 1, region: Some(IMAGE_REGION), from_render: None, dpi: Some(72.0), include_unsaved: unsaved,
    }, true));
    (meta, rgb)
}

fn pixel(meta: &RenderRead, rgb: &[u8], [x, y]: [f64; 2]) -> [u8; 3] {
    let [a, b, c, d, e, f] = meta.pdf_to_pixel;
    let at = 3 * ((d * x + e * y + f).floor() as usize * meta.size_px[0] as usize + (a * x + b * y + c).floor() as usize);
    rgb[at..at + 3].try_into().unwrap()
}

fn listed(live: &mut Live, id: &str) -> MarkupItem {
    let reply = tool(live, "kinetic_read_markups", json!({"operation":"list","page":1,"vertices":true,"kinds":["clip"]}));
    let Data::Markups(MarkupsReply::Listed { items, .. }) = area_data(&reply) else { panic!("{reply}") };
    items.into_iter().find(|row| row.id == id).unwrap()
}

fn reshape(live: &mut Live, id: &str, change: Value) {
    tool(live, "kinetic_markups", json!({"operation":"reshape","items":[{"id":id,"page":1,"change":change}]}));
}

fn at_source(row: &MarkupItem, [x, y]: [f64; 2]) -> [f64; 2] {
    let [l, b, r, t] = row.crop.unwrap();
    let outer = &row.vertices.as_ref().unwrap()[0];
    [0, 1].map(|i| outer[0][i] + (outer[1][i] - outer[0][i]) * (x - l) / (r - l) + (outer[3][i] - outer[0][i]) * (y - b) / (t - b))
}

fn close(a: [f64; 2], b: [f64; 2]) {
    assert!(a.into_iter().zip(b).all(|(x, y)| (x-y).abs() < 1e-5), "{a:?} != {b:?}");
}

fn binary_chunk(live: &mut Live, meta: Value, bytes: &[u8]) -> Value {
    let url = live.server.url().replace("/mcp", "/image-chunk");
    let auth = live.auth.clone();
    std::thread::scope(|scope| {
        let job = scope.spawn(move || {
            let body = ureq::post(url.as_str()).header("Authorization", auth.as_str())
                .header("Content-Type", "application/octet-stream")
                .header("Kinetic-Upload", meta.to_string()).send(bytes).unwrap()
                .body_mut().read_to_string().unwrap();
            serde_json::from_str(&body).unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !job.is_finished() {
            assert!(Instant::now() < deadline, "binary transfer stalled");
            live.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        job.join().unwrap()
    })
}

pub(super) fn roundtrip(live: &mut Live, dir: &std::path::Path) {
    let source = dir.join("image-source.pdf");
    let saved = dir.join("image-result.pdf");
    let blank = common::build_pdf_with_first_page_content(&[90], &[Some([36., 30., 580., 750.])], &[], "q Q\n");
    std::fs::write(&source, blank).unwrap();
    open(live, &source);
    // A valid raster larger than the entire wire budget, but cheap to draw.
    let mut art = Vec::new();
    let mut encoder = png::Encoder::new(&mut art, 1024, 768);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.write_header().unwrap().write_image_data(&vec![128; 1024 * 768 * 3]).unwrap();
    assert!(art.len() > 2 * 1024 * 1024);
    let upload = |live: &mut Live, bytes: &[u8]| {
        let before = live.app.control_state().document;
        let mut id = None::<String>;
        let mut offset = 0;
        for chunk in bytes.chunks(1024 * 1024) {
            // Both transports must share one ordered transfer and single-use ID.
            let reply = if offset == 1024 * 1024 {
                tool(live, "kinetic_content", json!({"operation":"upload_image", "upload_id":id,
                    "offset":offset, "total_bytes":bytes.len(), "data_base64":BASE64_STANDARD.encode(chunk)}))
            } else {
                binary_chunk(live, json!({"target":before, "window_id":live.app.control_state().instance,
                    "offset":offset, "total_bytes":bytes.len(), "upload_id":id}), chunk)
            };
            let Data::Content(ContentReply::ImageUploaded { upload_id, next_offset, complete }) = area_data(&reply) else { panic!("{reply}") };
            offset += chunk.len();
            assert_eq!((next_offset, complete), (offset, offset == bytes.len()));
            id = Some(upload_id);
        }
        assert_eq!(live.app.control_state().document, before);
        json!({"format":"upload", "upload_id":id.unwrap()})
    };
    let raster = upload(live, &art);
    let clip = image_edit(live, insert(raster, CENTRE, 144., None));
    assert_eq!(listed(live, &clip).source_size, Some([768., 576.]));
    let vector = upload(live, ART.as_bytes());
    let replaced = image_edit(live, json!({"operation":"replace_image","id":clip,"image":vector}));
    assert_eq!(listed(live, &replaced).source_size, Some([72., 48.]));
    for _ in 0..2 { live.call(Command::Invoke { action: Action::Undo },true); }
    let stale = live.app.control_state().document;
    tool(live, "kinetic_layers", json!({"operation":"create","name":"Image imports","select":true}));
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header().unwrap().write_image_data(&[255,0,0,128]).unwrap();
    let png_id = image_edit(live, insert(json!({"format":"png","data_base64":BASE64_STANDARD.encode(png)}), [125.,190.], 24.0, None));
    assert_eq!(listed(live, &png_id).layer_path.as_deref(), Some("Image imports"));
    let jpeg = include_bytes!("../../fixtures/image_import/progressive.jpg");
    image_edit(live, insert(json!({"format":"jpeg","data_base64":BASE64_STANDARD.encode(jpeg)}), [450.,190.], 32.0, None));
    let id = image_edit(live, insert(json!({"format":"svg","text":ART}), CENTRE, 144.0, Some(90.0)));
    let original = listed(live, &id);
    assert_eq!(original.source_size, Some([72.0, 48.0]));
    assert_eq!(original.crop, Some([0.0, 0.0, 72.0, 48.0]));
    assert_eq!(original.clip_scale, Some(2.0));
    assert_eq!(original.clip_rotation_degrees, Some(90.0));
    close(at_source(&original, [36.0, 24.0]), CENTRE);
    let (meta, rgb) = render(live, true);
    let png = pixel(&meta, &rgb, [125.0, 190.0]);
    assert!(png[0] == 255 && (126..=129).contains(&png[1]) && png[1] == png[2], "{png:?}");
    let jpeg = pixel(&meta, &rgb, [450.0, 190.0]);
    assert!(jpeg[0] > 247 && jpeg[1] < 8 && jpeg[2] < 8, "{jpeg:?}");

    let mut crop = original.crop.unwrap();
    let landmarks = [[6.,24.],[36.,6.],[66.,24.],[36.,42.]];
    let colours = [[0,0,255],[255,255,0],[255,0,0],[0,255,0]];
    for edge in 0..4 {
        let pos = at_source(&original, landmarks[edge]);
        let (meta, rgb) = render(live, true);
        assert_eq!(pixel(&meta, &rgb, pos), colours[edge]);
        crop[edge] += if edge < 2 { 12.0 } else { -12.0 };
        reshape(live, &id, json!({"type":"set_crop","crop":crop}));
        let row = listed(live, &id);
        assert_eq!(row.crop, Some(crop));
        assert_eq!(row.clip_scale, Some(2.0));
        close(at_source(&row, landmarks[edge]), pos);
        let (meta, rgb) = render(live, true);
        assert_eq!(pixel(&meta, &rgb, pos), [255; 3]);
    }
    // Scale and absolute orientation changes use full source points, even while cropped.
    reshape(live, &id, json!({"type":"set_scale","scale":1.5,"about":CENTRE}));
    reshape(live, &id, json!({"type":"set_rotation","degrees":180,"about":CENTRE}));
    let before = listed(live, &id);
    assert_eq!((before.clip_scale, before.clip_rotation_degrees), (Some(1.5), Some(180.0)));
    assert_eq!(before.crop, Some(crop));
    close(at_source(&before, [36.,24.]), CENTRE);

    let new = ART.replace("width=\"96\"", "width=\"144\"").replace("viewBox=\"0 0 72 48\"", "viewBox=\"0 0 108 48\"")
        .replace("x=\"34\" y=\"22\"", "x=\"52\" y=\"22\"").replace("#ff00ff", "#00ffff");
    assert_eq!(image_edit(live, json!({"operation":"replace_image","id":id,"image":{"format":"svg","text":new}})), id);
    let after = listed(live, &id);
    assert_eq!(after.source_size, Some([108.,48.]));
    assert_eq!(after.crop, Some([6.,0.,102.,48.]));
    assert_eq!(after.clip_rotation_degrees, before.clip_rotation_degrees);
    assert_eq!(after.vertices, before.vertices);
    live.call(Command::Invoke { action: Action::Undo }, true);
    assert_eq!(listed(live, &id).crop, Some(crop));
    live.call(Command::Invoke { action: Action::Redo }, true);
    assert_eq!(listed(live, &id).source_size, Some([108.,48.]));
    // Keep the original cropped source for the save/reopen/reveal check.
    live.call(Command::Invoke { action: Action::Undo }, true);
    let cropped_pixels = render(live, true).1;

    let target = live.app.control_state().document;
    let raw = |l: &mut Live, target, request| l.rpc(json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"kinetic_content","arguments":{"target":target,"request":request}}}));
    for (using, image, reason) in [
        (target.clone(), json!({"format":"png","data_base64":"%%%"}), "data_base64"),
        (target.clone(), json!({"format":"png","data_base64":"cG5n"}), "does not match"),
        (stale, json!({"format":"svg","text":ART}), "stale_document"),
    ] {
        let failure = raw(live, using, insert(image, CENTRE, 144.0, None));
        assert!(failure.to_string().contains(reason), "{failure}");
        assert_eq!(live.app.control_state().document, target);
    }
    let unsupported = tool(live, "kinetic_content", insert(json!({"format":"svg","text":"<svg><text>not outlined</text></svg>"}), CENTRE, 144., None));
    let failed = wait_image(live, &unsupported).operation.unwrap();
    assert_eq!(failed.status, OperationStatus::Failed);
    assert!(failed.error.unwrap().message.contains("convert text to paths"));
    assert_eq!(live.app.control_state().document, target);
    assert_eq!(live.markups(1, None).len(), 3);
    let invalid_crop = live.rpc(json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"kinetic_markups","arguments":{"target":target,"request":{"operation":"reshape","items":[{"id":id,"page":1,"change":{"type":"set_crop","crop":[-1,0,72,48]}}]}}}}));
    assert!(invalid_crop.to_string().contains("within source_size"), "{invalid_crop}");
    let oversized = json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"kinetic_content","arguments":{"target":target,"request":insert(json!({"format":"svg","text":" ".repeat(kinetic_pdf::control::content::MAX_IMAGE_REQUEST_BYTES)}), CENTRE, 144.0, None)}}}).to_string();
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(10))).build().into();
    let response = agent.post(live.server.url())
        .header("Authorization", &live.auth).header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", "2025-11-25")
        .send(oversized.as_str()).unwrap();
    assert_eq!(response.status().as_u16(), 413);
    assert_eq!(live.app.control_state().document, target);

    let r = live.call(Command::SaveAs { path: saved.to_string_lossy().into_owned(), overwrite: false }, true);
    live.wait(r);
    open(live, &saved);
    assert_eq!(render(live, false).1, cropped_pixels);
    let row = listed(live, &id);
    assert_eq!(row.crop, Some(crop));
    let hidden = at_source(&row, landmarks[0]);
    let (meta, rgb) = render(live, false);
    assert_eq!(pixel(&meta, &rgb, hidden), [255;3]);
    reshape(live, &id, json!({"type":"set_crop","crop":[0,0,72,48]}));
    let (meta, rgb) = render(live, true);
    assert_eq!(pixel(&meta, &rgb, hidden), colours[0]);
    live.call(Command::Invoke { action: Action::Undo }, true);
    assert!(!live.app.control_state().dirty);
}
