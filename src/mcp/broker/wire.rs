//! Length-limited, single-exchange messages for authenticated broker pipes.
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
        format!("kinetic-broker/1/{}/{digest}", env!("CARGO_PKG_VERSION"))
    })
}
#[derive(Serialize, Deserialize)]
pub(super) enum Hello {
    Join { version: String, id: String, callback: u64 },
    Manage { version: String, action: Action },
}
#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Action {
    Rotate,
    Revoke,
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
    Fence { next: u64 },
}
#[derive(Serialize, Deserialize)]
pub(super) struct Call {
    pub grant: Grant,
    pub epoch: u64,
    pub nonce: u64,
    pub expires_ms: u64,
    pub op: Op,
}
impl Call {
    pub fn new(grant: Grant, epoch: u64, nonce: u64, op: Op) -> Self {
        Self { grant, epoch, nonce, expires_ms: ticks() + 34_000, op }
    }
}
pub(super) fn ticks() -> u64 {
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
    let n = r.read_u32().await? as usize;
    if n > cap {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Broker frame too large"));
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf).map_err(io::Error::other)
}
pub(super) async fn write<T: Serialize>(w: &mut (impl AsyncWrite + Unpin), data: &T, cap: usize) -> io::Result<()> {
    let bytes = serde_json::to_vec(data).map_err(io::Error::other)?;
    if bytes.len() > cap {
        return Err(io::Error::other("Broker frame exceeds the response limit; request a smaller result"));
    }
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await
}
