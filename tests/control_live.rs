//! Live MCP roundtrip - real HTTP -> bounded app queue -> egui UI -> PDF worker -> saved PDF.
//!
//! Also checks that positions returned by reads (text lines, search quads,
//! annotation bounds) land back on the same text when placed as highlight quads,
//! on a rotated page whose crop box is offset from the origin, and that text
//! beyond a crop box cutting through a line is never offered as placeable.
//! Blank-page text checks compare unsaved and reopened appearances.
//! Renders arrive as native MCP images and feed pixel anchors for markup placement.
//! Independent checks gate setting a rotated sheet's two scales before Save As and reopen.
//! Takeoff runs from the sheet's own fills (vectors, with what is painted on top
//! taken away) to placed areas, replacement with a matched count, undo, totals and an unsaved render,
//! with one write each for layers, sheets and pins, a copy pasted elsewhere, and
//! workspace preferences and presets; an erase, a cut put down elsewhere and a
//! clip image, the erase checked again after saving and reopening. Every MCP
//! tool the server lists is called at least once over HTTP.
//!
//! PATH: tests/control_live.rs
//! CONSUMED BY: cargo test (one test per process: it redirects APPDATA/LOCALAPPDATA)
#![cfg(all(windows, feature = "mcp"))]
mod common;
#[path = "control_live/clips.rs"]
mod clips;
use base64::{Engine, prelude::BASE64_STANDARD};
use eframe::{egui, App as _};
use kinetic_pdf::{
    app::App,
    control::{text::TextLayer, Action, Command, Data, OperationStatus, PdfRect, RenderRead, RenderRegion, Request, Response, TextDetail},
    control::markups::{Anchor, Placement, Reply as MarkupsReply, Request as Markups},
    control::sheets,
    mcp::Server,
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

struct Live {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
    server: Server,
    auth: String,
    clock: f64,
    /// Every tool called over HTTP, to check each listed tool is exercised.
    called: std::collections::BTreeSet<String>,
}
impl Live {
    fn tick(&mut self) {
        self.frame_with(Vec::new());
    }
    fn frame_with(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.clock += 0.02;
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                time: Some(self.clock),
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| app.ui(ui, frame),
        );
        output.textures_delta.clear();
        output
    }
    fn click_label(&mut self, label: &str) {
        fn labels(shape: egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().into(), t.pos + 0.5 * t.galley.size())),
                egui::Shape::Vec(shapes) => shapes.into_iter().for_each(|s| labels(s, out)),
                _ => {}
            }
        }
        let mut painted = Vec::new();
        let pos = (0..6).find_map(|_| {
            painted.clear();
            for s in self.frame_with(Vec::new()).shapes { labels(s.shape, &mut painted); }
            painted.iter().find(|(text, _)| text == label).map(|(_, pos)| *pos)
        }).unwrap_or_else(|| panic!("Button not visible: {label}; painted labels: {painted:?}"));
        for pressed in [true, false] {
            self.frame_with(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
    fn rpc(&mut self, request: serde_json::Value) -> serde_json::Value {
        if request["method"] == "tools/call" {
            self.called.insert(request["params"]["name"].as_str().unwrap().to_owned());
        }
        let url = self.server.url().to_string();
        let auth = self.auth.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let body = request.to_string();
            let response = ureq::post(&url)
                .header("Authorization", &auth)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-11-25")
                .send(body.as_str())
                .unwrap()
                .body_mut()
                .read_to_string()
                .unwrap();
            tx.send(serde_json::from_str::<serde_json::Value>(&response).unwrap())
                .unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.tick();
            if let Ok(result) = rx.try_recv() {
                return result;
            }
            assert!(Instant::now() < deadline, "HTTP request never completed");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn call_raw(&mut self, command: Command, targeted: bool) -> serde_json::Value {
        let target = targeted.then(|| self.app.control_state().document).flatten();
        let request = Request { command, target };
        let mut result = self.rpc(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"kinetic_control","arguments":request}}));
        let result = result["result"].take();
        assert_ne!(result["isError"], true, "{}", result["structuredContent"]);
        result
    }
    fn call(&mut self, command: Command, targeted: bool) -> Response {
        serde_json::from_value(self.call_raw(command, targeted)["structuredContent"].take()).unwrap()
    }
    fn wait(&mut self, response: Response) {
        let Some(mut operation) = response.operation else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while operation.status == OperationStatus::Pending {
            assert!(
                Instant::now() < deadline,
                "Worker operation never completed"
            );
            operation = self
                .call(Command::PollOperation { id: operation.id }, false)
                .operation
                .unwrap();
        }
        assert_eq!(
            operation.status,
            OperationStatus::Complete,
            "{:?}",
            operation.error
        );
    }
    fn read(&mut self, page: u32, detail: TextDetail, region: Option<PdfRect>) -> kinetic_pdf::control::text::TextRead {
        let command = || Command::ReadText { page, detail, region, offset: 0, limit: None };
        let first = self.call(command(), true);
        self.wait(first);
        let Some(Data::Text(read)) = self.call(command(), true).data else {
            panic!("missing text")
        };
        read
    }
    fn highlight(&mut self, page: u32, quads: Vec<PdfRect>, comment: &str) -> String {
        let ids = self.place(vec![highlight_at(page, quads, comment)]).expect("placed highlight");
        ids[0].clone()
    }
    /// Places `items` with markups `place`: their ids, or the refusal.
    fn place(&mut self, items: Vec<Placement>) -> Result<Vec<String>, serde_json::Value> {
        let request = Request { command: Command::Markups { request: Markups::Place { items, validate_only: false } }, target: self.app.control_state().document };
        let mut reply = self.rpc(serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"kinetic_control","arguments":request}}));
        let content = reply["result"]["structuredContent"].take();
        match serde_json::from_value::<Response>(content.clone()) {
            Ok(Response { data: Some(Data::Markups(MarkupsReply::Placed { ids, .. })), .. }) => Ok(ids),
            _ => Err(content),
        }
    }
    /// What markups `list` shows on `page`, optionally in `region`.
    fn markups(&mut self, page: u32, region: Option<PdfRect>) -> Vec<kinetic_pdf::control::markups::Item> {
        let list = Markups::List { page: Some(page), region, layer: None, kinds: Vec::new(), preset: None, label: None, vertices: false, totals: None, offset: 0, limit: None };
        let Some(Data::Markups(MarkupsReply::Listed { items, .. })) = self.call(Command::Markups { request: list }, true).data else {
            panic!("missing markups")
        };
        items
    }
    fn search(&mut self, query: &str) -> Vec<kinetic_pdf::control::SearchResult> {
        let search = self.call(Command::Find { query: query.into() }, true);
        self.wait(search);
        let Some(Data::Search { results, complete, paging }) = self.call(Command::SearchResults { offset: 0, limit: None }, true).data else {
            panic!("missing search")
        };
        assert!(complete && !paging.truncated);
        results
    }
    fn bounds_of(&mut self, id: &str) -> PdfRect {
        let items = self.markups(1, None);
        items.into_iter().find(|a| a.id == id).and_then(|a| a.bounds).expect("listed highlight with bounds")
    }
}

/// A highlight placement over `quads` with a note, in a light blue.
fn highlight_at(page: u32, quads: Vec<PdfRect>, note: &str) -> Placement {
    Placement { name: None, settings: None, kind: Some("highlight".into()), preset: None, page, anchor: Anchor::Quads { quads }, label: note.into(), colour: Some([0.2, 0.8, 1.0]) }
}

fn inside(inner: &PdfRect, outer: &PdfRect) -> bool {
    inner.left >= outer.left && inner.right <= outer.right && inner.bottom >= outer.bottom && inner.top <= outer.top
}

/// Positions from read_text and search results go straight back into
/// highlight quads and cover exactly the text they came from; text outside the
/// crop box is readable but never offered as a place to highlight.
fn positions_round_trip_into_highlights(live: &mut Live) {
    live.call(Command::GoToPage { page: 1 }, true);
    // Geometry is read with the text, so the first positioned read has it.
    let lines = live.read(1, TextDetail::Lines, None);
    let crop = PdfRect { left: 36.0, bottom: 30.0, right: 580.0, top: 750.0 };
    assert_eq!(lines.page_bounds, Some(crop), "crop offsets are reported, not a rotated or origin-based box");
    assert_eq!(lines.text_layer, TextLayer::Selectable);
    assert_eq!(lines.total, 10); // eight fixture lines plus two dimension labels
    let line = lines.lines.iter().find(|l| l.text == "Page 1 line 3 with some words on it").expect("line 3").clone();
    assert!(line.id.starts_with("p1-l"));
    let bounds = line.bounds.expect("visible line");
    // Text is laid out along user-space x even though the page displays turned 90 degrees.
    assert!(bounds.right - bounds.left > 150.0 && bounds.top - bounds.bottom < 20.0);
    assert!(bounds.bottom < 680.0 && bounds.top > 680.0, "{bounds:?}");
    assert!(inside(&bounds, &crop));

    let words = live.read(1, TextDetail::Words, Some(bounds));
    assert_eq!(words.lines.len(), 1, "{:?}", words.lines);
    assert_eq!(words.lines[0].id, line.id, "ids do not depend on the region");
    let words: Vec<_> = words.lines[0].words.as_ref().unwrap().iter().map(|w| w.text.as_str()).collect();
    assert_eq!(words, ["Page", "1", "line", "3", "with", "some", "words", "on", "it"]);

    let id = live.highlight(1, vec![bounds], "line roundtrip");
    assert_eq!(live.bounds_of(&id), bounds);
    assert_eq!(live.read(1, TextDetail::Text, Some(bounds)).text, line.text);

    let results = live.search("line 3");
    let hit = results.iter().find(|r| r.page == Some(1)).expect("hit on page 1");
    assert_eq!(hit.quads.len(), 1);
    let id = live.highlight(1, hit.quads.clone(), "search roundtrip");
    let found = live.bounds_of(&id);
    assert_eq!(found, hit.quads[0]);
    assert!(inside(&found, &bounds));
    assert_eq!(live.read(1, TextDetail::Text, Some(found)).text, "line 3");

    // Page 2's crop ends at x=120, part way through "line".
    let narrow = PdfRect { left: 36.0, bottom: 30.0, right: 120.0, top: 750.0 };
    let cut = live.read(2, TextDetail::Words, None);
    assert_eq!(cut.page_bounds, Some(narrow));
    let cut_line = cut.lines.iter().find(|l| l.text.starts_with("Page 2 line 3")).unwrap();
    assert!(cut_line.bounds.is_some_and(|b| inside(&b, &narrow) && b.right == 120.0));
    let words = cut_line.words.as_ref().unwrap();
    assert!(words.iter().filter(|w| ["with", "some", "words"].contains(&w.text.as_str())).all(|w| w.off_page && w.bounds.is_none()));
    let off = live.search("some words");
    assert_eq!(off.len(), 16);
    assert!(off.iter().filter(|r| r.page == Some(2)).all(|r| r.off_page && r.quads.is_empty()), "matches beyond the crop are not placeable");
    assert!(off.iter().filter(|r| r.page == Some(1)).all(|r| !r.off_page && r.quads.len() == 1));
    let straddling = live.search("2 line 3");
    assert_eq!(straddling.len(), 1);
    let quad = straddling[0].quads[0];
    assert!(inside(&quad, &narrow) && quad.right == 120.0, "{quad:?}");
    live.highlight(2, straddling[0].quads.clone(), "clipped roundtrip");

    // A single visual read must return the same evidence as separate calls, not
    // just an image. Inspect the known cropped/rotated text highlight.
    let inspect = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"kinetic_inspect_region","arguments":{"page":2,"region":quad,"displayed_bounds":true}}}));
    let combined = &inspect["result"];
    assert_ne!(combined["isError"],true,"{}",combined["structuredContent"]);
    let context = &combined["structuredContent"];
    assert_eq!(context["target"],context["render"]["target"]);
    assert!(context["text"]["lines"].as_array().is_some_and(|lines| !lines.is_empty()));
    assert!(context["markups"]["value"]["items"].as_array().unwrap().iter().any(|a| a["label"] == "clipped roundtrip"));
    assert_eq!(combined["content"][1]["mimeType"],"image/png");
    let bounds = context["text"]["lines"][0]["bounds_px"].as_array().unwrap();
    assert!(bounds[0].as_f64() < bounds[2].as_f64() && bounds[1].as_f64() < bounds[3].as_f64());
    let image = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"kinetic_inspect_region","arguments":{"page":2,"region":quad,"include":[]}}}));
    let body = &image["result"]["structuredContent"];
    assert!(body.get("text").is_none() && body.get("markups").is_none());
    assert_eq!(image["result"]["content"][1]["mimeType"], "image/png");

    let items = live.markups(2, None);
    let comments: Vec<_> = items.iter().map(|a| (a.label.as_str(), a.page)).collect();
    assert_eq!(comments, [("clipped roundtrip", Some(2))], "page filter excludes page 1 highlights");
    let far = PdfRect { left: 400.0, bottom: 40.0, right: 500.0, top: 100.0 };
    let items = live.markups(1, Some(far));
    assert!(items.is_empty(), "region filter excludes highlights elsewhere on the page");
    // Leave history as it was so the rest of the roundtrip is unchanged.
    for _ in 0..3 {
        live.call(Command::Invoke { action: kinetic_pdf::control::Action::Undo }, true);
    }
}

/// Exercise the public tool names and follow their returned arguments as a host would.
fn preset_workflow(live: &mut Live) {
    use serde_json::{json, Value};
    fn invoke(live: &mut Live, name: &str, arguments: Value) -> Value {
        live.rpc(json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":name,"arguments":arguments}}))["result"].clone()
    }
    let tools = live.rpc(json!({"jsonrpc":"2.0","id":42,"method":"tools/list","params":{}}));
    for name in ["kinetic_save_preset","kinetic_select_preset_for_user","kinetic_preview_markup","kinetic_commit_markup"] {
        assert!(tools["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == name));
    }
    let active = live.app.control_state().active_tool;
    let args = json!({"name":" QA Box ","group":" Reviews ","kind":"draw.rectangle","settings":{"style":{"stroke":[1,0,0],"fill_opacity":0,"width":3}}});
    let save = invoke(live,"kinetic_save_preset",args.clone());
    let saved = &save["structuredContent"];
    assert_eq!(saved["preset"],json!({"group":"Reviews","name":"QA Box"}));
    assert_eq!(saved["can_place"],true);
    let duplicate = invoke(live,"kinetic_save_preset",args);
    assert_eq!(duplicate["structuredContent"]["error"]["code"],"needs_confirmation");
    let next = &saved["example_next_call"];
    assert!(next["arguments"].get("kind").is_none());
    let preview = invoke(live,next["name"].as_str().unwrap(),next["arguments"].clone());
    let proposed = &preview["structuredContent"];
    assert_eq!(proposed["preview"]["settings"]["style"]["width"].as_f64(),Some(3.));
    assert_eq!(proposed["preview"]["settings"]["style"]["fill_opacity"].as_f64(),Some(0.));
    assert_eq!(live.app.control_state().active_tool,active);
    assert!(!live.app.control_state().dirty);
    let commit = &proposed["next_call"];
    let applied = invoke(live,commit["name"].as_str().unwrap(),commit["arguments"].clone());
    assert_eq!(applied["structuredContent"]["ids"].as_array().unwrap().len(),1);
    assert!(live.app.control_state().dirty);
    assert_eq!(invoke(live,commit["name"].as_str().unwrap(),commit["arguments"].clone())["structuredContent"]["error"]["code"],"stale_document");
    live.call(Command::Invoke {action:Action::Undo},true);
    assert!(!live.app.control_state().dirty);
    let pin = invoke(live,"kinetic_save_preset",json!({"name":"Survey point","kind":"pin"}));
    assert_eq!(pin["structuredContent"]["can_place"],true);
    let example = &pin["structuredContent"]["example_next_call"];
    let proposal = invoke(live,example["name"].as_str().unwrap(),example["arguments"].clone());
    let commit = &proposal["structuredContent"]["next_call"];
    assert_eq!(invoke(live,commit["name"].as_str().unwrap(),commit["arguments"].clone())["structuredContent"]["committed"],true);
    live.call(Command::Invoke {action:Action::Undo},true);
    let selected = invoke(live,"kinetic_select_preset_for_user",json!({"preset":pin["structuredContent"]["preset"]}));
    assert_eq!(selected["structuredContent"]["selected_for_user"],true);
    assert!(!live.app.control_state().dirty);
}

fn image_result(value: &serde_json::Value) -> (u64, RenderRead, Vec<u8>) {
    let metadata = &value["structuredContent"];
    let response: Response = serde_json::from_value(metadata.clone()).unwrap();
    assert!(metadata.get("image_png").is_none() && response.image_png.is_none());
    let op = response.operation.unwrap();
    assert_eq!(op.status, OperationStatus::Complete, "test image must return in the originating call");
    let Some(Data::Render(render)) = response.data else { panic!("missing render metadata") };
    let content = value["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "structured JSON fallback and one image");
    assert_eq!(serde_json::from_str::<serde_json::Value>(content[0]["text"].as_str().unwrap()).unwrap(), *metadata);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let png = BASE64_STANDARD.decode(content[1]["data"].as_str().unwrap()).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!([info.width, info.height], render.size_px);
    assert_eq!(info.color_type, png::ColorType::Rgb);
    (op.id, render, pixels)
}

/// An unsaved area is the swatch source, never a preset. Exercise the host-facing contract.
fn verify_legend_properties(live: &mut Live) {
    use serde_json::json;
    let placement = |kind, label, points: Vec<[i32;2]>| json!({"kind":kind,"page":1,"label":label,"anchor":{"space":"pdf_points","points":points}});
    let placed = tool(live,"kinetic_markups",json!({"operation":"place","items":[
        placement("measure.area","Source",vec![[100,100],[200,100],[200,200]]),
        placement("draw.rectangle","Swatch",vec![[300,300],[350,340]])]}));
    let ids = placed["data"]["value"]["ids"].as_array().unwrap();
    let read = |l:&mut Live| tool(l,"kinetic_read_markups",json!({"operation":"properties","ids":ids}))["data"]["value"]["items"].clone();
    let before=read(live);
    let style=json!({"stroke":[0.25,0.5,0.75],"opacity":0.5,"fill":[0.125,0.25,1.0],"fill_opacity":0.375});
    tool(live,"kinetic_markups",json!({"operation":"edit","items":[{"id":ids[0],"settings":{"style":style}}]}));
    let edited=read(live);
    let fields=["settings.style.stroke","settings.style.opacity","settings.style.fill","settings.style.fill_opacity"];
    tool(live,"kinetic_markups",json!({"operation":"copy_properties","source":ids[0],"ids":[ids[1]],"fields":fields}));
    let after=read(live);
    assert_eq!(after[0],edited[0]);
    let mut expected=before[1].clone();
    for (key,value) in style.as_object().unwrap() {
        assert_eq!(&edited[0]["values"]["settings"]["style"][key],value);
        expected["values"]["settings"]["style"][key]=value.clone();
    }
    assert_eq!(after[1],expected);
    live.call(Command::Invoke{action:Action::Undo},true); assert_eq!(read(live),edited);
    live.call(Command::Invoke{action:Action::Undo},true);
    live.call(Command::Invoke{action:Action::Undo},true);
}

fn render_and_preview_over_http(live: &mut Live) {
    let page = 1;
    let region = PdfRect { left: 330., bottom: 450., right: 450., top: 540. };
    let command = || Command::RenderPage { page, region: Some(region), from_render: None, dpi: Some(72.), include_unsaved: false };
    let (id, overview, before) = image_result(&live.call_raw(command(), true));
    assert_eq!(overview.rotation_quarters, 1);
    assert_eq!(overview.page_bounds, PdfRect { left: 36., bottom: 30., right: 580., top: 750. });
    let (_, same, repeated) = image_result(&live.call_raw(Command::PollOperation { id }, false));
    assert_eq!(same.render_id, overview.render_id);
    assert_eq!(before, repeated);
    assert!(!live.app.control_state().dirty, "rendering is read only");

    // Assistant access itself stays a local opt-in; no transport command can toggle it.
    live.call(Command::Invoke { action: Action::CommandPalette }, false);
    live.call(Command::PaletteQuery { query: "Settings".into() }, false);
    live.call(Command::PaletteChoose { label: "Settings…".into() }, true);
    live.click_label("Assistant access");
    live.click_label("Enable MCP");
    live.click_label("Cancel");
    // The test's separate server still works, but standing access was not enabled.
    live.click_label("Enable MCP");
    live.click_label("Cancel");
    live.click_label("Done");
    let anchor = Anchor::RenderPixels { render_id: overview.render_id.clone(), points: vec![[20., 30.], [50., 60.]] };
    let preview = live.call(Command::Markups { request: Markups::Preview { item: Placement { name: None, settings: None, kind: Some("highlight".into()), preset: None, page, anchor, label: "Pixel anchor".into(), colour: None } } }, true);
    let Some(Data::Markups(MarkupsReply::Previewed { preview })) = preview.data else { panic!("missing pixel preview") };
    assert_eq!(preview.quads, [PdfRect { left: 360., bottom: 470., right: 390., top: 500. }]);
    live.call(Command::Markups { request: Markups::Commit { preview: preview.id } }, true);
    assert!(live.app.control_state().dirty);
    let (_, detail, after) = image_result(&live.call_raw(Command::RenderPage {
        page, region: None, from_render: Some(RenderRegion { render_id: overview.render_id, rect_px: [20., 30., 50., 60.] }), dpi: Some(72.), include_unsaved: false,
    }, true));
    assert_eq!(detail.region, preview.quads[0]);
    let ix = |size: [u32; 2], x, y| ((y * size[0] + x) * 3) as usize;
    let a = ix(overview.size_px, 35, 45);
    let b = ix(detail.size_px, 15, 15);
    assert_eq!(&before[a..a+3], &[255; 3]);
    assert_ne!(&after[b..b+3], &[255; 3], "the next image must show the unsaved highlight");
    live.call(Command::Invoke { action: Action::Undo }, true);
    assert!(!live.app.control_state().dirty);
}

/// Calls an MCP tool by name and returns its structured result, failing on a tool error.
fn tool(live: &mut Live, name: &str, request: serde_json::Value) -> serde_json::Value {
    let target = live.app.control_state().document;
    let arguments = serde_json::json!({"target": target, "request": request});
    let mut reply = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":arguments}}));
    let result = reply["result"].take();
    assert_ne!(result["isError"], true, "{name}: {}", result["structuredContent"]);
    result["structuredContent"].clone()
}

/// The typed `data` of an area tool's result.
fn area_data(result: &serde_json::Value) -> Data {
    serde_json::from_value(result["data"].clone()).unwrap()
}

/// Takeoff from a drawing's own fills, then one write each for layers, sheets
/// and pins, a copy pasted elsewhere, and the workspace, every one through its
/// task tool; each document change is undone again.
fn takeoff_and_structure_over_http(live: &mut Live) {
    use kinetic_pdf::control::{content, layers, pins, vectors, workspace, RenderOmission};
    use serde_json::json;
    let inspected = live.rpc(json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"kinetic_inspect","arguments":{}}}));
    assert_eq!(inspected["result"]["structuredContent"]["state"]["document"], serde_json::to_value(live.app.control_state().document).unwrap());

    // Find the paving by colour, and what is painted over it.
    let summary = tool(live, "kinetic_read_vectors", json!({"operation": "summary", "page": 1}));
    let Data::Vectors(vectors::Reply::Summary { groups, .. }) = area_data(&summary) else { panic!("{summary}") };
    let group = |hex: &str| groups.iter().find(|g| g.colour.as_deref() == Some(hex) && g.paint == vectors::Paint::Fill).unwrap_or_else(|| panic!("{hex}: {groups:?}"));
    let paving = group("#ff0000").sample_ids.clone();
    assert_eq!((group("#ff0000").area_pt2, group("#0000ff").area_pt2), (Some(9_600.0), Some(900.0)));
    let options = json!({"subtract_above": true});
    let outlined = tool(live, "kinetic_read_vectors", json!({"operation": "outlines", "page": 1, "ids": paving, "options": options}));
    let Data::Vectors(vectors::Reply::Outlines { outlines, .. }) = area_data(&outlined) else { panic!("{outlined}") };
    let showing = outlines[0].area_pt2.unwrap();
    assert_eq!(outlines[0].before_pt2.unwrap() - outlines[0].subtracted_pt2.unwrap(), showing);
    assert_eq!((showing, outlines[0].polygons[0].holes.len()), (8_700.0, 1));

    // Place it as an area without the coordinates passing through the caller.
    let item = json!({"kind": "measure.area", "page": 1, "label": "Paving", "anchor": {"space": "vector_shapes", "ids": paving, "options": options}});
    let checked = tool(live, "kinetic_markups", json!({"operation": "place", "validate_only": true, "items": [item]}));
    let Data::Markups(MarkupsReply::Validated { valid: true, items }) = area_data(&checked) else { panic!("{checked}") };
    let would = items[0].traced.clone().unwrap();
    assert_eq!((would.area_pt2, would.polygons), (showing, 1));
    let placed = tool(live, "kinetic_markups", json!({"operation": "place", "items": [item]}));
    let Data::Markups(MarkupsReply::Placed { ids, traced, .. }) = area_data(&placed) else { panic!("{placed}") };
    assert_eq!(traced[0].ids, ids);
    assert_eq!(traced[0].sources, [paving.clone()]);
    let example = json!({"ids": paving});
    let found = tool(live, "kinetic_read_vectors", json!({"operation":"matches", "page":1, "example":example}));
    let Data::Vectors(vectors::Reply::Matches { paging, variants, .. }) = area_data(&found) else { panic!("{found}") };
    assert_eq!((paging.total, variants[0].percent), (1, 100));
    let count = json!({"kind":"measure.count", "page":1, "anchor":{"space":"vector_matches", "example":example, "percent":100}});
    let replaced = tool(live, "kinetic_markups", json!({"operation":"replace", "ids":ids, "items":[item, count]}));
    let Data::Markups(MarkupsReply::Replaced { old, new, names, .. }) = area_data(&replaced) else { panic!("{replaced}") };
    assert_eq!((old.plan_area_pt2, new.plan_area_pt2, new.measured.count), (showing, showing, 1));
    assert_eq!(names, ["", ""]);
    live.call(Command::Invoke { action: Action::Undo }, true);
    let area_m2 = traced[0].area_m2.expect("page 1 has a verified scale");
    assert_eq!(Some(area_m2), would.area_m2, "checking reports what placing makes");
    let listed = tool(live, "kinetic_read_markups", json!({"operation": "list", "page": 1, "totals": "kind"}));
    let Data::Markups(MarkupsReply::Listed { items, totals, .. }) = area_data(&listed) else { panic!("{listed}") };
    let item = items.iter().find(|i| i.id == ids[0]).expect("the placed area is listed");
    assert!((item.quantities.area_m2.unwrap() - area_m2).abs() < 1e-9);
    let area_total = totals.unwrap().into_iter().find(|t| t.group == "area").expect("an area total");
    assert!((area_total.area_m2 - area_m2).abs() < 1e-9);

    // A render can show the unsaved measurement, so the assistant can check its work.
    let region = PdfRect { left: 390., bottom: 90., right: 530., top: 190. };
    let render = |include_unsaved| Command::RenderPage { page: 1, region: Some(region), from_render: None, dpi: Some(72.), include_unsaved };
    let (_, without, plain) = image_result(&live.call_raw(render(false), true));
    let (_, with, drawn) = image_result(&live.call_raw(render(true), true));
    assert!(without.unsaved_not_shown.contains(&RenderOmission::Measurements));
    assert!(!with.unsaved_not_shown.contains(&RenderOmission::Measurements), "{:?}", with.unsaved_not_shown);
    assert_ne!(plain, drawn, "the render with unsaved work shows the area");

    // One write each for layers, sheets and pins.
    let layers_before = tool(live, "kinetic_read_layers", json!({"operation": "list"}));
    let Data::Layers(layers::Reply::Listed { layers: before, .. }) = area_data(&layers_before) else { panic!("{layers_before}") };
    let created = tool(live, "kinetic_layers", json!({"operation": "create", "name": "MCP layer"}));
    assert!(matches!(area_data(&created), Data::Layers(layers::Reply::Created { .. })), "{created}");
    let sheets = tool(live, "kinetic_read_sheets", json!({"operation": "list"}));
    let Data::Sheets(sheets::Reply::Listed { sheets, .. }) = area_data(&sheets) else { panic!("{sheets}") };
    assert_eq!(sheets.len(), 3);
    let turned = tool(live, "kinetic_sheets", json!({"operation": "rotate", "pages": [3], "quarters": 1}));
    assert!(matches!(area_data(&turned), Data::Sheets(sheets::Reply::Arranged { .. })), "{turned}");
    tool(live, "kinetic_sheets", json!({"operation": "undo"}));
    let pin = json!({"page": 1, "name": "MCP pin", "anchor": {"space": "pdf_points", "points": [[450, 300]]}});
    let placed_pin = tool(live, "kinetic_pins", json!({"operation": "place", "items": [pin]}));
    let Data::Pins(pins::Reply::Placed { ids: pin_ids }) = area_data(&placed_pin) else { panic!("{placed_pin}") };
    let listed_pins = tool(live, "kinetic_read_pins", json!({"operation": "list", "page": 1}));
    let Data::Pins(pins::Reply::Listed { pins: on_page, .. }) = area_data(&listed_pins) else { panic!("{listed_pins}") };
    assert!(on_page.iter().any(|p| p.id == pin_ids[0] && p.name == "MCP pin"));
    assert!(on_page.iter().any(|p| p.finding.is_some()), "findings are pins too");

    // Copy the area and paste it elsewhere on the page, as Ctrl+C and Ctrl+V do.
    let copied = tool(live, "kinetic_markups", json!({"operation": "copy", "ids": ids}));
    assert!(matches!(area_data(&copied), Data::Markups(MarkupsReply::Copied { .. })), "{copied}");
    let pasted = tool(live, "kinetic_content", json!({"operation": "paste", "place_at": {"page": 1, "at": [300, 500]}}));
    let Data::Content(content::Reply::Pasted { placed }) = area_data(&pasted) else { panic!("{pasted}") };
    assert_eq!(placed.len(), 1);

    // The workspace: preferences, layout and presets, none of which edit the document.
    let before_workspace = live.app.control_state().document;
    let preferences = tool(live, "kinetic_read_workspace", json!({"operation": "preferences"}));
    assert!(matches!(area_data(&preferences), Data::Workspace(workspace::Reply::Preferences { .. })), "{preferences}");
    tool(live, "kinetic_workspace", json!({"operation": "set_layout", "side_by_side": true}));
    tool(live, "kinetic_workspace", json!({"operation": "set_layout", "side_by_side": false}));
    tool(live, "kinetic_workspace", json!({"operation": "save_preset", "name": "Paving", "group": "Live", "kind": "measure.area", "settings": null}));
    let renamed = tool(live, "kinetic_workspace", json!({"operation": "rename_preset", "preset": {"group": "Live", "name": "Paving"}, "group": "Takeoff"}));
    assert!(matches!(area_data(&renamed), Data::Workspace(workspace::Reply::Renamed { .. })), "{renamed}");
    tool(live, "kinetic_workspace", json!({"operation": "delete_preset", "preset": {"group": "Takeoff", "name": "Paving"}, "confirm": true}));
    assert_eq!(live.app.control_state().document, before_workspace);

    // Local findings need the window's own opt-in, which no client can give.
    let findings = live.rpc(json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"kinetic_findings","arguments":{"action":{"operation":"list","page":1},"target":live.app.control_state().document}}}));
    assert_eq!(findings["result"]["structuredContent"]["error"]["code"], "needs_confirmation", "{findings}");

    // Paste, pin, layer and area: four steps to undo.
    for _ in 0..4 {
        live.call(Command::Invoke { action: Action::Undo }, true);
    }
    let after = tool(live, "kinetic_read_layers", json!({"operation": "list"}));
    let Data::Layers(layers::Reply::Listed { layers: after, .. }) = area_data(&after) else { panic!("{after}") };
    assert_eq!(after.len(), before.len());
    let listed = tool(live, "kinetic_read_markups", json!({"operation": "list"}));
    let Data::Markups(MarkupsReply::Listed { items, .. }) = area_data(&listed) else { panic!("{listed}") };
    assert!(items.iter().all(|item| item.kind == "highlight"), "only the earlier highlight is left: {items:?}");
}

/// The content area over HTTP: an erase holds renders of its sheet until saved,
/// a clip comes back as an image, and a cut puts its piece down elsewhere.
/// Returns the erased rectangle, checked again once the file is saved and reopened.
fn content_over_http(live: &mut Live) -> PdfRect {
    use kinetic_pdf::control::content::{LiftStatus, Reply as ContentReply};
    use serde_json::json;
    // The takeoff fills on sheet 1, clear of its text and dimensions.
    let erased = PdfRect { left: 390.0, bottom: 90.0, right: 530.0, top: 190.0 };
    let erase = tool(live, "kinetic_content", json!({"operation": "erase", "page": 1, "region": {"rect": erased}}));
    assert!(matches!(area_data(&erase), Data::Content(ContentReply::Erased { .. })), "{erase}");
    let inspect = live.rpc(json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"kinetic_inspect_region","arguments":{"page":1}}}));
    assert_eq!(inspect["result"]["structuredContent"]["error"]["code"], "unavailable", "an erased sheet is not rendered before saving");

    // Sheet 3 shows the file's second page, cropped to x 36 to 120.
    let piece = json!({"rect": {"left": 40.0, "bottom": 100.0, "right": 110.0, "top": 140.0}});
    // A clip first: the cut then erases there, which holds that sheet's images too.
    let arguments = json!({"target": live.app.control_state().document, "request": {"operation": "clip", "page": 3, "region": piece, "image": true}});
    let clip = live.rpc(json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"kinetic_content","arguments":arguments}}));
    assert_ne!(clip["result"]["isError"], true, "{}", clip["result"]["structuredContent"]);
    let content = clip["result"]["content"].as_array().unwrap();
    assert!(content.iter().any(|block| block["type"] == "image" && block["mimeType"] == "image/png"), "{content:?}");
    let cut = tool(live, "kinetic_content", json!({"operation": "cut", "page": 3, "region": piece, "place_at": {"page": 3, "at": [75.0, 300.0]}}));
    let Data::Content(ContentReply::Lift { status: LiftStatus::Done, placed, .. }) = area_data(&cut) else { panic!("{cut}") };
    assert_eq!(placed.len(), 1);
    let clips = tool(live, "kinetic_read_markups", json!({"operation": "list", "page": 3}));
    let Data::Markups(MarkupsReply::Listed { items, .. }) = area_data(&clips) else { panic!("{clips}") };
    assert!(items.iter().any(|item| item.id == placed[0]), "the placed piece is a markup: {items:?}");

    erased
}

/// After saving and reopening, sheet 1's drawing has nothing left in `erased`.
fn erasure_was_saved(live: &mut Live, erased: PdfRect) {
    let list = serde_json::json!({"operation": "list", "page": 1, "filter": {"region": erased}});
    let listed = tool(live, "kinetic_read_vectors", list);
    let Data::Vectors(kinetic_pdf::control::vectors::Reply::Shapes { shapes, .. }) = area_data(&listed) else { panic!("{listed}") };
    let inside = |b: &PdfRect| b.left >= erased.left && b.right <= erased.right && b.bottom >= erased.bottom && b.top <= erased.top;
    assert!(!shapes.iter().any(|shape| inside(&shape.bounds)), "{shapes:?}");
}

fn blank_text(live: &mut Live, dir: &std::path::Path) {
    use serde_json::json;
    let r = live.call(Command::Workspace { request: kinetic_pdf::control::workspace::Request::NewPdf { size: [300.,200.], pages: 1 } }, false);
    live.wait(r);
    let path = dir.join("text.pdf").to_string_lossy().into_owned();
    let before = live.app.control_state().document;
    let fonts = tool(live, "kinetic_read_workspace", json!({"operation":"list_fonts","family":"arial"}));
    let Data::Workspace(kinetic_pdf::control::workspace::Reply::Fonts { faces, .. }) = area_data(&fonts) else { panic!("{fonts}") };
    assert!(faces.iter().any(|f| f.family == "Arial" && f.weight == 700 && f.bold && f.selectable));
    let item = json!({"kind":"text.box","page":1,"label":"Visible text",
        "anchor":{"space":"pdf_points","points":[[30,80],[270,140]]},
        "settings":{"style":{"width":0},"text":{"format":{"font":"Arial","size":24},"fit":false,"padding":6}}});
    let measure = |l: &mut Live, item| area_data(&tool(l, "kinetic_read_markups", json!({"operation":"measure_text","item":item})));
    let Data::Markups(MarkupsReply::TextMeasured { bounds, line_count: 1, overflow: false, substituted: false, .. }) = measure(live, item.clone()) else { panic!("unexpected text layout") };
    assert_eq!(&bounds[..2], &[6.,6.]);
    let mut wrapped = item.clone();
    wrapped["anchor"]["points"][1] = json!([125,160]);
    assert!(matches!(measure(live, wrapped), Data::Markups(MarkupsReply::TextMeasured { line_count: 2, overflow: false, .. })));
    let mut tiny = item.clone();
    tiny["anchor"]["points"][1] = json!([70,100]);
    tiny["label"] = json!("Unbreakable\n\nword");
    tiny["settings"]["text"]["format"]["font"] = json!("No such font");
    assert!(matches!(measure(live,tiny.clone()), Data::Markups(MarkupsReply::TextMeasured { overflow_x:true, overflow_y:true, substituted:true, line_count:3, .. })));
    tiny["settings"]["text"]["fit"] = json!(true);
    assert!(matches!(measure(live,tiny), Data::Markups(MarkupsReply::TextMeasured { overflow:false, scale, .. }) if scale < 1.));
    assert_eq!(live.app.control_state().document, before);
    tool(live,"kinetic_markups",json!({"operation":"place","items":[item]}));
    assert!((0..8).any(|_| live.frame_with(vec![]).shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().trim() == "Visible"))), "viewer did not paint the first word");
    let b = live.markups(1,None)[0].bounds.unwrap();
    assert!((b.left-30.).abs()<0.02 && (b.bottom-80.).abs()<0.02 && (b.right-270.).abs()<0.02 && (b.top-140.).abs()<0.02);
    let render = |l: &mut Live, include_unsaved| image_result(&l.call_raw(Command::RenderPage {
        page: 1, region: Some(PdfRect { left: 34., bottom: 84., right: 266., top: 136. }),
        from_render: None, dpi: Some(72.), include_unsaved,
    }, true));
    assert!(render(live, false).2.iter().all(|&v| v == 255));
    let (_, meta, visible) = render(live, true);
    // At 72 dpi the crop starts 4 pt inside the frame. Allow side bearings and raster rounding.
    let ink = visible.chunks_exact(3).enumerate().filter(|(_, rgb)| rgb[0] < 160);
    let right = ink.map(|(i, _)| i % meta.size_px[0] as usize).max().expect("visible text");
    assert!((right as f32 + 4. - bounds[2]).abs() < 4., "{right} vs {bounds:?}");
    let r = live.call(Command::SaveAs {path:path.clone(),overwrite:false},true);
    live.wait(r);
    let r = live.call(Command::Open {path},false);
    live.wait(r);
    assert!(render(live, false).2 == visible);
}

#[test]
fn live_mcp_controls_read_search_annotate_insert_label_save_and_reopen() {
    // Bind PDFium from its usual location before redirecting LOCALAPPDATA:
    // some machines refuse to load a DLL unpacked under the temp folder.
    kinetic_pdf::worker::bind().unwrap();
    let directory = tempfile::tempdir().unwrap();
    // This test binary has one test. Preferences/cache never touch the user's folders.
    std::env::set_var("APPDATA", directory.path());
    std::env::set_var("LOCALAPPDATA", directory.path());
    for key in [
        "KINETIC_PDF_CACHE",
        "KINETIC_PDF_HELPERS",
        "KINETIC_PDF_UPDATE",
    ] {
        std::env::set_var(key, "0");
    }
    let path = directory.path().join("input.pdf");
    // Actual dimension labels and perpendicular witness ticks on the rotated test sheet.
    let dimensions = "100 100 m 100 172 l 95 100 m 105 100 l 95 172 m 105 172 l S\n\
        BT /F1 10 Tf 110 136 Td (A-B 12.7 m) Tj ET\n\
        200 200 m 272 200 l 200 195 m 200 205 l 272 195 m 272 205 l S\n\
        BT /F1 10 Tf 200 214 Td (Level 1-2: 1.27 m) Tj ET\n\
        q 1 0 0 rg 400 100 120 80 re f 0 0 1 rg 430 120 30 30 re f Q\n";
    std::fs::write(&path, common::build_pdf_with_first_page_content(&[90, 0], &[Some([36.0, 30.0, 580.0, 750.0]), Some([36.0, 30.0, 120.0, 750.0])], &[], dimensions)).unwrap();
    let ctx = egui::Context::default();
    let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    let profile = kinetic_pdf::mcp::TestConnection::new().unwrap();
    app.use_assistant_test_profile(&profile);
    let server = profile.enable(app.control_client(), app.control_state().instance).unwrap();
    let auth = format!("Bearer {}", profile.bearer().unwrap().as_str());
    let mut live = Live {
        app,
        ctx,
        frame: eframe::Frame::_new_kittest(),
        server,
        auth,
        clock: 0.0,
        called: Default::default(),
    };
    let initialized = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"roundtrip-test","version":"1"}}}));
    assert!(initialized["result"]["protocolVersion"].is_string());
    assert_eq!(initialized["result"]["serverInfo"]["name"], "Kinetic PDF");
    assert_eq!(initialized["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    blank_text(&mut live, directory.path());
    clips::roundtrip(&mut live, directory.path());
    let windows = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"kinetic_list_windows","arguments":{}}}));
    assert_eq!(windows["result"]["structuredContent"]["windows"][0]["window_id"], live.app.control_state().instance);
    let opened = live.call(
        Command::Open {
            path: path.to_string_lossy().into_owned(),
        },
        false,
    );
    live.wait(opened);
    assert_eq!(live.app.control_state().pages, 2);
    // Each workflow is one host call: no inspect or poll from the client.
    let task = |live: &mut Live, name, args| {
        let reply = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name,"arguments":args}}));
        reply["result"]["structuredContent"].clone()
    };
    let page = task(&mut live,"kinetic_read_page",serde_json::json!({"page":1,"detail":"lines"}));
    assert!(page["data"]["value"]["lines"].as_array().is_some_and(|v| !v.is_empty()), "{page}");
    let hits = task(&mut live,"kinetic_search",serde_json::json!({"query":"line 3","limit":1}));
    assert!(hits["data"]["value"]["results"][0]["quads"].as_array().is_some_and(|v| !v.is_empty()), "{hits}");
    let more = task(&mut live,"kinetic_search",serde_json::json!({"query":"line 3","offset":1,"target":hits["target"]}));
    assert_eq!(more["data"]["value"]["results"][0]["index"],2);
    let replaced = task(&mut live,"kinetic_search",serde_json::json!({"query":"another query","offset":1,"target":hits["target"]}));
    assert_eq!(replaced["error"]["code"],"cancelled");
    // The default request shape is unchanged: plain text, no positions.
    let text = live.read(1, TextDetail::Text, None);
    assert!(text.text.contains("Page 1 line 1") && !text.truncated && text.lines.is_empty());
    let search = live.call(
        Command::Find {
            query: "line 3".into(),
        },
        true,
    );
    live.wait(search);
    let results = live.call(Command::SearchResults { offset: 0, limit: None }, true);
    let Some(Data::Search { results, complete, .. }) = results.data else {
        panic!("missing search")
    };
    assert!(complete);
    assert_eq!(results.len(), 2);
    live.call(Command::GoToResult { result: 2 }, true);
    assert_eq!(live.app.control_state().current_page, 2);
    live.call(Command::GoToPage { page: 1 }, true);
    positions_round_trip_into_highlights(&mut live);
    verify_legend_properties(&mut live);
    render_and_preview_over_http(&mut live);
    preset_workflow(&mut live);
    // An invalid second item leaves the first unapplied. A valid two-sheet edit
    // returns two IDs and takes just one undo to return to the clean state.
    let quad = PdfRect { left: 70., bottom: 710., right: 95., top: 730. };
    let batch = |second| vec![highlight_at(1, vec![quad], ""), highlight_at(second, vec![quad], "")];
    let invalid = live.place(batch(99)).unwrap_err();
    assert_eq!(invalid["error"]["code"], "invalid_parameters", "{invalid}");
    assert!(!live.app.control_state().dirty);
    let ids = live.place(batch(2)).unwrap();
    assert_eq!(ids.len(), 2);
    live.call(Command::Invoke {action: Action::Undo},true);
    assert!(!live.app.control_state().dirty);
    live.highlight(1, vec![PdfRect { left: 70.0, bottom: 715.0, right: 300.0, top: 735.0 }], "MCP roundtrip");
    live.call(
        Command::Sheets { request: sheets::Request::InsertBlank { at: 2, size: [300.0, 400.0] } },
        true,
    );
    live.call(
        Command::Sheets { request: sheets::Request::SetLabel { page: 2, label: Some("測定 – blank".into()) } },
        true,
    );
    for note in ["Draft note", "Verified location on the drawing"] {
        let remember = kinetic_pdf::control::pins::Request::Remember { page: 1, point: [200.0, 400.0], label: "Legend".into(), note: note.into(), source: kinetic_pdf::pins::Source::VisualInspection };
        live.call(Command::Pins { request: remember }, true);
    }
    let destination = directory.path().join("output.pdf");
    use kinetic_pdf::control::page_scale::{Calibration, Dimension};
    let text = live.read(1, TextDetail::Text, None).text;
    assert!(text.contains("A-B 12.7 m") && text.contains("Level 1-2: 1.27 m"));
    let verify = |horizontal| Command::VerifyPageScale { page: 1,
        calibration: Some(Calibration::Ratios { horizontal, vertical: Some(50.) }), tolerance_percent: None,
        checks: vec![Dimension { label: "A-B 12.7 m".into(), from: [100., 100.], to: [100., 172.], known_metres: 12.7 },
                     Dimension { label: "Level 1-2: 1.27 m".into(), from: [200., 200.], to: [272., 200.], known_metres: 1.27 }] };
    let Some(Data::ScaleVerification(wrong)) = live.call(verify(450.), true).data else { panic!("missing report") };
    assert!(!wrong.passed && wrong.verification_id.is_none());
    assert!((wrong.checks[0].error_percent + 10.).abs() < 1e-9);
    let Some(Data::ScaleVerification(good)) = live.call(verify(500.), true).data else { panic!("missing report") };
    let set = live.call(Command::SetPageScale { page: 1, verification_id: good.verification_id.unwrap() }, true);
    assert!(matches!(set.data, Some(Data::PageScale(ref s)) if s.warning.is_none()));
    let unchecked = live.call(Command::SetUnverifiedPageScale { page: 2, horizontal: 1000., vertical: None }, true);
    assert!(matches!(unchecked.data, Some(Data::PageScale(ref s)) if s.warning.as_deref().unwrap_or("").contains("not independently verified")));
    takeoff_and_structure_over_http(&mut live);
    let erased = content_over_http(&mut live);
    let listed = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}));
    let listed: std::collections::BTreeSet<String> = listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    let untested: Vec<_> = listed.difference(&live.called).collect();
    assert!(untested.is_empty(), "MCP tools with no live call: {untested:?}");
    let saved = live.call(
        Command::SaveAs {
            path: destination.to_string_lossy().into_owned(),
            overwrite: false,
        },
        true,
    );
    live.wait(saved);
    assert!(destination.is_file());
    assert!(!live.app.control_state().dirty);
    let pages = live.call(Command::Sheets { request: sheets::Request::List { offset: 0, limit: None } }, true);
    let Some(Data::Sheets(sheets::Reply::Listed { sheets: pages, .. })) = pages.data else {
        panic!("missing pages")
    };
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[1].label.as_deref(), Some("測定 – blank"));
    assert_eq!(pages[1].file_page, Some(2), "the saved blank is a page of the file");
    let opened = live.call(
        Command::Open {
            path: destination.to_string_lossy().into_owned(),
        },
        false,
    );
    live.wait(opened);
    live.read(1, TextDetail::Lines, None); // obtain the reopened sheet's crop/rotation
    erasure_was_saved(&mut live, erased);
    let Some(Data::PageScale(scale)) = live.call(Command::GetPageScale { page: 1 }, true).data else { panic!("missing scale") };
    let ratios = scale.ratios.expect("two-axis scale survived Save As and reopening");
    assert_eq!(scale.rotation_quarters, 1);
    live.read(2, TextDetail::Lines, None);
    let Some(Data::PageScale(unchecked)) = live.call(Command::GetPageScale { page: 2 }, true).data else { panic!("missing printed scale") };
    assert!(unchecked.warning.is_some(), "unverified warning must survive save and reopen");
    assert!((unchecked.ratios.unwrap().horizontal - 1000.).abs() < 0.001);
    assert!((ratios.horizontal - 500.).abs() < 0.001 && (ratios.vertical - 50.).abs() < 0.001, "{ratios:?}");
    assert_eq!(live.app.control_state().pages, 3);
    let findings = kinetic_pdf::control::pins::Request::List { page: Some(1), findings_only: true, offset: 0, limit: None };
    let Some(Data::Pins(kinetic_pdf::control::pins::Reply::Listed { pins, .. })) = live.call(Command::Pins { request: findings }, true).data else { panic!("missing findings") };
    assert_eq!(pins.len(), 1, "updates must not add duplicate context");
    assert_eq!(pins[0].finding.as_ref().unwrap().note, "Verified location on the drawing");
    // Exercise playback through the same native HTTP client as the other operations.
    let script = serde_json::from_value(serde_json::json!({
            "version":1,"window":null,"steps":[
                {"step":"command","command":{"command":"go_to_page","page":2}},
                {"step":"cue","caption":"測定 demo","shortcut":"Ctrl+K","pointer":[0.5,0.5]},
                {"step":"command","command":{"command":"invoke","action":"quick_access"}},
                {"step":"pause","ms":300}
            ]
        })).unwrap();
    live.call(Command::RunDemo { script }, true);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        use kinetic_pdf::demo::Status;
        let Some(Data::Demo(Some(progress))) = live.call(Command::DemoStatus, false).data else { panic!("missing demo progress") };
        match progress.status {
            Status::Complete => break,
            Status::Running => assert!(Instant::now() < deadline, "demo timed out"),
            _ => panic!("demo stopped: {progress:?}"),
        }
    }
    assert_eq!(live.app.control_state().current_page, 2);
    assert!(live.app.control_state().palette_open);
    // Read an actual file independently of the UI's session state.
    let pdf = pdf_content::lopdf::Document::load(&destination).unwrap();
    assert_eq!(pdf.get_pages().len(), 3);
    let annotations: Vec<_> = pdf
        .get_pages()
        .values()
        .flat_map(|&id| pdf.get_page_annotations(id).unwrap())
        .filter(|d| {
            pdf_io::values::read_text(&pdf, d, b"Contents").as_deref() == Some("MCP roundtrip")
        })
        .collect();
    assert_eq!(annotations.len(), 1);
}
