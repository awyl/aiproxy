use crate::mcp::Backend;
use crate::mcp_registry::Entry;
use rmcp::ErrorData;
use rmcp::service::RoleClient;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Maximum live, pending, or closing upstream sessions per per-agent server entry.
pub const MAX_SLOTS: usize = 32;
/// Idle upstream sessions are pruned lazily on a later pool acquisition after this
/// long without use; there is no background timer.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) type TokenKey = [u8; 32];

fn digest(token: &str) -> TokenKey {
    Sha256::digest(token.as_bytes()).into()
}

/// Why an action on an upstream peer failed.
pub(crate) struct ActionError {
    pub(crate) error: ErrorData,
    /// The server answered with a JSON-RPC error, so its session is still good.
    refused: bool,
}

impl ActionError {
    /// The upstream error text stays private; callers see only `message`.
    pub(crate) fn service(error: rmcp::ServiceError, message: &'static str) -> Self {
        Self {
            error: ErrorData::internal_error(message, None),
            refused: matches!(error, rmcp::ServiceError::McpError(_)),
        }
    }
}

impl From<ErrorData> for ActionError {
    fn from(error: ErrorData) -> Self {
        Self {
            error,
            refused: false,
        }
    }
}

/// Bound per-agent lease credential. Never formatted or logged.
#[derive(Clone)]
pub(crate) struct PerAgentLease {
    key: TokenKey,
    token: String,
}

impl PerAgentLease {
    pub(crate) fn new(token: String) -> Self {
        let key = digest(&token);
        Self { key, token }
    }

    pub(crate) fn key(&self) -> TokenKey {
        self.key
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

struct SlotState {
    backend: Option<Backend>,
    retired: bool,
    permit: Option<SlotPermit>,
}

struct SlotPermit {
    live: Arc<AtomicUsize>,
}

impl SlotPermit {
    fn new(live: Arc<AtomicUsize>) -> Self {
        live.fetch_add(1, Ordering::SeqCst);
        Self { live }
    }
}

impl Drop for SlotPermit {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Slot {
    state: Mutex<SlotState>,
    active: AtomicUsize,
    last_used: std::sync::Mutex<Instant>,
}

impl Slot {
    fn new(now: Instant, live: Arc<AtomicUsize>) -> Self {
        Self {
            state: Mutex::new(SlotState {
                backend: None,
                retired: false,
                permit: Some(SlotPermit::new(live)),
            }),
            active: AtomicUsize::new(0),
            last_used: std::sync::Mutex::new(now),
        }
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
    }

    fn last_used(&self) -> Instant {
        *self.last_used.lock().unwrap()
    }
}

struct ActiveGuard(Arc<Slot>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) struct Pool {
    slots: Mutex<HashMap<TokenKey, Arc<Slot>>>,
    live: Arc<AtomicUsize>,
    max_slots: usize,
    idle_timeout: Duration,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            live: Arc::new(AtomicUsize::new(0)),
            max_slots: MAX_SLOTS,
            idle_timeout: IDLE_TIMEOUT,
        }
    }
}

async fn close_backend(mut backend: Backend) {
    let _ = backend
        .client
        .close_with_timeout(Duration::from_secs(1))
        .await;
}

async fn close_slot(slot: Arc<Slot>) {
    let (backend, _permit) = {
        let mut state = slot.state.lock().await;
        state.retired = true;
        (state.backend.take(), state.permit.take())
    };
    if let Some(backend) = backend {
        close_backend(backend).await;
    }
}

impl Pool {
    async fn close_evicted(&self, slots: Vec<Arc<Slot>>) {
        futures::future::join_all(slots.into_iter().map(|slot| async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), close_slot(slot)).await;
        }))
        .await;
    }

    pub(crate) async fn close_all(&self) {
        let drained: Vec<_> = {
            let mut slots = self.slots.lock().await;
            slots.drain().map(|(_, slot)| slot).collect()
        };
        self.close_evicted(drained).await;
    }

    async fn remove_if_same(&self, key: &TokenKey, slot: &Arc<Slot>) {
        let mut slots = self.slots.lock().await;
        if slots
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            slots.remove(key);
        }
    }

    async fn remove_and_close(&self, key: &TokenKey, slot: &Arc<Slot>) {
        let (backend, _permit) = {
            let mut state = slot.state.lock().await;
            state.retired = true;
            (state.backend.take(), state.permit.take())
        };
        self.remove_if_same(key, slot).await;
        if let Some(backend) = backend {
            let _ = tokio::time::timeout(Duration::from_secs(2), close_backend(backend)).await;
        }
    }

    async fn acquire(&self, key: TokenKey) -> Result<ActiveGuard, ErrorData> {
        loop {
            let now = Instant::now();
            let mut to_close = Vec::new();
            let mut guard = None;
            let mut retry = false;
            {
                let mut slots = self.slots.lock().await;
                slots.retain(|_, slot| {
                    let idle = slot.active.load(Ordering::SeqCst) == 0
                        && now.saturating_duration_since(slot.last_used()) >= self.idle_timeout;
                    if idle {
                        to_close.push(slot.clone());
                    }
                    !idle
                });
                if let Some(slot) = slots.get(&key) {
                    slot.active.fetch_add(1, Ordering::SeqCst);
                    slot.touch();
                    guard = Some(ActiveGuard(slot.clone()));
                } else {
                    if self.live.load(Ordering::SeqCst) >= self.max_slots {
                        let oldest = slots
                            .iter()
                            .filter(|(_, slot)| slot.active.load(Ordering::SeqCst) == 0)
                            .min_by_key(|(_, slot)| slot.last_used())
                            .map(|(key, _)| *key);
                        if let Some(oldest) = oldest
                            && let Some(slot) = slots.remove(&oldest)
                        {
                            to_close.push(slot);
                        }
                    }
                    if self.live.load(Ordering::SeqCst) < self.max_slots {
                        let slot = Arc::new(Slot::new(now, self.live.clone()));
                        slot.active.store(1, Ordering::SeqCst);
                        slots.insert(key, slot.clone());
                        guard = Some(ActiveGuard(slot));
                    } else {
                        retry = !to_close.is_empty();
                    }
                }
            }
            if !to_close.is_empty() {
                self.close_evicted(to_close).await;
            }
            if let Some(guard) = guard {
                return Ok(guard);
            }
            if retry {
                continue;
            }
            return Err(ErrorData::internal_error(
                "too many per-agent MCP sessions",
                None,
            ));
        }
    }

    pub(crate) async fn run<T, F, Fut>(
        &self,
        entry: &Arc<Entry>,
        key: TokenKey,
        token: &str,
        allow_connect: bool,
        action: F,
    ) -> Result<T, ErrorData>
    where
        F: FnOnce(rmcp::Peer<RoleClient>) -> Fut,
        Fut: Future<Output = Result<T, ActionError>> + Send,
    {
        let guard = self.acquire(key).await?;
        let slot = &guard.0;
        let peer = {
            let mut state = slot.state.lock().await;
            if state.retired {
                drop(state);
                self.remove_if_same(&key, slot).await;
                return Err(ErrorData::internal_error(
                    "MCP connection was discarded",
                    None,
                ));
            }
            if state
                .backend
                .as_ref()
                .is_some_and(|backend| backend.client.is_transport_closed())
                && let Some(closed) = state.backend.take()
            {
                close_backend(closed).await;
            }
            if state.backend.is_none() {
                if !allow_connect {
                    return Err(ErrorData::internal_error("No live MCP connection", None));
                }
                let backend = match tokio::time::timeout(
                    Duration::from_secs(10),
                    crate::mcp::connect_per_agent_backend(entry, token),
                )
                .await
                {
                    Ok(Ok(backend)) => backend,
                    Ok(Err(error)) => {
                        state.retired = true;
                        drop(state);
                        self.remove_if_same(&key, slot).await;
                        return Err(error);
                    }
                    Err(_) => {
                        state.retired = true;
                        drop(state);
                        self.remove_if_same(&key, slot).await;
                        return Err(ErrorData::internal_error(
                            "MCP initialization timed out",
                            None,
                        ));
                    }
                };
                state.backend = Some(backend);
            }
            state
                .backend
                .as_ref()
                .filter(|backend| !backend.client.is_transport_closed())
                .map(|backend| backend.client.peer().clone())
                .ok_or_else(|| ErrorData::internal_error("No live MCP connection", None))?
        };
        let result = action(peer).await;
        slot.touch();
        if result.as_ref().is_err_and(|failure| !failure.refused) {
            // Discard only this credential's slot; never replay the action.
            self.remove_and_close(&key, slot).await;
        }
        drop(guard);
        result.map_err(|failure| failure.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pool(max_slots: usize, idle_timeout: Duration) -> Pool {
        Pool {
            slots: Mutex::new(HashMap::new()),
            live: Arc::new(AtomicUsize::new(0)),
            max_slots,
            idle_timeout,
        }
    }

    #[tokio::test]
    async fn idle_eviction_skips_active_and_rejects_when_all_active() {
        let pool = test_pool(2, Duration::from_millis(10));
        let old = Arc::new(Slot::new(
            Instant::now() - Duration::from_secs(1),
            pool.live.clone(),
        ));
        let active = Arc::new(Slot::new(
            Instant::now() - Duration::from_secs(1),
            pool.live.clone(),
        ));
        active.active.store(1, Ordering::SeqCst);
        {
            let mut slots = pool.slots.lock().await;
            slots.insert([1; 32], old.clone());
            slots.insert([2; 32], active.clone());
        }
        let guard = pool.acquire([3; 32]).await.unwrap();
        {
            let slots = pool.slots.lock().await;
            assert!(!slots.contains_key(&[1; 32]), "idle slot was not evicted");
            assert!(slots.contains_key(&[2; 32]), "active slot was evicted");
            assert!(slots.contains_key(&[3; 32]));
        }
        assert!(old.state.lock().await.retired);
        assert!(!active.state.lock().await.retired);
        assert!(pool.acquire([4; 32]).await.is_err());
        drop(guard);
    }

    #[tokio::test]
    async fn capacity_evicts_oldest_inactive_and_counts_closing_slots() {
        let pool = test_pool(3, Duration::from_secs(300));
        let oldest = Arc::new(Slot::new(
            Instant::now() - Duration::from_secs(10),
            pool.live.clone(),
        ));
        let newer = Arc::new(Slot::new(
            Instant::now() - Duration::from_secs(1),
            pool.live.clone(),
        ));
        let busy = Arc::new(Slot::new(
            Instant::now() - Duration::from_secs(20),
            pool.live.clone(),
        ));
        busy.active.store(1, Ordering::SeqCst);
        {
            let mut slots = pool.slots.lock().await;
            slots.insert([1; 32], oldest.clone());
            slots.insert([2; 32], newer.clone());
            slots.insert([3; 32], busy.clone());
        }
        let guard = pool.acquire([4; 32]).await.unwrap();
        {
            let slots = pool.slots.lock().await;
            assert!(!slots.contains_key(&[1; 32]), "oldest inactive not evicted");
            assert!(slots.contains_key(&[2; 32]), "newer inactive evicted");
            assert!(slots.contains_key(&[3; 32]), "busy slot evicted");
            assert!(slots.contains_key(&[4; 32]));
        }
        assert!(oldest.state.lock().await.retired);
        assert!(!newer.state.lock().await.retired);
        assert!(!busy.state.lock().await.retired);
        drop(guard);

        let pool = test_pool(2, Duration::from_secs(300));
        let busy = Arc::new(Slot::new(Instant::now(), pool.live.clone()));
        busy.active.store(1, Ordering::SeqCst);
        pool.slots.lock().await.insert([1; 32], busy);
        let closing = Arc::new(Slot::new(Instant::now(), pool.live.clone()));
        assert!(
            pool.acquire([2; 32]).await.is_err(),
            "closing slot must still count toward the cap"
        );
        drop(closing);
        assert!(pool.acquire([2; 32]).await.is_ok());
    }

    #[tokio::test]
    async fn canceled_teardown_returns_capacity() {
        let pool = Arc::new(test_pool(1, Duration::from_secs(300)));
        let old = Arc::new(Slot::new(Instant::now(), pool.live.clone()));
        pool.slots.lock().await.insert([1; 32], old.clone());
        let state_guard = old.state.lock().await;
        let acquire_pool = pool.clone();
        let task = tokio::spawn(async move { acquire_pool.acquire([2; 32]).await });
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if !pool.slots.lock().await.contains_key(&[1; 32]) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("old slot was not evicted into teardown");
        assert_eq!(pool.live.load(Ordering::SeqCst), 1);
        task.abort();
        let _ = task.await;
        drop(state_guard);
        drop(old);
        assert_eq!(pool.live.load(Ordering::SeqCst), 0);
        assert!(pool.acquire([3; 32]).await.is_ok());
    }
}
