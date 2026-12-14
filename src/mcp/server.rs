//! Loopback-only MCP and raw image ingress. Both use the same broker admission.
//!
//! PATH: src/mcp/server.rs
//! CONSUMED BY: elected broker owner; no per-window HTTP listener or token
use super::{broker::{Op, Owner, Payload}, RouterHandler};
use crate::control::{content::MAX_CHUNK_BYTES, DocumentTarget};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const IMAGE_ROUTE: &str = "/image-chunk";

#[derive(Clone, Copy)]
pub(super) struct Admission(pub u64);
pub(super) async fn serve(listener: tokio::net::TcpListener, owner: Arc<Owner>) -> std::io::Result<()> {
    let address = listener.local_addr()?;
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = false;
    config.json_response = true;
    config.max_request_body_bytes = 2 * 1024 * 1024;
    config.allowed_hosts = vec![address.to_string()];
    config.allowed_origins = vec![format!("http://{address}")];
    let routes = owner.clone();
    let service = StreamableHttpService::new(
        move || Ok(RouterHandler { owner: routes.clone() }),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let ingress=Ingress {owner,host:address.to_string(),slots:Arc::new(tokio::sync::Semaphore::new(8))};
    let router = axum::Router::new().nest_service("/mcp", service)
        .route(IMAGE_ROUTE, axum::routing::post(image_chunk))
        .with_state(ingress.owner.clone())
        .layer(middleware::from_fn_with_state(ingress, authenticate));
    axum::serve(super::broker::ingress::Connections::new(listener), router.into_make_service()).await
}
#[derive(Clone)]
struct Ingress {owner:Arc<Owner>,host:String,slots:Arc<tokio::sync::Semaphore>}
async fn authenticate(
    State(ingress): State<Ingress>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let _slot=ingress.slots.try_acquire().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?;
    let mut header=request.headers_mut().remove("authorization").ok_or(StatusCode::UNAUTHORIZED)?;
    header.set_sensitive(true);
    let epoch = ingress.owner.authenticate(header.as_bytes()).ok_or(StatusCode::UNAUTHORIZED)?;
    drop(header);
    if request.headers().get("host").map(|v|v.as_bytes())!=Some(ingress.host.as_bytes()){return Err(StatusCode::FORBIDDEN);}
    let limit = if request.uri().path() == IMAGE_ROUTE { MAX_CHUNK_BYTES } else { 2 * 1024 * 1024 };
    let (mut parts,body)=request.into_parts();
    let bytes=tokio::time::timeout(std::time::Duration::from_secs(5),axum::body::to_bytes(body,limit)).await.map_err(|_|StatusCode::REQUEST_TIMEOUT)?.map_err(|_|StatusCode::PAYLOAD_TOO_LARGE)?;
    parts.extensions.insert(Admission(epoch));
    Ok(next.run(Request::from_parts(parts,axum::body::Body::from(bytes))).await)
}

/// Optional native-client transport, not a new file reader or a general command endpoint.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkHeader {
    window_id: String,
    target: DocumentTarget,
    upload_id: Option<String>,
    offset: usize,
    total_bytes: usize,
}

async fn image_chunk(
    State(owner): State<Arc<Owner>>,
    axum::Extension(Admission(epoch)): axum::Extension<Admission>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::Json<serde_json::Value>, StatusCode> {
    // Unlike /mcp, this route never needs to accept a browser origin.
    if headers.contains_key("origin") { return Err(StatusCode::FORBIDDEN); }
    if headers.get("content-type").map(|v| v.as_bytes()) != Some(b"application/octet-stream") || headers.contains_key("content-encoding") {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let raw = headers.get("kinetic-upload").ok_or(StatusCode::BAD_REQUEST)?;
    if raw.len() > 4096 || headers.get_all("kinetic-upload").iter().count() != 1 || body.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let ChunkHeader { window_id, target, upload_id, offset, total_bytes } = serde_json::from_slice(raw.as_bytes()).map_err(|_| StatusCode::BAD_REQUEST)?;
    if window_id.is_empty() || window_id != target.instance { return Err(StatusCode::BAD_REQUEST); }
    let op = Op::Upload { target, upload_id, offset, total_bytes, bytes: body.into() };
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    let result = owner.run(epoch, Some(&window_id), Some(&window_id), op, &cancel).await;
    match result {
        Ok((_, Payload::Tool(reply))) => reply.structured_content.map(axum::Json).ok_or(StatusCode::INTERNAL_SERVER_ERROR),
        Ok(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Err(error) => Ok(axum::Json(serde_json::json!({"error":error}))),
    }
}

pub(super) fn equal(a: &[u8], b: &[u8]) -> bool {
    let (Ok(a),Ok(b))=(<&[u8;64]>::try_from(a),<&[u8;64]>::try_from(b)) else {return false;};
    // Fixed public length. Use the volatile optimization barrier from the
    // subtle constant-time choice pattern rather than allowing a memcmp rewrite.
    let mut diff=0u8;
    for i in 0..64 {
        let byte=a[i]^b[i];
        // SAFETY: byte is initialized and lives through the read. All 64 reads
        // are observable, regardless of the index of the first mismatch.
        diff |= unsafe {std::ptr::read_volatile(&byte)};
    }
    diff==0
}

#[cfg(test)]
#[test]
fn bearer_equality_requires_all_64_bytes(){
    let key=[42u8;64];assert!(equal(&key,&key));assert!(!equal(&key[..63],&key[..63]));
    for index in 0..64{let mut other=key;other[index]^=1;assert!(!equal(&key,&other));}
}
