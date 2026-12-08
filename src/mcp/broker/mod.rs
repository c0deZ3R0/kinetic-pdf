//! Per-user broker election, lifecycle and local-only Settings operations.
//!
//! PATH: src/mcp/broker/mod.rs
//! CONSUMED BY: src/mcp/server.rs, src/app/control.rs and Assistant Settings
pub(super) mod desktop;
mod test_connection;
#[cfg(test)]
mod tests;
pub use test_connection::TestConnection;
pub(super) mod ingress;
mod lease;
mod operations;
mod owner;
mod pipe;
mod registry;
pub(super) mod routing;
mod vault;
mod window;
mod wire;
use crate::control::Client;
pub(crate) use owner::Owner;
use owner::Route;
use pipe::Endpoint;
use std::{
    io,
    os::windows::io::AsRawSocket,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        windows::named_pipe::{NamedPipeClient, NamedPipeServer},
        TcpSocket,
    },
    sync::Semaphore,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
pub(super) use window::queue_budget;
use window::Window;
pub use wire::Action;
use wire::*;
pub(super) use wire::{Op, Payload};

pub struct Server {
    window: Arc<Window>,
    stop: CancellationToken,
    running: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
    generation: u64,
    target: String,
    visibility: Mutex<Option<lease::Lease>>,
    finished: Arc<AtomicBool>,
    url: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.window.clear(true);
        self.running.store(false, Ordering::Release);
        self.stop.cancel();
    }
}
impl Server {
    fn start_in(client: Client, instance: String, target: String) -> Result<Self, String> {
        let current = vault::Status::load(&target)?;
        let generation = current.map_or(0, |s| s.consent.generation);
        let (mut handle, rx) = Self::launch(
            client,
            instance,
            target,
            vault::Consent {
                every: false,
                generation,
            },
        )?;
        let port = rx
            .recv_timeout(Duration::from_secs(7))
            .map_err(|_| "Broker did not become ready; try again")??;
        handle.url = url(port);
        Ok(handle)
    }
    fn launch(
        client: Client,
        instance: String,
        target: String,
        consent: vault::Consent,
    ) -> Result<(Self, mpsc::Receiver<Result<u16, String>>), String> {
        let window = Arc::new(Window::new(instance, client));
        let stop = CancellationToken::new();
        let running = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(String::from("Connecting")));
        let (tx, rx) = mpsc::sync_channel(1);
        let finished = Arc::new(AtomicBool::new(false));
        let handle = Self {
            finished: finished.clone(),
            target: target.clone(),
            visibility: Mutex::new(None),
            generation: consent.generation,
            window: window.clone(),
            stop: stop.clone(),
            running: running.clone(),
            status: status.clone(),
            url: String::new(),
        };
        std::thread::Builder::new().name("kinetic-broker".into()).spawn(move || {
            let mut ready = Ready { tx: Some(tx), running, status };
            let result = runtime().and_then(|rt| rt.block_on(async {
                tokio::select! { biased; _ = stop.cancelled() => Ok(()), r = participate(window.clone(), &target, consent, &mut ready) => r }
            }));
            window.clear(true);
            ready.running.store(false, Ordering::Release);
            if let Err(error) = result {
                *ready.status.lock().unwrap() = error.clone();
                if let Some(tx) = ready.tx.take() {
                    let _ = tx.send(Err(error));
                }
            }
            finished.store(true,Ordering::Release);
        }).map_err(|e| e.to_string())?;
        Ok((handle, rx))
    }
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
    pub(crate) fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
    /// Registration alone is not reachability after revoke. Retiring the credential
    /// signals the same OS event used for work admission, including across processes.
    pub(crate) fn reachable(&self) -> bool {
        if !self.running() {
            return false;
        }
        let mut visibility = self.visibility.lock().unwrap();
        if visibility.as_ref().is_some_and(lease::Lease::active) {
            return true;
        }
        *visibility = vault::Status::load(&self.target)
            .ok()
            .flatten()
            .filter(|s| {
                s.mode == vault::Mode::Ready
                    && s.consent.generation == self.generation
                    && s.serving_term == self.window.term()
            })
            .and_then(|s| s.lease?.observer().ok());
        visibility.as_ref().is_some_and(lease::Lease::active)
    }
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
}
fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}
fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}
struct Ready {
    tx: Option<mpsc::SyncSender<Result<u16, String>>>,
    running: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
}
impl Ready {
    fn online(&mut self, port: u16) {
        self.running.store(true, Ordering::Release);
        *self.status.lock().unwrap() = "Enabled and connected".into();
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Ok(port));
        }
    }
}
fn exclusive_socket(port: u16) -> io::Result<TcpSocket> {
    use windows_sys::Win32::Networking::WinSock::*;
    let socket = TcpSocket::new_v4()?;
    let yes = 1i32.to_ne_bytes();
    // SAFETY: live unbound socket; yes is the exact-sized option value copied by Winsock.
    if unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            yes.as_ptr(),
            yes.len() as i32,
        )
    } != 0
    {
        // SAFETY: thread-local error from the immediately preceding Winsock call.
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    socket.bind(([127, 0, 0, 1], port).into())?;
    Ok(socket)
}
async fn connect(endpoint: &Endpoint) -> Result<(NamedPipeClient, pipe::Peer), String> {
    for _ in 0..20 {
        match endpoint.connect() {
            Ok(pipe) => return Ok(pipe),
            Err(e) if matches!(e.raw_os_error(), Some(231 | 2)) => sleep(Duration::from_millis(20)).await,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("Broker not available; retry after the other window finishes connecting".into())
}
async fn participate(w: Arc<Window>, target: &str, consent: vault::Consent, ready: &mut Ready) -> Result<(), String> {
    let e = Endpoint::new(target).map_err(|e| e.to_string())?;
    let callback = getrandom::u64().map_err(|e| e.to_string())?;
    let ep = Endpoint::new(&window::callback_name(target, callback)).map_err(|e| e.to_string())?;
    let listener = ep.create(true).map_err(|e| e.to_string())?;
    let mut callback_task = tokio::spawn(window::callbacks(ep, listener, w.clone()));
    loop {
        match e.create(true) {
            Ok(first) => return lead(w, target, consent, &e, first, ready).await,
            Err(err) if err.raw_os_error() == Some(5) || err.raw_os_error() == Some(231) => {}
            Err(e) => return Err(e.to_string()),
        }
        let (mut pipe, _server_process) = match connect(&e).await {
            Ok(p) => p,
            Err(e) if ready.tx.is_some() => return Err(e),
            Err(_) => {
                sleep(Duration::from_millis(150)).await;
                continue;
            }
        };
        let handshake = timeout(Duration::from_secs(3), join(&mut pipe, &w, callback, consent)).await;
        match handshake {
            Ok(Ok(Ok(port))) => ready.online(port),
            Ok(Ok(Err(refusal))) => return Err(refusal),
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                ) =>
            {
                w.clear(false);
                sleep(Duration::from_millis(30 + callback % 70)).await;
                continue;
            }
            Ok(Err(error)) => return Err(error.to_string()),
            Err(_) => return Err("Broker did not answer registration; disable and re-enable when it responds".into()),
        }
        tokio::select! {
            _ = pipe.read_u8() => {},
            _ = &mut callback_task => return Err("Window callback listener stopped; re-enable access".into()),
        }
        w.clear(false);
        ready.running.store(false, Ordering::Release);
        *ready.status.lock().unwrap() = "Reconnecting to another enabled window".into();
        sleep(Duration::from_millis(30 + callback % 70)).await;
    }
}
async fn join(
    pipe: &mut NamedPipeClient,
    window: &Window,
    callback: u64,
    consent: vault::Consent,
) -> io::Result<Result<u16, String>> {
    write(
        pipe,
        &Hello::Join {
            version: wire::version().into(),
            id: window.id.clone(),
            callback,
            consent,
        },
        SMALL,
    )
    .await?;
    let welcome: Result<Welcome, String> = read(pipe, SMALL).await?;
    let joined = match welcome {
        Ok(w) => w,
        Err(reason) => return Ok(Err(reason)),
    };
    if let Err(reason) = window.bind(joined.grant, joined.epoch) {
        return Ok(Err(reason));
    }
    pipe.write_u8(1).await?;
    // The registration pipe stays open. EOF means this grant's owner is gone.
    if pipe.read_u8().await? != 1 {
        return Ok(Err("Registration not activated; reconnect".into()));
    }
    Ok(Ok(joined.port))
}
async fn lead(
    w: Arc<Window>,
    target: &str,
    consent: vault::Consent,
    endpoint: &Endpoint,
    mut first: NamedPipeServer,
    ready: &mut Ready,
) -> Result<(), String> {
    let public = vault::Status::load(target)?;
    if !public.map(|s| s.consent).unwrap_or_default().permits(consent) {
        return Err("Window withdrawn by the global access change".into());
    }
    if public.is_some_and(|s| s.mode != vault::Mode::Ready) {
        return Err(
            "Credential revoked or change incomplete. Rotate the credential in Settings before enabling access".into(),
        );
    }
    let stored = vault::load(target)?;
    if public.is_some() != stored.is_some() {
        return Err("Incomplete broker profile. Rotate in Settings before enabling access".into());
    }
    let port = public.map_or(0, |p| p.port);
    let listener = exclusive_socket(port).and_then(|s| s.listen(32)).map_err(|e| format!("Could not exclusively bind loopback port {port}: {e}. Stop reconnecting clients; if they sent the credential there, rotate it before reconnecting."))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let prior = public.unwrap_or(vault::Status {
        port,
        mode: vault::Mode::Recovery,
        lease: None,
        serving_term: None,
        consent: Default::default(),
    });
    prior.close(target)?;
    let p = match stored {
        Some(p) => p,
        None => {
            let mut p = vault::Profile::empty(port);
            p.rotate()?;
            vault::store(target, &p)?;
            p
        }
    };
    if p.bearer.is_none() {
        return Err("Credential revoked. Create a new credential in Assistant Settings before enabling access".into());
    }
    let owner = Arc::new(Owner::with_consent(
        target.into(),
        getrandom::u64().map_err(|e| e.to_string())?,
        port,
        p.bearer,
        prior.consent,
    )?);
    let (grant, epoch) = owner.register(w.id.clone(), Route::Local(w.clone()))?;
    w.bind(grant, epoch)?;
    let mut http = tokio::spawn(super::server::serve(listener, owner.clone()));
    ready.online(port);
    let slots = Arc::new(Semaphore::new(72));
    loop {
        tokio::select! {
            result = first.connect() => result.map_err(|e| e.to_string())?,
            _ = owner.shutdown.cancelled() => { http.abort(); return Ok(()); },
            _ = &mut http => return Err("Assistant HTTP listener stopped; disable and re-enable access".into()),
        }
        let pipe = std::mem::replace(&mut first, endpoint.create(false).map_err(|e| e.to_string())?);
        let Ok(peer) = endpoint.verify_client(&pipe) else {
            continue;
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let owner = owner.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = connection(owner, pipe, peer, port).await;
        });
    }
}
async fn connection(owner: Arc<Owner>, mut pipe: NamedPipeServer, peer: pipe::Peer, port: u16) -> io::Result<()> {
    let hello: Hello = timeout(Duration::from_secs(3), from_writer(&mut pipe, &peer, SMALL)).await??;
    match hello {
        Hello::Manage { version, action } => {
            let result = if version != wire::version() {
                Err("Update both Kinetic windows".into())
            } else {
                owner.manage(action).await
            };
            let stop = result.is_ok() && matches!(action, Action::ThisWindowOnly | Action::Revoke) && owner.withdrawn();
            let sent = write(&mut pipe, &result, SMALL).await;
            if sent.is_ok() {
                let _ = timeout(Duration::from_secs(1), pipe.read_u8()).await;
            }
            if stop {
                owner.shutdown.cancel();
            }
            sent?;
        }
        Hello::Join {
            version,
            id,
            callback,
            consent,
        } => {
            let joined = if version != wire::version() {
                Err("Update Kinetic in both windows".into())
            } else if !owner.permits(consent) {
                Err("Window withdrawn by the global access change".into())
            } else {
                owner
                    .remote(callback)
                    .and_then(|r| owner.reserve(id.clone(), r))
                    .map(|(grant, epoch)| Welcome { grant, epoch, port })
            };
            struct Registration(Arc<Owner>, String, registry::Grant);
            impl Drop for Registration {
                fn drop(&mut self) {
                    self.0.remove(&self.1, self.2);
                }
            }
            let guard = joined.as_ref().ok().map(|r| Registration(owner, id, r.grant));
            write(&mut pipe, &joined, SMALL).await?;
            if let (Some(reg), Ok(w)) = (&guard, &joined) {
                if timeout(Duration::from_secs(2), pipe.read_u8()).await?? != 1 {
                    return Ok(());
                }
                peer.check_writer(&pipe)?;
                if !reg.0.activate(&reg.1, reg.2, w.epoch) {
                    return Ok(());
                }
                pipe.write_u8(1).await?;
                let _ = pipe.read_u8().await;
            } else {
                let _ = timeout(Duration::from_secs(1), pipe.read_u8()).await;
            }
        }
    }
    Ok(())
}

/// The production namespace is fixed. Tests get a separate opaque namespace so
/// opening the Settings tab does not even read the developer's real credential.
#[derive(Clone)]
pub struct ConnectionProfile(String);
impl Default for ConnectionProfile {
    fn default() -> Self {
        Self(vault::TARGET.into())
    }
}
impl ConnectionProfile {
    pub fn enable(&self, client: Client, instance: String) -> Result<Server, String> {
        Server::start_in(client, instance, self.0.clone())
    }
    /// Check standing consent, public credential state and membership generation without reading a bearer.
    pub(crate) fn access(&self) -> Result<Option<(bool, bool, u64)>, String> {
        Ok(
            vault::Status::load(&self.0)?
                .map(|s| (s.consent.every, s.mode == vault::Mode::Ready, s.consent.generation)),
        )
    }
    pub(crate) fn follow(&self, client: Client, instance: String, generation: u64) -> Result<Server, String> {
        let current = vault::Status::load(&self.0)?.ok_or("No standing permission")?;
        if !current.consent.every || current.mode != vault::Mode::Ready || generation != current.consent.generation {
            return Err("Standing access is off or the credential needs attention".into());
        }
        let (mut server, _) = Server::launch(client, instance, self.0.clone(), current.consent)?;
        server.url = url(current.port);
        Ok(server)
    }
    /// Does not create credentials or open a listener.
    pub fn status(&self) -> Result<Option<(String, bool)>, String> {
        Ok(vault::Status::load(&self.0)?.map(|s| (url(s.port), s.mode == vault::Mode::Ready)))
    }
    pub fn info(&self) -> Result<Option<(String, Option<zeroize::Zeroizing<String>>)>, String> {
        if !vault::Status::load(&self.0)?.is_some_and(|s| s.mode == vault::Mode::Ready) {
            return Ok(None);
        }
        Ok(vault::load(&self.0)?.map(|p| (url(p.port), p.bearer)))
    }
    pub fn manage(&self, action: Action) -> Result<(), String> {
        manage_in(&self.0, action)
    }
}
fn manage_in(target: &str, action: Action) -> Result<(), String> {
    runtime()?.block_on(async {
        let e = Endpoint::new(target).map_err(|e| e.to_string())?;
        match e.create(true) {
            Ok(_exclusive) => {
                let public = vault::Status::load(target)?;
                let prior = match public {
                    Some(status) => status,
                    None => {
                        let port = match vault::load(target)? {
                            Some(old) => old.port,
                            None if matches!(action, Action::Revoke | Action::ThisWindowOnly) => return Ok(()),
                            None => exclusive_socket(0)
                                .and_then(|s| s.local_addr())
                                .map_err(|e| e.to_string())?
                                .port(),
                        };
                        vault::Status {
                            port,
                            mode: vault::Mode::Recovery,
                            lease: None,
                            serving_term: None,
                            consent: Default::default(),
                        }
                    }
                };
                if matches!(action, Action::EveryWindow) && public.is_some() {
                    if prior.mode != vault::Mode::Ready || !vault::load(target)?.is_some_and(|p| p.bearer.is_some()) {
                        return Err("Rotate the credential in Settings before enabling every window".into());
                    }
                    return vault::Status {
                        consent: vault::Consent {
                            every: true,
                            ..prior.consent
                        },
                        ..prior
                    }
                    .store(target);
                }
                if matches!(action, Action::EveryWindow) && vault::load(target)?.is_some() {
                    return Err("Incomplete profile. Rotate the credential before enabling every window".into());
                }
                prior.close(target)?;
                let consent = match action {
                    Action::ThisWindowOnly | Action::Revoke if prior.consent.every => prior.consent.withdrawn()?,
                    Action::ThisWindowOnly => prior.consent.withdrawn()?,
                    Action::EveryWindow => vault::Consent {
                        every: true,
                        ..prior.consent
                    },
                    _ => prior.consent,
                };
                if matches!(action, Action::ThisWindowOnly) {
                    return vault::Status {
                        consent,
                        lease: None,
                        serving_term: None,
                        ..prior
                    }
                    .store(target);
                }
                let mut p = vault::Profile::empty(prior.port);
                match action {
                    Action::EveryWindow | Action::Rotate => p.rotate()?,
                    Action::ThisWindowOnly => unreachable!(),
                    Action::Revoke => p.bearer = None,
                }
                vault::store(target, &p)?;
                let mode = if p.bearer.is_some() {
                    vault::Mode::Ready
                } else {
                    vault::Mode::Revoked
                };
                vault::Status {
                    port: p.port,
                    mode,
                    lease: None,
                    serving_term: None,
                    consent,
                }
                .store(target)
            }
            Err(err) if matches!(err.raw_os_error(), Some(5 | 231)) => {
                let (mut p, _server_process) = connect(&e).await?;
                write(
                    &mut p,
                    &Hello::Manage {
                        version: wire::version().into(),
                        action,
                    },
                    SMALL,
                )
                .await
                .map_err(|e| e.to_string())?;
                let result = timeout(Duration::from_secs(6), read(&mut p, SMALL))
                    .await
                    .map_err(|_| "Credential operation timed out; check Settings")?
                    .map_err(|e| e.to_string())?;
                let _ = p.write_u8(1).await;
                result
            }
            Err(e) => Err(e.to_string()),
        }
    })
}
