//! Bounded broker pipe messages. Upload calls alone carry a second raw byte frame.
//!
//! PATH: src/mcp/broker/wire.rs
//! CONSUMED BY: broker registration, Settings control and per-window dispatch
use super::registry::Grant;
use rmcp::model::{CallToolResult, JsonObject};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) const REQUEST: usize = 2 * 1024 * 1024 + 1024;
pub(super) const REPLY: usize = 32 * 1024 * 1024;
pub(super) const SMALL: usize = 8192;
pub(super) fn version() -> &'static str {
    use sha2::{Digest, Sha256};
    static WIRE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    WIRE.get_or_init(|| {
        let schema = serde_json::to_vec(&crate::mcp::all_tools()).expect("static MCP tool schemas");
        let digest: String = Sha256::digest(schema).iter().map(|b| format!("{b:02x}")).collect();
        format!("kinetic-broker/4/{}/{digest}", env!("CARGO_PKG_VERSION"))
    })
}
#[derive(Serialize, Deserialize)]
pub(super) enum Hello {
    Join { version: String, id: String, callback: u64, consent: super::vault::Consent },
    Manage { version: String, action: Action },
}
#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Action {
    Rotate,
    Revoke,
    EveryWindow,
    ThisWindowOnly,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Welcome {
    pub grant: Grant,
    pub epoch: u64,
    pub port: u16,
}
#[derive(Serialize, Deserialize)]
pub(crate) enum Op {
    Tool { name: String, args: JsonObject },
    Inspect,
    Upload {
        target: crate::control::DocumentTarget,
        upload_id: Option<String>,
        offset: usize,
        total_bytes: usize,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
}
#[derive(Serialize, Deserialize)]
pub(super) struct Call {
    pub grant: Grant,
    pub epoch: u64,
    pub nonce: u64,
    pub expires_ms: u64,
    pub op: Op,
    pub lease: Option<super::lease::LeaseId>,
}
impl Call {
    pub fn new(grant: Grant, epoch: u64, nonce: u64, op: Op) -> Self {
        Self { grant, epoch, nonce, expires_ms: ticks() + 34_000, op, lease: None }
    }
}
pub(super) fn ticks() -> u64 {
    // SAFETY: monotonic machine uptime query takes no pointers or handles.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
#[derive(Serialize, Deserialize)]
pub(super) struct Answer {
    pub grant: Grant,
    pub nonce: u64,
    pub result: Result<Payload, String>,
}
impl Answer {
    pub fn matches(&self, call: &Call) -> bool {
        self.grant == call.grant && self.nonce == call.nonce
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) enum Payload {
    Tool(CallToolResult),
    ProtocolError(rmcp::ErrorData),
    Row(serde_json::Value),
    Ack,
}

pub(super) async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin), cap: usize) -> io::Result<T> {
    serde_json::from_slice(&frame(r,cap).await?).map_err(io::Error::other)
}
pub(super) async fn from_writer<T: DeserializeOwned>(pipe:&mut tokio::net::windows::named_pipe::NamedPipeServer,peer:&super::pipe::Peer,cap:usize)->io::Result<T>{
    let bytes=frame(pipe,cap).await?;
    peer.check_writer(pipe)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
/// Keep binary chunks out of the JSON envelope on cross-window calls too.
pub(super) async fn write_call(w: &mut (impl AsyncWrite + Unpin), call: &Call) -> io::Result<()> {
    write(w, call, REQUEST).await?;
    if let Op::Upload { bytes, .. } = &call.op {
        if !(1..=crate::control::content::MAX_CHUNK_BYTES).contains(&bytes.len()) {
            return Err(io::Error::other("Invalid upload frame size"));
        }
        w.write_u32(bytes.len() as u32).await?;
        w.write_all(bytes).await?;
    }
    Ok(())
}

pub(super) async fn read_call(pipe: &mut tokio::net::windows::named_pipe::NamedPipeServer, peer: &super::pipe::Peer) -> io::Result<Call> {
    let mut call: Call = from_writer(pipe, peer, REQUEST).await?;
    if let Op::Upload { bytes, .. } = &mut call.op {
        *bytes = frame(pipe, crate::control::content::MAX_CHUNK_BYTES).await?;
        peer.check_writer(pipe)?;
    }
    Ok(call)
}

async fn frame(r:&mut (impl AsyncRead+Unpin),cap:usize)->io::Result<Vec<u8>>{
    let n = r.read_u32().await? as usize;
    if n > cap {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Broker frame too large"));
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}
/// Refuse the first write that crosses the logical wire budget, without allocating the excess.
fn encode<T:Serialize>(data:&T,cap:usize,w:impl io::Write)->io::Result<()> {
    struct Limited<W> {inner:W, left:usize}
    impl<W:io::Write> io::Write for Limited<W>{
        fn write(&mut self,b:&[u8])->io::Result<usize>{
            if b.len()>self.left{return Err(io::Error::other("Result exceeds the broker limit; the command may have run. Inspect before retrying"));}
            let n=self.inner.write(b)?;self.left-=n;Ok(n)
        }
        fn flush(&mut self)->io::Result<()>{self.inner.flush()}
    }
    serde_json::to_writer(Limited{inner:w,left:cap},data).map_err(io::Error::other)
}
pub(super) fn mirror(value:&serde_json::Value)->Result<String,String>{
    let mut bytes=Vec::new();encode(value,REPLY,&mut bytes).map_err(|e|e.to_string())?;
    Ok(String::from_utf8(bytes).expect("JSON serializer writes UTF-8"))
}
pub(super) fn check_size<T:Serialize>(data:&T,cap:usize)->io::Result<()>{encode(data,cap,io::sink())}
pub(super) async fn write<T: Serialize>(w: &mut (impl AsyncWrite + Unpin), data: &T, cap: usize) -> io::Result<()> {
    let mut bytes=Vec::new();
    encode(data,cap,&mut bytes)?;
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_encoding_never_writes_past_the_cap_and_bad_frames_are_refused(){
        let mut out=Vec::new();let huge="x".repeat(4096);
        assert!(encode(&huge,32,&mut out).is_err());assert!(out.len()<=32);
        assert!(check_size(&huge,32).is_err());
        super::super::runtime().unwrap().block_on(async {
            for bytes in [&[0,0,1,0][..],&[0,0,0,2,b'{'][..],&[0,0,0,1,b'}'][..]] {
                assert!(read::<serde_json::Value>(&mut &bytes[..],8).await.is_err());
            }
        });
    }
}
