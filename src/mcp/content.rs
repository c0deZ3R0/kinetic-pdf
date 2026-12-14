//! MCP tool for the content area: `kinetic_content`, which erases, cuts, clips
//! and pastes page regions, imports images and adjusts raster clips and masks.
//!
//! A cut or clip is lifted in the background. The tool waits for it (up to
//! 25 seconds, asking `status`), and for a clip asked for as an image, waits
//! for the render and attaches the PNG, so either is one call. Replies are
//! `{target, dirty, data}` as the other area tools give, with `lift` added for
//! a cut or clip. Image writes return an operation to poll; large images
//! are staged in bounded chunks by the selected window. No document logic lives here.
//!
//! PATH: src/mcp/content.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::content::{ImagePayload, LiftStatus, Reply, Request as Content, MAX_IMAGE_REQUEST_BYTES};
use control::{Command, Data, DocumentTarget, Error, ErrorCode, Request};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const NAME: &str = "kinetic_content";

/// How long a call waits for a cut or clip to be lifted and rendered.
const WAIT: Duration = Duration::from_secs(25);
/// How often it asks meanwhile.
const POLL: Duration = Duration::from_millis(50);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Call {
    /// The document target from the latest inspect or reply. Required except
    /// for `status`.
    target: Option<DocumentTarget>,
    #[serde(deserialize_with = "read_content")]
    #[schemars(schema_with = "content_schema")]
    request: Content,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
enum WireImage {
    Png { data_base64: String },
    Jpeg { data_base64: String },
    Svg { text: String },
    Upload { upload_id: String },
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum ImageRequest {
    InsertImage { page: u32, image: WireImage, at: [f32; 2], width: Option<f64>, rotation: Option<f64> },
    ReplaceImage { id: String, image: WireImage },
}

fn decode_image(image: WireImage) -> Result<ImagePayload, String> {
    let bounded = |text: &str| {
        if text.is_empty() { Err("Image data is empty".to_owned()) }
        else if text.len() > MAX_IMAGE_REQUEST_BYTES { Err("Image payload exceeds the 2 MiB MCP request limit (including base64 and JSON)".to_owned()) }
        else { Ok(()) }
    };
    let decode = |data: String| {
        bounded(&data)?;
        BASE64_STANDARD.decode(data).map_err(|e| format!("Invalid image data_base64: {e}"))
    };
    Ok(match image {
        WireImage::Png { data_base64 } => ImagePayload::Png { bytes: decode(data_base64)? },
        WireImage::Jpeg { data_base64 } => ImagePayload::Jpeg { bytes: decode(data_base64)? },
        WireImage::Upload { upload_id } => ImagePayload::Upload { upload_id },
        WireImage::Svg { text } => { bounded(&text)?; ImagePayload::Svg { bytes: text.into_bytes() } }
    })
}

fn read_content<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Content, D::Error> {
    use serde::de::Error as _;
    let value = Value::deserialize(deserializer)?;
    if matches!(value.get("operation").and_then(Value::as_str), Some("insert_image" | "replace_image")) {
        let request = serde_json::from_value(value).map_err(D::Error::custom)?;
        Ok(match request {
            ImageRequest::InsertImage { page, image, at, width, rotation } => Content::InsertImage { page, image: decode_image(image).map_err(D::Error::custom)?, at, width, rotation },
            ImageRequest::ReplaceImage { id, image } => Content::ReplaceImage { id, image: decode_image(image).map_err(D::Error::custom)? },
        })
    } else {
        serde_json::from_value(value).map_err(D::Error::custom)
    }
}

fn content_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = Content::json_schema(generator);
    let image = generator.subschema_for::<WireImage>().to_value();
    let branches = schema.get_mut("oneOf").and_then(Value::as_array_mut).expect("tagged content request schema");
    for branch in branches {
        // Clip's `image` is a boolean, not an image payload.
        if branch.pointer("/properties/image/$ref").is_some() {
            branch["properties"]["image"] = image.clone();
        }
    }
    schema
}

pub(super) fn tools() -> Vec<Tool> {
    let schema = serde_json::from_value(schemars::schema_for!(Call).to_value()).expect("object schema");
    let tool = Tool::new(
        NAME,
        "Change a page's own drawing as the Erase, Cut and Clip tools do. erase covers a region of the drawing with paper (markups stay); cut copies that drawing to the clipboard and erases it, and with place_at puts it down elsewhere; clip copies a region with everything over it, with place_at puts it down as a clip markup, and with image returns a PNG of it; paste puts the clipboard down. Regions are a rect or an outline in unrotated PDF points. place_batch captures up to 16 regions from one initial document state, then places them together as one undo step without changing the clipboard. Poll the returned operation or cancel_batch while pending. Edits are saved only when the file is. After an erase, renders and vector reads of that page are refused until the file is saved. insert_image places an editable clip at a centre in unrotated PDF points; optional width is in points and rotation is the absolute PDF counterclockwise angle. replace_image swaps the art by markup id without moving the visible frame. inspect_image reads raster settings; adjust_image patches colours, opacity, tint or polygon mask by id (validate_only supported). Poll the returned operation; its one-item receipt contains the id and, for inspect/adjust, effects. No image operation uses the clipboard or a temporary file. Send PNG or JPEG as data_base64, or SVG as text. For larger images use upload_image (1 MiB decoded chunks, 32 MiB total, SVG 2 MiB), then image {format:upload, upload_id:...} once complete. One single-use upload per window, expires after five idle minutes. Native clients can also stage raw bytes via the authenticated /image-chunk endpoint (docs/AUTOMATION.md). No paths. The entire MCP request is limited to 2 MiB including base64 and JSON; rasters are also limited to 16,777,216 pixels. SVG supports solid paths, primitives, groups, transforms and simple strokes with fill/stroke opacity; no text, gradients, masks, filters, embedded images or external resources.",
        Arc::new(schema),
    );
    vec![tool.annotate(ToolAnnotations::new().destructive(true))]
}

pub(super) fn owns(name: &str) -> bool {
    name == NAME
}

impl Handler {
    pub(super) async fn content_tool(&self, _name: &str, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let call: Call = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let deadline = Instant::now() + WAIT;
        let started = self.submit(Request { command: Command::Content { request: call.request }, target: call.target }, deadline, cancel).await;
        let Ok(response) = &started else { return Ok(area_reply(started)) };
        let Some(Data::Content(Reply::Lifting { lift, render, .. })) = &response.data else { return Ok(area_reply(started)) };
        let (lift, render) = (*lift, render.clone());
        let outcome = async {
            let lifted = self.wait_lift(lift, deadline, cancel).await?;
            let image = match render {
                Some(operation) => Some(self.render_png(operation, deadline, cancel).await?),
                None => None,
            };
            Ok::<_, Error>((lifted, image))
        }
        .await;
        let response = started.expect("checked above");
        let result = match outcome {
            Ok((lifted, image)) => {
                let mut result = CallToolResult::structured(json!({"target": lifted.state.document, "dirty": lifted.state.dirty, "data": lifted.data, "started": response.data}));
                if let Some((metadata, png)) = image {
                    if let Some(object) = result.structured_content.as_mut().and_then(Value::as_object_mut) {
                        object.insert("render".into(), metadata);
                    }
                    result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png), "image/png"));
                }
                result
            }
            Err(e) => CallToolResult::structured_error(json!({"error": e, "started": response.data, "next": "Ask kinetic_content status with this lift to see whether it finished"})),
        };
        Ok(result.into())
    }

    /// Asks `status` until lift `lift` is done or failed.
    async fn wait_lift(&self, lift: u64, deadline: Instant, cancel: &CancellationToken) -> control::Result {
        loop {
            let status = Request { command: Command::Content { request: Content::Status { lift } }, target: None };
            let response = self.submit(status, deadline, cancel).await?;
            match &response.data {
                Some(Data::Content(Reply::Lift { status: LiftStatus::Lifting, .. })) => {}
                Some(Data::Content(Reply::Lift { status: LiftStatus::Failed, error, .. })) => {
                    return Err(Error::new(ErrorCode::Failed, error.clone().unwrap_or_else(|| "The lift failed".to_owned())));
                }
                _ => return Ok(response),
            }
            if Instant::now() + POLL >= deadline {
                return Err(Error::new(ErrorCode::Timeout, "Still lifting after 25 seconds"));
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// The finished render `operation`'s metadata and PNG.
    async fn render_png(&self, operation: control::Operation, deadline: Instant, cancel: &CancellationToken) -> std::result::Result<(Value, std::sync::Arc<[u8]>), Error> {
        loop {
            let poll = Request { command: Command::PollOperation { id: operation.id }, target: None };
            let latest = self.submit(poll, deadline, cancel).await?;
            let status = latest.operation.as_ref().map(|o| (o.status.clone(), o.error.clone()));
            match status {
                Some((control::OperationStatus::Complete, _)) => {
                    let png = latest.image_png.ok_or_else(|| Error::new(ErrorCode::Unavailable, "The image expired or was invalidated; clip again"))?;
                    return Ok((serde_json::to_value(&latest.data).unwrap_or_default(), png));
                }
                Some((control::OperationStatus::Failed, error)) => return Err(error.unwrap_or_else(|| Error::new(ErrorCode::Failed, "The image failed"))),
                _ => {}
            }
            if Instant::now() + POLL >= deadline {
                return Err(Error::new(ErrorCode::Timeout, "The image is still rendering; poll its operation with kinetic_control poll_operation"));
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_parses_strictly_and_is_marked_destructive() {
        let [tool]: [Tool; 1] = tools().try_into().ok().unwrap();
        assert_eq!(tool.annotations.as_ref().and_then(|a| a.destructive_hint), Some(true));
        let erase = json!({"request": {"operation": "erase", "page": 1, "region": {"rect": {"left": 0, "bottom": 0, "right": 10, "top": 10}}}});
        assert!(serde_json::from_value::<Call>(erase).is_ok());
        let cut = json!({"request": {"operation": "cut", "page": 1, "region": {"outline": [[0, 0], [10, 0], [5, 8]]}, "place_at": {"page": 2, "at": [100, 100]}}});
        assert!(serde_json::from_value::<Call>(cut).is_ok());
        let typo = json!({"request": {"operation": "erase", "page": 1, "regoin": {}}});
        assert!(serde_json::from_value::<Call>(typo).is_err());
    }

    #[test]
    fn chunk_bytes_are_decoded_before_dispatch_and_remain_base64_on_the_wire() {
        use control::content::MAX_CHUNK_BYTES;
        let call = |data: String| json!({"request":{"operation":"upload_image","offset":0,"total_bytes":MAX_CHUNK_BYTES,"data_base64":data}});
        let encoded = BASE64_STANDARD.encode(vec![42; MAX_CHUNK_BYTES]);
        let parsed: Call = serde_json::from_value(call(encoded.clone())).unwrap();
        assert!(matches!(&parsed.request, Content::UploadImage { bytes, .. } if bytes.len() == MAX_CHUNK_BYTES && bytes[0] == 42));
        assert_eq!(serde_json::to_value(&parsed.request).unwrap()["data_base64"], encoded);
        // One extra decoded byte may fit the same padded wire length.
        for data in [String::new(), "!?".into(), BASE64_STANDARD.encode(vec![0; MAX_CHUNK_BYTES + 1])] {
            assert!(serde_json::from_value::<Call>(call(data)).is_err());
        }
    }

    #[test]
    fn image_wire_schema_and_base64_are_strict_and_bounded() {
        let [tool]: [Tool; 1] = tools().try_into().ok().unwrap();
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert_eq!(schema.matches("#/$defs/WireImage").count(), 2);
        for word in ["insert_image", "replace_image", "inspect_image", "adjust_image", "mask", "brightness", "upload_image", "cancel_upload", "upload_id", "data_base64", "text", "rotation"] { assert!(schema.contains(word), "missing {word}"); }
        let insert = |image| json!({"request":{"operation":"insert_image","page":1,"at":[30,40],"image":image}});
        let call: Call = serde_json::from_value(insert(json!({"format":"png","data_base64":"AQID"}))).unwrap();
        assert!(matches!(call.request, Content::InsertImage { image: ImagePayload::Png { bytes }, .. } if bytes == [1,2,3]));
        for (image, reason) in [
            (json!({"format":"path","path":"local.png"}), "unknown variant"),
            (json!({"format":"png","data_base64":"!"}), "data_base64"),
            (json!({"format":"jpeg","data_base64":""}), "empty"),
            (json!({"format":"svg","text":"x".repeat(MAX_IMAGE_REQUEST_BYTES + 1)}), "2 MiB"),
            (json!({"format":"svg","text":"<svg/>","bytes":[1]}), "unknown field"),
            (json!({"format":"png","bytes":[1]}), "unknown field"),
        ] {
            let error = serde_json::from_value::<Call>(insert(image)).err().expect("invalid image payload");
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn a_cut_waits_for_its_lift_before_answering() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (client, inbox) = control::channel(|| {});
        let handler = Handler { client };
        let state: control::State = serde_json::from_value(json!({
            "instance": "test", "document": null, "path": null, "pages": 1, "current_page": 0, "zoom": 1.0, "scroll": [0, 0],
            "viewport": [0, 0], "dirty": true, "busy": false, "view_ready": true, "palette_open": false, "active_tool": null,
            "active_layer": null, "selected": [], "search_query": "", "search_complete": true, "can_undo": true, "can_redo": false
        }))
        .unwrap();
        let answers = std::thread::spawn(move || {
            let reply = |data: Reply| Ok(control::Response { state: state.clone(), data: Some(Data::Content(data)), operation: None, image_png: None });
            let lifting = |status| Reply::Lift { lift: 1, status, size_pt: Some([10.0, 10.0]), placed: Vec::new(), error: None };
            let replies = [reply(Reply::Lifting { lift: 1, erased: true, render: None }), reply(lifting(LiftStatus::Lifting)), reply(lifting(LiftStatus::Done))];
            for answer in replies {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let envelope = loop {
                    if let Some(envelope) = inbox.next() {
                        break envelope;
                    }
                    assert!(std::time::Instant::now() < deadline, "the tool stopped asking");
                    std::thread::sleep(Duration::from_millis(5));
                };
                envelope.finish(answer);
            }
        });
        let args = json!({"target": null, "request": {"operation": "cut", "page": 1, "region": {"rect": {"left": 0, "bottom": 0, "right": 10, "top": 10}}}});
        let Value::Object(args) = args else { unreachable!() };
        let result = runtime.block_on(handler.content_tool(NAME, args, &CancellationToken::new())).unwrap();
        answers.join().unwrap();
        let text = format!("{result:?}");
        assert!(text.contains("done") && text.contains("lifting"), "the finished lift, and how it started: {text}");
    }
}
