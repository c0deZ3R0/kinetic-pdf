//! Region inspection: deliver an off-screen image and its spatial context in one MCP call.
//!
//! PATH: src/mcp/region.rs
//! CONSUMED BY: the MCP handler. All subreads use the same target and visible crop.

use super::*;
use control::{Command, Data, DocumentTarget, Error, ErrorCode, PdfRect, Request, TextDetail};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(super) const NAME: &str = "kinetic_inspect_region";
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// One-based displayed sheet.
    page: u32,
    /// Omit for a page overview; otherwise use unrotated PDF-point bounds.
    region: Option<PdfRect>,
    /// Alternatively zoom into a pixel rectangle on a previous render of this sheet.
    from_render: Option<control::RenderRegion>,
    dpi: Option<f64>,
    /// Also draw unsaved markups and measurements, to check an edit before saving.
    #[serde(default)]
    include_unsaved: bool,
    target: Option<DocumentTarget>,
}

pub(super) fn tool() -> Tool {
    let schema=schemars::schema_for!(Input).to_value();
    let mut t=Tool::new(NAME,"See what is here: returns one page or crop image with positioned text and existing annotation IDs/bounds. Use for visual tasks; prefer kinetic_read_page for text alone.",Arc::new(serde_json::from_value(schema).expect("object schema")));
    t.annotations=Some(ToolAnnotations::new().read_only(true)); t
}

impl Handler {
    pub(super) async fn inspect_region(&self, args: Map<String,Value>, cancel: &CancellationToken) -> Result<CallToolResponse,ErrorData> {
        let input: Input=serde_json::from_value(Value::Object(args)).map_err(|e| ErrorData::invalid_params(e.to_string(),None))?;
        let end=Instant::now()+Duration::from_secs(25);
        let result=async {
            let target=match input.target {
                Some(t)=>t,
                None=>self.submit(Request {command:Command::Inspect,target:None},end,cancel).await?.state.document.ok_or_else(||Error::new(ErrorCode::Unavailable,"No open PDF"))?,
            };
            let request=|command|Request { command,target:Some(target.clone()) };
            let submitted=self.submit(request(Command::RenderPage {page:input.page,region:input.region,from_render:input.from_render,dpi:input.dpi,include_unsaved:input.include_unsaved}),end,cancel).await?;
            let rendered=self.wait_operation(submitted,end,cancel).await?;
            let op=rendered.operation.ok_or_else(||Error::new(ErrorCode::Failed,"Missing render operation"))?;
            if op.status==control::OperationStatus::Pending {
                return Ok(CallToolResult::structured(json!({"target":target,"operation":op,"next":"Use kinetic_control poll_operation for the pending image; then read_text and list_annotations on its region if needed."})));
            }
            let Some(Data::Render(render))=rendered.data else {return Err(Error::new(ErrorCode::Failed,"Missing render metadata"));};
            // Reuse the existing bounded reads and their paging contracts. The caller can
            // request more without generating another PNG. Read only this actual crop.
            let region=Some(render.region);
            let text_command=Command::ReadText {page:input.page,detail:TextDetail::Lines,region,offset:0,limit:Some(32)};
            let mut text=self.submit(request(text_command.clone()),end,cancel).await?;
            if text.operation.is_some() {
                let waited=self.wait_operation(text,end,cancel).await?;
                if waited.operation.as_ref().is_some_and(|o| o.status==control::OperationStatus::Pending) {
                    return Ok(CallToolResult::structured(json!({"target":target,"render_operation":op,"text_operation":waited.operation,"next":"Poll the render operation for its PNG. Poll the text operation, then repeat read_text with the render region."})));
                }
                text=self.submit(request(text_command),end,cancel).await?;
            }
            let Some(Data::Text(text))=text.data else {return Err(Error::new(ErrorCode::Busy,"Text is still loading; retry the region"));};
            let annotations=self.submit(request(Command::ListAnnotations {page:Some(input.page),region,offset:0,limit:Some(24)}),end,cancel).await?;
            // Ask for the retained image again at delivery: a superseding render or an
            // erasure during text extraction must not leak an old, held image.
            let latest=self.submit(request(Command::PollOperation {id:op.id}),end,cancel).await?;
            let png=latest.image_png.ok_or_else(||Error::new(ErrorCode::Unavailable,"Image expired or was invalidated; inspect the region again"))?;
            let mut result=CallToolResult::structured(json!({"target":target,"render":render,"text":text,"annotations":annotations.data}));
            result.content.push(ContentBlock::image(BASE64_STANDARD.encode(&png),"image/png"));
            Ok(result)
        }.await;
        Ok(match result {Ok(v)=>v,Err(e)=>CallToolResult::structured_error(json!({"error":e}))}.into())
    }
}
