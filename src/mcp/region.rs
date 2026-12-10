//! Region inspection - one MCP call that delivers an off-screen image of a sheet
//! or crop with its spatial context: positioned text lines and what is drawn over
//! it (markups `list`), all read against the same target and the image's region.
//!
//! The image is asked for again at delivery, so a render superseded or invalidated
//! (for example by an erasure) while the text was read is never handed out.
//!
//! PATH: src/mcp/region.rs
//! CONSUMED BY: src/mcp/mod.rs (discovery and dispatch)
use super::*;
use control::markups::Request as Markups;
use control::{Command, Data, DocumentTarget, Error, ErrorCode, PdfRect, Request, Response, TextDetail};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const NAME: &str = "kinetic_inspect_region";

/// Text lines returned with the image; follow the text's `next_offset` for more.
const LINES: u32 = 32;
/// Markups returned with the image; follow their `next_offset` for more.
const MARKUPS: u32 = 24;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// One-based displayed sheet.
    page: u32,
    /// Omit for a page overview; otherwise use unrotated PDF-point bounds.
    region: Option<PdfRect>,
    /// Alternatively zoom into a pixel rectangle on a previous render of this sheet.
    from_render: Option<control::RenderRegion>,
    /// A ceiling from 1 to 600; the image also fits a 1,568-pixel long edge.
    dpi: Option<f64>,
    /// Also draw unsaved markups and measurements, to check an edit before saving.
    #[serde(default)]
    include_unsaved: bool,
    /// Optional context beside the PNG. Omit for both; [] skips both reads.
    include: Option<Vec<ContextPart>>,
    /// Add bounds_px [left, top, right, bottom] on each positioned text line,
    /// relative to this PNG (rotation and crop applied). PDF bounds stay exact.
    #[serde(default)]
    displayed_bounds: bool,
    target: Option<DocumentTarget>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ContextPart { Text, Markups }

pub(super) fn tool() -> Tool {
    let schema = schemars::schema_for!(Input).to_value();
    let description = "See what is here: returns one page or crop image with up to 32 positioned text lines and up to 24 markups, highlights and measurements (ids and bounds) in the same crop. Use for visual tasks; prefer kinetic_read_page for text alone.";
    let mut tool = Tool::new(NAME, description, Arc::new(serde_json::from_value(schema).expect("object schema")));
    tool.annotations = Some(ToolAnnotations::new().read_only(true));
    tool
}

/// What the region holds, or the reason it could not be read: the image is still
/// worth having while the document's markups load.
fn markups_or_error(result: control::Result) -> Value {
    match result {
        Ok(response) => json!(response.data),
        Err(error) => json!({"error": error}),
    }
}

impl Handler {
    pub(super) async fn inspect_region(&self, args: Map<String, Value>, cancel: &CancellationToken) -> Result<CallToolResponse, ErrorData> {
        let input: Input = serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let result = match self.inspect_crop(input, cancel).await {
            Ok(result) => result,
            Err(error) => CallToolResult::structured_error(json!({"error": error})),
        };
        Ok(result.into())
    }

    async fn inspect_crop(&self, input: Input, cancel: &CancellationToken) -> Result<CallToolResult, Error> {
        let end = Instant::now() + Duration::from_secs(25);
        let target = match input.target {
            Some(target) => target,
            None => self.current_target(end, cancel).await?,
        };
        let request = |command| Request { command, target: Some(target.clone()) };
        let render = Command::RenderPage { page: input.page, region: input.region, from_render: input.from_render, dpi: input.dpi, include_unsaved: input.include_unsaved };
        let submitted = self.submit(request(render), end, cancel).await?;
        let rendered = self.wait_operation(submitted, end, cancel).await?;
        let operation = rendered.operation.ok_or_else(|| Error::new(ErrorCode::Failed, "Missing render operation"))?;
        if operation.status == control::OperationStatus::Pending {
            let next = "Use kinetic_control poll_operation for the pending image; then read_text and markups list on its region if needed.";
            return Ok(CallToolResult::structured(json!({"target": target, "operation": operation, "next": next})));
        }
        let Some(Data::Render(render)) = rendered.data else {
            return Err(Error::new(ErrorCode::Failed, "Missing render metadata"));
        };
        // The bounded reads, on exactly the image's region; the caller pages on
        // from here without another image.
        let region = Some(render.region);
        let lines = Command::ReadText { page: input.page, detail: TextDetail::Lines, region, offset: 0, limit: Some(LINES) };
        let includes = |part| input.include.as_ref().is_none_or(|v| v.contains(&part));
        let mut body = json!({"target": target, "render": render});
        if includes(ContextPart::Text) {
            match self.read_text_now(request(lines), end, cancel).await? {
                Ok(text) => {
                    body["text"] = json!(text);
                    if input.displayed_bounds {
                        use crate::raster::assistant::{project, rect};
                        for (i, line) in text.lines.iter().enumerate() {
                            if let Some(r) = &line.bounds {
                                let px = |x: f32, y: f32| project(render.pdf_to_pixel, [x.into(), y.into()]);
                                let bounds = rect(px(r.left, r.bottom), px(r.right, r.top));
                                body["text"]["lines"][i]["bounds_px"] = json!(bounds.map(|n| (n * 100.).round() / 100.));
                            }
                        }
                    }
                }
                Err(waited) => {
                    let next = "Poll the render operation for its PNG. Poll the text operation, then repeat read_text with the render region.";
                    return Ok(CallToolResult::structured(json!({"target": target, "render_operation": operation, "text_operation": waited.operation, "next": next})));
                }
            }
        }
        if includes(ContextPart::Markups) {
            let list = Markups::List { page: Some(input.page), region, layer: None, kinds: Vec::new(), preset: None, label: None, vertices: false, totals: None, offset: 0, limit: Some(MARKUPS) };
            body["markups"] = markups_or_error(self.submit(request(Command::Markups { request: list }), end, cancel).await);
        }
        let latest = self.submit(request(Command::PollOperation { id: operation.id }), end, cancel).await?;
        let png = latest.image_png.ok_or_else(|| Error::new(ErrorCode::Unavailable, "Image expired or was invalidated; inspect the region again"))?;
        let mut result = CallToolResult::structured(body);
        result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png), "image/png"));
        Ok(result)
    }

    /// The open document's target, for a call that gave none.
    async fn current_target(&self, end: Instant, cancel: &CancellationToken) -> Result<DocumentTarget, Error> {
        let inspected = self.submit(Request { command: Command::Inspect, target: None }, end, cancel).await?;
        inspected.state.document.ok_or_else(|| Error::new(ErrorCode::Unavailable, "No open PDF"))
    }

    /// The text `lines` reads, waiting for the page's text to load; the pending
    /// response when it is still loading at `end`.
    async fn read_text_now(&self, lines: Request, end: Instant, cancel: &CancellationToken) -> Result<Result<control::text::TextRead, Response>, Error> {
        let mut text = self.submit(lines.clone(), end, cancel).await?;
        if text.operation.is_some() {
            let waited = self.wait_operation(text, end, cancel).await?;
            if waited.operation.as_ref().is_some_and(|op| op.status == control::OperationStatus::Pending) {
                return Ok(Err(waited));
            }
            text = self.submit(lines, end, cancel).await?;
        }
        match text.data {
            Some(Data::Text(text)) => Ok(Ok(text)),
            _ => Err(Error::new(ErrorCode::Busy, "Text is still loading; retry the region")),
        }
    }
}
