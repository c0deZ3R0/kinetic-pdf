//! One opt-in and its revocable destination queue, shared by local and pipe calls.
//!
//! PATH: src/mcp/broker/window.rs
//! CONSUMED BY: broker coordinator and window callback listener
use super::{pipe::Endpoint, registry::Grant, wire::*};
use crate::{control, mcp::Handler};
use rmcp::model::CallToolResponse;
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::windows::named_pipe::NamedPipeServer, sync::Semaphore, time::timeout};
use tokio_util::sync::CancellationToken;

// Queue deadlines use the remaining caller budget, not a fresh timeout after IPC.
// In particular a peer resuming from suspension cannot start an expired call.
tokio::task_local! { static RUN_UNTIL: u64; }
pub(in crate::mcp) fn queue_budget(requested: Duration) -> Duration {
    RUN_UNTIL.try_with(|limit| requested.min(Duration::from_millis(limit.saturating_sub(ticks())))).unwrap_or(requested)
}

struct Binding {
    grant: Grant,
    epoch: u64,
    admitted: Arc<AtomicBool>,
    handles: super::operations::Handles,
    lease: Option<(super::lease::LeaseId,Arc<super::lease::Lease>)>,
}
struct State {
    enabled: bool,
    current: Option<Binding>,
}
pub(super) struct Window {
    pub id: String,
    client: control::Client,
    state: Mutex<State>,
}
impl Window {
    pub fn new(id: String, client: control::Client) -> Self {
        Self { id, client, state: Mutex::new(State { enabled: true, current: None }) }
    }
    pub fn term(&self) -> Option<u64> {
        self.state.lock().unwrap().current.as_ref().map(|binding| binding.grant.term)
    }
    pub fn bind(&self, grant: Grant, epoch: u64) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        if !s.enabled {
            return Err("Access disabled".into());
        }
        if let Some(b) = s.current.take() {
            b.admitted.store(false, Ordering::Release);
        }
        s.current =
            Some(Binding { grant, epoch, admitted: Arc::new(AtomicBool::new(true)), handles: Default::default(), lease:None });
        Ok(())
    }
    pub fn clear(&self, disable: bool) {
        let mut s = self.state.lock().unwrap();
        if disable {
            s.enabled = false;
        }
        if let Some(b) = s.current.take() {
            b.admitted.store(false, Ordering::Release);
        }
    }
    pub async fn answer(&self,call:Call,cancel:CancellationToken)->Answer {
        let mut answer=Answer{grant:call.grant,nonce:call.nonce,result:self.execute(call,cancel).await};
        if let Err(e)=check_size(&answer,REPLY){answer.result=Err(e.to_string());}
        answer
    }
    pub async fn execute(&self, call: Call, cancel: CancellationToken) -> Result<Payload, String> {
        let expires_ms = call.expires_ms;
        if expires_ms <= ticks() {
            return Err("Request expired in transit; inspect before retrying".into());
        }
        RUN_UNTIL.scope(expires_ms, self.execute_current(call, cancel)).await
    }
    async fn execute_current(&self, mut call: Call, cancel: CancellationToken) -> Result<Payload, String> {
        let client = {
            let mut s = self.state.lock().unwrap();
            let b = s
                .current
                .as_mut()
                .filter(|b| b.grant == call.grant && b.epoch <= call.epoch)
                .ok_or("Access changed; list windows again")?;
            let lease_id=call.lease.ok_or("Missing credential lease")?;
            if !b.lease.as_ref().is_some_and(|(id,_)|*id==lease_id){
                let observer=lease_id.observer()?;
                if !observer.active(){return Err("Credential retired".into());}
                b.lease=Some((lease_id,Arc::new(observer)));
                b.epoch=call.epoch;
                b.handles=Default::default();
            }
            let lease=b.lease.as_ref().unwrap().1.clone();
            let local=b.admitted.clone();
            let admission=control::Admission::new(move ||local.load(Ordering::Acquire)&&lease.active());
            if !admission.active(){return Err("Credential retired".into());}
            if let Op::Tool {name,args}=&mut call.op {
                if let Err(e)=b.handles.request(name,args){return Ok(Payload::Tool(rmcp::model::CallToolResult::structured_error(serde_json::json!({"error":control::Error::new(control::ErrorCode::NotFound,e)}))));}
            }
            self.client.clone().scoped_admission(admission)
        };
        let handler = Handler { client };
        match call.op {
            Op::Upload { target, upload_id, offset, total_bytes, bytes } => {
                let request = control::Request {
                    target: Some(target),
                    command: control::Command::Content {
                        request: control::content::Request::UploadImage { upload_id, offset, total_bytes, bytes },
                    },
                };
                let result = handler.submit(request, tokio::time::Instant::now() + Duration::from_secs(25), &cancel).await;
                match crate::mcp::area_reply(result) {
                    CallToolResponse::Complete(reply) => Ok(Payload::Tool(reply)),
                    _ => Err("Unexpected non-final upload result".into()),
                }
            }
            Op::Inspect => {
                let request = control::Request { command: control::Command::Inspect, target: None };
                let result =
                    handler.submit(request, tokio::time::Instant::now() + Duration::from_secs(2), &cancel).await;
                let current = self.state.lock().unwrap();
                if !current.current.as_ref().is_some_and(|b| b.grant == call.grant && b.epoch == call.epoch) {
                    return Err("Access changed while listing windows; list again".into());
                }
                let state = match result {
                    Ok(reply) => reply.state,
                    Err(e) if matches!(e.code, control::ErrorCode::Timeout | control::ErrorCode::QueueFull) => {
                        return Ok(Payload::Row(serde_json::json!({"window_id": self.id, "unavailable": true})));
                    }
                    Err(e) => return Err(e.message),
                };
                let name = state
                    .path
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).file_name())
                    .map(|n| n.to_string_lossy());
                let mut pid = 0;
                // SAFETY: foreground HWND may be null; Win32 then returns zero. pid is writable.
                unsafe {
                    use windows_sys::Win32::UI::WindowsAndMessaging::*;
                    GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
                }
                Ok(Payload::Row(
                    serde_json::json!({"window_id":self.id,"document_name":name,"path":state.path,"pages":state.pages,
                    "current_page":(state.pages != 0).then_some(state.current_page),"dirty":state.dirty,"focused":pid == std::process::id()}),
                ))
            }
            Op::Tool { name, args } => match handler.dispatch(&name, args, &cancel).await {
                Ok(CallToolResponse::Complete(mut r)) => {
                    if let Some(data)=r.structured_content.as_mut(){
                        let mut s=self.state.lock().unwrap();
                        let b=s.current.as_mut().filter(|b| b.grant==call.grant && b.epoch==call.epoch).ok_or("Window access changed")?;
                        b.handles.reply(data,&self.id)?;
                        drop(s);
                        if let Some(block @ rmcp::model::ContentBlock::Text(_))=r.content.first_mut(){*block=rmcp::model::ContentBlock::text(mirror(data)?);}
                    }
                    Ok(Payload::Tool(r))
                }
                Err(e) => Ok(Payload::ProtocolError(e)),
                _ => Err("Unexpected non-final Kinetic tool result".into()),
            },
        }
    }
}

pub(super) fn callback_name(target: &str, callback: u64) -> String {
    format!("{target}/window/{callback:016x}")
}

pub(super) async fn callbacks(
    endpoint: Endpoint,
    mut listener: NamedPipeServer,
    window: Arc<Window>,
) -> io::Result<()> {
    // Bound private callback tasks as well as the public HTTP requests.
    let slots = Arc::new(Semaphore::new(9));
    loop {
        listener.connect().await?;
        let pipe = std::mem::replace(&mut listener, endpoint.create(false)?);
        let Ok(peer)=endpoint.verify_client(&pipe) else {continue};
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let window = window.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = timeout(Duration::from_secs(35), serve(window, pipe,peer)).await;
        });
    }
}
async fn serve(window: Arc<Window>, mut pipe: NamedPipeServer,peer:super::pipe::Peer) -> io::Result<()> {
    let call = read_call(&mut pipe, &peer).await?;
    // Exactly one request per connection. Local and remote use the same final reply budget.
    let answer = tokio::select! {
        result = window.answer(call, CancellationToken::new()) => result,
        _ = pipe.read_u8() => return Ok(()),
    };
    write(&mut pipe, &answer, REPLY).await?;
    // NamedPipeServer disconnect discards unread data. Keep the instance alive until ACK/EOF.
    let _ = pipe.read_u8().await;
    Ok(())
}
