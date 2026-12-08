//! Broker-term state: immutable destinations and machine-wide credential retirement.
//!
//! PATH: src/mcp/broker/owner.rs
//! CONSUMED BY: authenticated HTTP and private coordination pipe
use super::{
    lease::{Lease, LeaseId},
    pipe::Endpoint,
    registry::{Grant, Registry},
    vault::{self, Mode, Status},
    window::{callback_name, Window},
    wire::*,
};
use crate::control::{Error, ErrorCode};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex as AsyncMutex, Semaphore},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[derive(Clone)]
pub(super) enum Route {
    Local(Arc<Window>),
    Remote(Arc<Endpoint>),
}
#[derive(Clone)]
struct Destination {
    route: Route,
    slots: Arc<Semaphore>,
}
struct AdmissionState {
    registry: Registry<Destination>,
    bearer: Option<Zeroizing<String>>,
    lease: (LeaseId, Lease),
    published: Status,
}
pub(crate) struct Owner {
    pub(super) target: String,
    port: u16,
    state: Mutex<AdmissionState>,
    management: AsyncMutex<()>,
    pub(super) shutdown: CancellationToken,
    generation: u64,
    slots: Semaphore,
    sequence: AtomicU64,
}
impl Owner {
    #[cfg(test)]
    pub(super) fn new(target: String, term: u64, port: u16, bearer: Option<Zeroizing<String>>) -> Result<Self, String> {
        Self::with_consent(target, term, port, bearer, Default::default())
    }
    pub(super) fn with_consent(
        target: String,
        term: u64,
        port: u16,
        bearer: Option<Zeroizing<String>>,
        consent: vault::Consent,
    ) -> Result<Self, String> {
        let lease = LeaseId::create()?;
        let published = Status {
            port,
            consent,
            serving_term: Some(term),
            mode: Mode::Ready,
            lease: Some(lease.0),
        };
        published.store(&target)?;
        Ok(Self {
            target,
            port,
            state: Mutex::new(AdmissionState {
                registry: Registry::new(term),
                published,
                bearer,
                lease,
            }),
            management: AsyncMutex::new(()),
            generation: consent.generation,
            shutdown: CancellationToken::new(),
            slots: Semaphore::new(8),
            sequence: AtomicU64::new(1),
        })
    }
    pub(super) fn register(&self, id: String, route: Route) -> Result<(Grant, u64), String> {
        self.insert(id, route, false)
    }
    pub(super) fn reserve(&self, id: String, route: Route) -> Result<(Grant, u64), String> {
        self.insert(id, route, true)
    }
    fn insert(&self, id: String, route: Route, pending: bool) -> Result<(Grant, u64), String> {
        let mut s = self.state.lock().unwrap();
        let dest = Destination {
            route,
            slots: Arc::new(Semaphore::new(4)),
        };
        let grant = if pending {
            s.registry.reserve(id, dest)
        } else {
            s.registry.register(id, dest)
        }
        .map_err(|e| e.message)?;
        Ok((grant, s.registry.epoch().unwrap()))
    }
    pub(super) fn withdrawn(&self) -> bool {
        self.state.lock().unwrap().registry.epoch().is_none()
    }
    pub(super) fn permits(&self, request: vault::Consent) -> bool {
        let published = self.state.lock().unwrap().published;
        published.consent.permits(request) && (!request.every || published.mode == Mode::Ready)
    }
    pub(super) fn activate(&self, id: &str, g: Grant, epoch: u64) -> bool {
        self.state.lock().unwrap().registry.activate(id, g, epoch).is_ok()
    }
    pub(super) fn remove(&self, id: &str, g: Grant) {
        self.state.lock().unwrap().registry.remove(id, g);
    }
    pub(crate) fn authenticate(&self, value: &[u8]) -> Option<u64> {
        let s = self.state.lock().unwrap();
        if !s.lease.1.active() {
            return None;
        }
        let token = s.bearer.as_ref()?;
        crate::mcp::server::equal(value.strip_prefix(b"Bearer ")?, token.as_bytes())
            .then(|| s.registry.epoch())
            .flatten()
    }
    pub(crate) fn members(&self, epoch: u64) -> Result<(u64, Vec<String>), Error> {
        let s = self.state.lock().unwrap();
        if s.registry.epoch() != Some(epoch) {
            return Err(crate::mcp::cancelled());
        }
        Ok((s.registry.membership(), s.registry.ids()))
    }
    pub(crate) async fn run(
        &self,
        epoch: u64,
        id: Option<&str>,
        target: Option<&str>,
        op: Op,
        ct: &CancellationToken,
    ) -> Result<(String, Payload), Error> {
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| Error::new(ErrorCode::Busy, "Broker busy; request not dispatched"))?;
        let (id, grant, destination, lease) = {
            let s = self.state.lock().unwrap();
            let (id, g, d) = s.registry.select(epoch, id, target)?;
            (id.to_owned(), g, d.clone(), s.lease.0)
        };
        let _window = destination
            .slots
            .try_acquire()
            .map_err(|_| Error::new(ErrorCode::Busy, "Window busy; request not dispatched"))?;
        let wait = if matches!(op, Op::Inspect) {
            Duration::from_millis(2500)
        } else {
            Duration::from_secs(34)
        };
        let mut call = Call::new(grant, epoch, self.sequence.fetch_add(1, Ordering::Relaxed), op);
        call.lease = Some(lease);
        let result = tokio::select! {_ = ct.cancelled()=>return Err(crate::mcp::cancelled()), r=timeout(wait,exchange(destination.route,call,ct.clone()))=>r};
        let payload = result
            .map_err(|_| crate::mcp::timed_out())?
            .map_err(|e| Error::new(ErrorCode::Unavailable, e))?;
        let s = self.state.lock().unwrap();
        if s.registry.select(epoch, Some(&id), None)?.1 != grant {
            return Err(crate::mcp::cancelled());
        }
        Ok((id, payload))
    }
    pub(super) async fn manage(&self, action: Action) -> Result<(), String> {
        self.manage_with(action, vault::store).await
    }
    pub(super) async fn manage_with(
        &self,
        action: Action,
        persist: fn(&str, &vault::Profile) -> Result<(), String>,
    ) -> Result<(), String> {
        let _exclusive = self.management.lock().await;
        // Do not require a successful vault read to close admission. This term
        // owns the only writer and remembers its last publication for recovery.
        let prior = self.state.lock().unwrap().published;
        if prior.consent.generation != self.generation {
            return Err("Windows are withdrawing; retry in Settings".into());
        }
        if matches!(action, Action::EveryWindow) {
            if prior.mode != Mode::Ready || self.state.lock().unwrap().bearer.is_none() {
                return Err("Rotate the credential in Settings before enabling every window".into());
            }
            let status = Status {
                consent: vault::Consent {
                    every: true,
                    ..prior.consent
                },
                ..prior
            };
            status.store(&self.target)?;
            self.state.lock().unwrap().published = status;
            return Ok(());
        }
        let withdraw =
            matches!(action, Action::ThisWindowOnly) || (prior.consent.every && matches!(action, Action::Revoke));
        let consent = if withdraw {
            prior.consent.withdrawn()?
        } else {
            prior.consent
        };
        let status = {
            let mut s = self.state.lock().unwrap();
            s.registry.invalidate();
            s.bearer = None;
            s.published = Status {
                mode: Mode::Recovery,
                lease: Some(s.lease.0),
                ..prior
            };
            s.published
        };
        // Persist the closed state before updating the secret. No successor can use
        // an uncommitted vault write. Signal even if the journal reports failure.
        let closed = status.close(&self.target);
        self.state.lock().unwrap().lease.1.signal()?;
        closed?;
        if matches!(action, Action::ThisWindowOnly) {
            // Preserve the credential (including an uncertain/revoked state), never reopen this registry.
            let status = Status {
                consent,
                lease: None,
                serving_term: None,
                ..prior
            };
            status.store(&self.target)?;
            self.state.lock().unwrap().published = status;
            return Ok(());
        }
        let mut profile = vault::Profile::empty(self.port);
        if matches!(action, Action::Rotate) {
            profile.rotate()?;
        }
        persist(&self.target, &profile)?;
        let next = LeaseId::create()?;
        let mode = if profile.bearer.is_some() {
            Mode::Ready
        } else {
            Mode::Revoked
        };
        let published = Status {
            mode,
            consent,
            serving_term: prior.serving_term.filter(|_| !withdraw),
            lease: (!withdraw).then_some(next.0),
            ..prior
        };
        published.store(&self.target)?;
        let mut s = self.state.lock().unwrap();
        s.published = published;
        s.lease = next;
        s.bearer = profile.bearer;
        if !withdraw {
            s.registry.resume();
        }
        Ok(())
    }
    pub(super) fn remote(&self, callback: u64) -> Result<Route, String> {
        Endpoint::new(&callback_name(&self.target, callback))
            .map(|p| Route::Remote(Arc::new(p)))
            .map_err(|e| e.to_string())
    }
}
async fn exchange(route: Route, call: Call, ct: CancellationToken) -> Result<Payload, String> {
    let ep = match route {
        Route::Local(w) => {
            let answer = w.answer(call, ct).await;
            return answer.result;
        }
        Route::Remote(ep) => ep,
    };
    let (mut pipe, _server_process) = super::connect(&ep)
        .await
        .map_err(|e| format!("Window unavailable before dispatch: {e}"))?;
    write(&mut pipe, &call, REQUEST).await.map_err(|e| e.to_string())?;
    let answer: Answer = read(&mut pipe, REPLY)
        .await
        .map_err(|e| format!("Lost window reply; inspect before retrying: {e}"))?;
    if !answer.matches(&call) {
        return Err("Stale broker reply; inspect before retrying".into());
    }
    let _ = pipe.write_u8(1).await;
    answer.result
}
