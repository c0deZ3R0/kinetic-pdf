//! Bound accepted HTTP connections including clients that never finish their headers.
//!
//! PATH: src/mcp/broker/ingress.rs
//! CONSUMED BY: src/mcp/server.rs before HTTP parsing or request admission
use axum::serve::Listener;
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Sleep,
};
pub(crate) struct Connections {
    socket: TcpListener,
    slots: Arc<Semaphore>,
}
impl Connections {
    pub fn new(socket: TcpListener) -> Self {
        Self {
            socket,
            slots: Arc::new(Semaphore::new(16)),
        }
    }
}
impl Listener for Connections {
    type Io = Connection;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Connection, SocketAddr) {
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("listener owns semaphore");
        let (io, addr) = Listener::accept(&mut self.socket).await;
        (
            Connection {
                io,
                _slot: slot,
                end: Box::pin(tokio::time::sleep(Duration::from_secs(75))),
            },
            addr,
        )
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}
#[cfg(test)]
#[tokio::test]
async fn acceptance_is_bounded_even_without_http_headers() {
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = socket.local_addr().unwrap();
    let mut listener = Connections {
        socket,
        slots: Arc::new(Semaphore::new(1)),
    };
    let _one = TcpStream::connect(addr).await.unwrap();
    let held = listener.accept().await;
    let _two = TcpStream::connect(addr).await.unwrap();
    tokio::select! {biased; _=listener.accept()=>panic!("accepted more than capacity"), _=std::future::ready(())=>{}}
    drop(held);
    tokio::time::timeout(Duration::from_secs(1), listener.accept())
        .await
        .unwrap();
}
pub(crate) struct Connection {
    io: TcpStream,
    _slot: OwnedSemaphorePermit,
    end: Pin<Box<Sleep>>,
}
impl Connection {
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.end.as_mut().poll(cx).is_ready() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}
impl AsyncRead for Connection {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_read(cx, b)
    }
}
impl AsyncWrite for Connection {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
