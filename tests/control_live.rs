//! Live MCP roundtrip - real HTTP -> bounded app queue -> egui UI -> PDF worker -> saved PDF.
//!
//! Also checks that positions returned by reads (text lines, search quads,
//! annotation bounds) land back on the same text when passed to add_highlight,
//! on a rotated page whose crop box is offset from the origin, and that text
//! beyond a crop box cutting through a line is never offered as placeable.
//!
//! PATH: tests/control_live.rs
//! CONSUMED BY: cargo test (one test per process: it redirects APPDATA/LOCALAPPDATA)
#![cfg(feature = "mcp")]
mod common;
use eframe::{egui, App as _};
use kinetic_pdf::{
    app::App,
    control::{text::TextLayer, Command, Data, OperationStatus, PdfRect, Request, Response, TextDetail},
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
}
impl Live {
    fn tick(&mut self) {
        self.clock += 0.02;
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                time: Some(self.clock),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| app.ui(ui, frame),
        );
        output.textures_delta.clear();
    }
    fn rpc(&mut self, request: serde_json::Value) -> serde_json::Value {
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
    fn call(&mut self, command: Command, targeted: bool) -> Response {
        let target = targeted
            .then(|| self.app.control_state().document)
            .flatten();
        let request = Request { command, target };
        let result = self.rpc(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"kinetic_control","arguments":request}}));
        let result = &result["result"];
        assert_ne!(result["isError"], true, "{}", result["structuredContent"]);
        serde_json::from_value(result["structuredContent"].clone()).unwrap()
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
        let added = self.call(Command::AddHighlight { page, quads, comment: comment.into(), color: [0.2, 0.8, 1.0] }, true);
        let Some(Data::Identifiers(ids)) = added.data else {
            panic!("missing highlight id")
        };
        ids[0].clone()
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
        let listed = self.call(Command::ListAnnotations { page: Some(1), region: None, offset: 0, limit: None }, true);
        let Some(Data::Annotations { items, .. }) = listed.data else {
            panic!("missing annotations")
        };
        items.into_iter().find(|a| a.id == id).and_then(|a| a.bounds).expect("listed highlight with bounds")
    }
}

fn inside(inner: &PdfRect, outer: &PdfRect) -> bool {
    inner.left >= outer.left && inner.right <= outer.right && inner.bottom >= outer.bottom && inner.top <= outer.top
}

/// Positions from read_text and search results go straight back into
/// add_highlight and cover exactly the text they came from; text outside the
/// crop box is readable but never offered as a place to highlight.
fn positions_round_trip_into_highlights(live: &mut Live) {
    live.call(Command::GoToPage { page: 1 }, true);
    // Geometry is read with the text, so the first positioned read has it.
    let lines = live.read(1, TextDetail::Lines, None);
    let crop = PdfRect { left: 36.0, bottom: 30.0, right: 580.0, top: 750.0 };
    assert_eq!(lines.page_bounds, Some(crop), "crop offsets are reported, not a rotated or origin-based box");
    assert_eq!(lines.text_layer, TextLayer::Selectable);
    assert_eq!(lines.total, 8);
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

    let elsewhere = live.call(Command::ListAnnotations { page: Some(2), region: None, offset: 0, limit: None }, true);
    let Some(Data::Annotations { items, .. }) = elsewhere.data else {
        panic!("missing annotations")
    };
    let comments: Vec<_> = items.iter().map(|a| (a.comment.as_str(), a.page)).collect();
    assert_eq!(comments, [("clipped roundtrip", Some(2))], "page filter excludes page 1 highlights");
    let far = PdfRect { left: 400.0, bottom: 40.0, right: 500.0, top: 100.0 };
    let filtered = live.call(Command::ListAnnotations { page: Some(1), region: Some(far), offset: 0, limit: None }, true);
    let Some(Data::Annotations { items, .. }) = filtered.data else {
        panic!("missing annotations")
    };
    assert!(items.is_empty(), "region filter excludes highlights elsewhere on the page");
    // Leave history as it was so the rest of the roundtrip is unchanged.
    for _ in 0..3 {
        live.call(Command::Invoke { action: kinetic_pdf::control::Action::Undo }, true);
    }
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
    std::fs::write(&path, common::build_pdf_cropped(&[90, 0], &[Some([36.0, 30.0, 580.0, 750.0]), Some([36.0, 30.0, 120.0, 750.0])], &[])).unwrap();
    let ctx = egui::Context::default();
    let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    let server = Server::start(app.control_client(), 0).unwrap();
    let config = server.codex_config();
    let auth = config
        .split("Authorization = \"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    let mut live = Live {
        app,
        ctx,
        frame: eframe::Frame::_new_kittest(),
        server,
        auth,
        clock: 0.0,
    };
    let initialized = live.rpc(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"roundtrip-test","version":"1"}}}));
    assert!(initialized["result"]["protocolVersion"].is_string());
    let opened = live.call(
        Command::Open {
            path: path.to_string_lossy().into_owned(),
        },
        false,
    );
    live.wait(opened);
    assert_eq!(live.app.control_state().pages, 2);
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
    live.call(
        Command::AddHighlight {
            page: 1,
            quads: vec![kinetic_pdf::control::PdfRect {
                left: 70.0,
                bottom: 715.0,
                right: 300.0,
                top: 735.0,
            }],
            comment: "MCP roundtrip".into(),
            color: [1.0, 0.9, 0.2],
        },
        true,
    );
    live.call(
        Command::InsertBlankPage {
            at: 2,
            size: [300.0, 400.0],
        },
        true,
    );
    live.call(
        Command::SetPageLabel {
            page: 2,
            label: Some("測定 – blank".into()),
        },
        true,
    );
    let destination = directory.path().join("output.pdf");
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
    let pages = live.call(Command::ListPages, true);
    let Some(Data::Pages(pages)) = pages.data else {
        panic!("missing pages")
    };
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[1].label.as_deref(), Some("測定 – blank"));
    let opened = live.call(
        Command::Open {
            path: destination.to_string_lossy().into_owned(),
        },
        false,
    );
    live.wait(opened);
    assert_eq!(live.app.control_state().pages, 3);
    // Exercise the standalone PowerShell runner against this same live MCP endpoint.
    let script_path = directory.path().join("demo.json");
    std::fs::write(
        &script_path,
        serde_json::to_vec(&serde_json::json!({
            "version":1,"window":null,"steps":[
                {"step":"command","command":{"command":"go_to_page","page":2}},
                {"step":"cue","caption":"測定 demo","shortcut":"Ctrl+K","pointer":[0.5,0.5]},
                {"step":"command","command":{"command":"invoke","action":"quick_access"}},
                {"step":"pause","ms":300}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let runner = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/play-demo.ps1");
    let quoted = |path: &std::path::Path| path.to_string_lossy().replace('\'', "''");
    let code = format!("& '{}' -Endpoint '{}' -ScriptPath '{}' -Token (ConvertTo-SecureString $env:KINETIC_TEST_DEMO_TOKEN -AsPlainText -Force)",quoted(&runner),live.server.url(),quoted(&script_path));
    let token = live.auth.strip_prefix("Bearer ").unwrap().to_string();
    let (finished, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &code,
            ])
            .env("KINETIC_TEST_DEMO_TOKEN", token)
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        finished.send(output).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let output = loop {
        live.tick();
        if let Ok(output) = rx.try_recv() {
            break output;
        }
        assert!(
            Instant::now() < deadline,
            "PowerShell demo runner did not finish"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Demo complete"));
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
