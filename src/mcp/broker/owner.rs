//! Broker-term state: immutable call destinations, membership and credential fences.
//!
//! PATH: src/mcp/broker/owner.rs
//! CONSUMED BY: authenticated HTTP and private coordination pipe
use super::{
    pipe::Endpoint,
    registry::{Grant, Registry},
    vault,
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
}
pub(crate) struct Owner {
    pub(super) target: String,
    state: Mutex<AdmissionState>,
    management: AsyncMutex<()>,
    slots: Arc<Semaphore>,
    sequence: AtomicU64,
}
impl Owner {
    pub(super) fn new(target: String, term: u64, bearer: Option<Zeroizing<String>>) -> Self {
        Self {
            target,
            state: Mutex::new(AdmissionState { registry: Registry::new(term), bearer }),
            management: AsyncMutex::new(()),
            slots: Arc::new(Semaphore::new(8)),
            sequence: AtomicU64::new(1),
        }
    }
    pub(super) fn register(&self, id: String, route: Route) -> Result<(Grant, u64), String> {
        let mut s = self.state.lock().unwrap();
        let destination = Destination { route, slots: Arc::new(Semaphore::new(4)) };
        let grant = s.registry.register(id, destination).map_err(|e| e.message)?;
        Ok((grant, s.registry.epoch().unwrap()))
    }
    pub(super) fn remove(&self, id: &str, grant: Grant) {
        self.state.lock().unwrap().registry.remove(id, grant);
    }
    pub(crate) fn authenticate(&self, value: &[u8]) -> Option<u64> {
        let s = self.state.lock().unwrap();
        let token = s.bearer.as_ref()?;
        crate::mcp::server::equal(value.strip_prefix(b"Bearer ")?, token.as_bytes())
            .then(|| s.registry.epoch())
            .flatten()
    }
    pub(crate) fn ids(&self, epoch: u64) -> Result<Vec<String>, Error> {
        let s = self.state.lock().unwrap();
        if s.registry.epoch() != Some(epoch) {
            return Err(crate::mcp::cancelled());
        }
        Ok(s.registry.ids())
    }
    pub(crate) async fn run(
        &self,
        epoch: u64,
        id: Option<&str>,
        target: Option<&str>,
        op: Op,
        ct: &CancellationToken,
    ) -> Result<(String, Payload), Error> {
        let _slot = self.slots.try_acquire().map_err(|_| Error::new(ErrorCode::Busy, "Broker busy; retry later"))?;
        let (id, grant, destination) = {
            let s = self.state.lock().unwrap();
            let (id, grant, route) = s.registry.select(epoch, id, target)?;
            (id.to_owned(), grant, route.clone())
        };
        let _window_slot =
            destination.slots.try_acquire().map_err(|_| Error::new(ErrorCode::Busy, "Window busy; retry later"))?;
        let wait = if matches!(op, Op::Inspect) { Duration::from_millis(2500) } else { Duration::from_secs(34) };
        let call = Call::new(grant, epoch, self.sequence.fetch_add(1, Ordering::Relaxed), op);
        let result = tokio::select! {
            _ = ct.cancelled() => return Err(crate::mcp::cancelled()),
            r = timeout(wait, exchange(destination.route, call, ct.clone())) => r,
        };
        let payload =
            result.map_err(|_| crate::mcp::timed_out())?.map_err(|e| Error::new(ErrorCode::Unavailable, e))?;
        // Don't deliver an old reply after a grant was withdrawn or replaced.
        let s = self.state.lock().unwrap();
        let (_, current, _) = s.registry.select(epoch, Some(&id), None)?;
        if current != grant {
            return Err(crate::mcp::cancelled());
        }
        Ok((id, payload))
    }
    pub(super) async fn manage(&self, action: Action) -> Result<(), String> {
        let _management = self.management.lock().await;
        let (epoch, peers) = {
            let mut s = self.state.lock().unwrap();
            let epoch =
                s.registry.epoch().ok_or("Credential change did not finish; disable and re-enable all windows")?;
            let peers: Vec<_> = s
                .registry
                .ids()
                .iter()
                .map(|id| {
                    let (_, grant, destination) = s.registry.select(epoch, Some(id), None).unwrap();
                    (grant, destination.route.clone())
                })
                .collect();
            s.registry.invalidate();
            s.bearer = None;
            (epoch, peers)
        };
        // Persistent state changes first so a takeover cannot resurrect a revoked token.
        let persisted = (|| {
            let mut profile = vault::load(&self.target)?.ok_or("Connection profile disappeared")?;
            match action {
                Action::Rotate => profile.rotate()?,
                Action::Revoke => profile.bearer = None,
            }
            vault::store(&self.target, &profile)?;
            Ok::<_, String>(profile)
        })();
        // Fence queued work even if the vault operation failed. Never reopen admission on failure.
        let mut fences = tokio::task::JoinSet::new();
        for (grant, route) in peers {
            let call =
                Call::new(grant, epoch, self.sequence.fetch_add(1, Ordering::Relaxed), Op::Fence { next: epoch + 1 });
            fences.spawn(async move {
                timeout(Duration::from_secs(3), exchange(route, call, CancellationToken::new())).await
            });
        }
        let mut acknowledged = true;
        while let Some(r) = fences.join_next().await {
            acknowledged &= matches!(r, Ok(Ok(Ok(Payload::Ack))));
        }
        if !acknowledged {
            return Err("A window did not acknowledge cancellation. Access is closed; disable and re-enable all windows before retrying".into());
        }
        let profile = persisted?;
        let mut s = self.state.lock().unwrap();
        s.registry.resume();
        s.bearer = profile.bearer;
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
        Route::Local(window) => return window.execute(call, ct).await,
        Route::Remote(endpoint) => endpoint,
    };
    // A busy listener may be between instances. Retry opening only; never replay a transmitted call.
    let mut pipe =
        super::connect(&ep).await.map_err(|e| format!("Window unavailable; inspect before retrying: {e}"))?;
    write(&mut pipe, &call, REQUEST).await.map_err(|e| e.to_string())?;
    let answer: Answer =
        read(&mut pipe, REPLY).await.map_err(|e| format!("Lost window reply; inspect before retrying: {e}"))?;
    if !answer.matches(&call) {
        return Err("Stale broker reply; inspect before retrying".into());
    }
    let _ = pipe.write_u8(1).await;
    answer.result
}
