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
    let router =
        axum::Router::new().nest_service("/mcp", service).layer(middleware::from_fn_with_state(owner, authenticate));
    axum::serve(listener, router).await
}
async fn authenticate(
    State(owner): State<Arc<Owner>>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let header = request.headers().get("authorization").ok_or(StatusCode::UNAUTHORIZED)?;
    let epoch = owner.authenticate(header.as_bytes()).ok_or(StatusCode::UNAUTHORIZED)?;
    request.extensions_mut().insert(Admission(epoch));
    Ok(next.run(request).await)
}
pub(super) fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (&x, &y)| diff | (x ^ y)) == 0
}
