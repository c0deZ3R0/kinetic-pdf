//! Editable clip roundtrip through the live MCP tools, using two colored landmarks.
//! PATH: tests/control_live/clips.rs
//! CONSUMED BY: tests/control_live.rs (isolated app, worker, and synthetic broker).
use super::*;
use serde_json::json;
#[path = "clips/images.rs"]
mod images;

pub(super) fn roundtrip(live: &mut Live, dir: &std::path::Path) {
    let path = dir.join("clip-source.pdf");
    let saved = dir.join("clip-result.pdf");
    let source = common::build_pdf_with_first_page_content(
        &[90],
        &[Some([36., 30., 580., 750.])],
        &[],
        "q 1 0 0 rg 154 254 12 12 re f 0 0 1 rg 454 254 12 12 re f Q\n",
    );
    std::fs::write(&path, &source).unwrap();
    let open = |l: &mut Live, path: &std::path::Path| {
        let r = l.call(
            Command::Open {
                path: path.to_string_lossy().into_owned(),
            },
            false,
        );
        l.wait(r);
    };
    open(live, &path);
    live.read(1, TextDetail::Lines, None);
    let original_sheet = |l: &mut Live| image_result(&l.call_raw(Command::RenderPage {
        page: 1, region: Some(PdfRect { left:100., bottom:200., right:550., top:500. }),
        from_render:None, dpi:Some(72.), include_unsaved:true,
    },true)).2;
    let before = original_sheet(live);
    live.call(
        Command::Sheets {
            request: sheets::Request::InsertBlank {
                at: 2,
                size: [3000., 4000.],
            },
        },
        true,
    );
    // Independent of scale/reference placement: first reproduce the blank-sheet bug
    // using only the original centre-based placement API and a single red square.
    let plain = tool(
        live,
        "kinetic_content",
        json!({"operation":"clip","page":1,"region":{"rect":{"left":150,"bottom":250,"right":170,"top":270}},"place_at":{"page":2,"at":[500,500]}}),
    );
    let Data::Content(kinetic_pdf::control::content::Reply::Lift { placed, .. }) =
        area_data(&plain)
    else {
        panic!("{plain}")
    };
    assert_eq!(placed.len(), 1);
    for include_unsaved in [false, true] {
        let (_, meta, pixels) = image_result(&live.call_raw(
            Command::RenderPage {
                page: 2,
                region: Some(PdfRect {
                    left: 490.,
                    bottom: 490.,
                    right: 510.,
                    top: 510.,
                }),
                from_render: None,
                dpi: Some(72.),
                include_unsaved,
            },
            true,
        ));
        let i = 3 * ((meta.size_px[1] / 2) * meta.size_px[0] + meta.size_px[0] / 2) as usize;
        assert_eq!(
            &pixels[i..i + 3],
            if include_unsaved {
                &[255, 0, 0]
            } else {
                &[255, 255, 255]
            }
        );
    }
    live.call(
        Command::Invoke {
            action: Action::Undo,
        },
        true,
    );
    let got = tool(
        live,
        "kinetic_content",
        json!({"operation":"clip","page":1,"region":{"rect":{"left":100,"bottom":200,"right":550,"top":500}},"place_at":{"page":2,"at":[2000,3000],"source_point":[160,260],"scale":1./3.}}),
    );
    let Data::Content(kinetic_pdf::control::content::Reply::Lift { placed, .. }) = area_data(&got)
    else {
        panic!("{got}")
    };
    let id = &placed[0];
    let list = |l: &mut Live| {
        let got = tool(
            l,
            "kinetic_read_markups",
            json!({"operation":"list","page":2,"vertices":true}),
        );
        let Data::Markups(MarkupsReply::Listed { items, .. }) = area_data(&got) else {
            panic!("{got}")
        };
        items.into_iter().find(|i| &i.id == id).unwrap()
    };
    let bounds = |l: &mut Live, s: f64, shift: f32| {
        let i = list(l);
        assert!((i.clip_scale.unwrap() - s).abs() < 0.00001);
        let b = i.bounds.unwrap();
        assert!(
            (b.left - (2000. + shift - 60. * s as f32)).abs() < 0.1
                && (b.right - (2000. + shift + 390. * s as f32)).abs() < 0.1
                && (b.bottom - (3000. - 60. * s as f32)).abs() < 0.1,
            "{b:?}"
        );
    };
    let region = PdfRect {
        left: 1960.,
        bottom: 2960.,
        right: 2220.,
        top: 3140.,
    };
    let render = |l: &mut Live, unsaved: bool| {
        image_result(&l.call_raw(
            Command::RenderPage {
                page: 2,
                region: Some(region),
                from_render: None,
                dpi: Some(72.),
                include_unsaved: unsaved,
            },
            true,
        ))
    };
    let colors = |meta: &RenderRead, buf: &[u8], x: f64| {
        let [a, b, c, d, e, f] = meta.pdf_to_pixel;
        for (x, rgb) in [(2000., [255, 0, 0]), (x, [0, 0, 255])] {
            let i = 3
                * ((d * x + e * 3000. + f).floor() as usize * meta.size_px[0] as usize
                    + (a * x + b * 3000. + c).floor() as usize);
            assert_eq!(&buf[i..i + 3], &rgb, "landmark at {x},3000");
        }
    };
    bounds(live, 1. / 3., 0.);
    assert!(render(live, false).2.iter().all(|v| *v == 255));
    let (_, meta, pixels) = render(live, true);
    colors(&meta, &pixels, 2100.);
    for (name, args) in [
        (
            "kinetic_inspect_region",
            json!({"page":2,"region":region,"dpi":72,"include_unsaved":true}),
        ),
        (
            "kinetic_content",
            json!({"target":live.app.control_state().document,"request":{"operation":"clip","page":2,"region":{"rect":region},"image":true}}),
        ),
    ] {
        let r=live.rpc(json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":name,"arguments":args}}));
        let r = &r["result"];
        assert_ne!(r["isError"], true, "{name}: {}", r["structuredContent"]);
        let meta = &r["structuredContent"]["render"];
        let meta: RenderRead =
            serde_json::from_value(meta.get("value").unwrap_or(meta).clone()).unwrap();
        let block = r["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "image")
            .unwrap();
        let bytes = BASE64_STANDARD
            .decode(block["data"].as_str().unwrap())
            .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buf).unwrap();
        colors(&meta, &buf, 2100.);
    }
    assert!(live.app.control_state().dirty && !saved.exists());
    assert_eq!(std::fs::read(&path).unwrap(), source);
    let r = live.call(
        Command::SaveAs {
            path: saved.to_string_lossy().into_owned(),
            overwrite: false,
        },
        true,
    );
    live.wait(r);
    open(live, &saved);
    assert_eq!(original_sheet(live), before, "the source sheet must not change");
    live.read(2, TextDetail::Lines, None);
    bounds(live, 1. / 3., 0.);
    let (_, meta, after) = render(live, true);
    colors(&meta, &after, 2100.);
    assert_eq!(pixels, after);
    let reshape = |l: &mut Live, change| {
        tool(
            l,
            "kinetic_markups",
            json!({"operation":"reshape","items":[{"page":2,"id":id,"change":change}]}),
        );
    };
    let scale = json!({"type":"set_scale","scale":0.5,"about":[2000,3000]});
    reshape(live, scale.clone());
    bounds(live, 0.5, 0.);
    let (_, meta, buf) = render(live, true);
    colors(&meta, &buf, 2150.);
    live.call(
        Command::Invoke {
            action: Action::Undo,
        },
        true,
    );
    bounds(live, 1. / 3., 0.);
    live.call(
        Command::Invoke {
            action: Action::Redo,
        },
        true,
    );
    reshape(live, scale);
    bounds(live, 0.5, 0.);
    reshape(live, json!({"type":"move","by":[10,0]}));
    bounds(live, 0.5, 10.);
    // Leave the fixture clean before opening the other workflows' input.
    let r = live.call(
        Command::SaveAs {
            path: dir.join("clip-edited.pdf").to_string_lossy().into_owned(),
            overwrite: false,
        },
        true,
    );
    live.wait(r);
    images::roundtrip(live, dir);
}
