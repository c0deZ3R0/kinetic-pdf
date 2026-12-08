//! Loopback-only MCP ingress. Each authenticated request carries its broker epoch.
//!
//! PATH: src/mcp/server.rs
//! CONSUMED BY: elected broker owner; no per-window HTTP listener or token
use super::{broker::Owner, RouterHandler};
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
    let router = axum::Router::new().nest_service("/mcp", service).layer(middleware::from_fn_with_state(ingress, authenticate));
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
    let (mut parts,body)=request.into_parts();
    let bytes=tokio::time::timeout(std::time::Duration::from_secs(5),axum::body::to_bytes(body,2*1024*1024)).await.map_err(|_|StatusCode::REQUEST_TIMEOUT)?.map_err(|_|StatusCode::PAYLOAD_TOO_LARGE)?;
    parts.extensions.insert(Admission(epoch));
    Ok(next.run(Request::from_parts(parts,axum::body::Body::from(bytes))).await)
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
