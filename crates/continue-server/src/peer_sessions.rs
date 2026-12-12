//! Cross-host and local conversation discovery, tiered reading, redaction, and snapshot caching.
use crate::{
    providers::ProviderStore,
    redaction::Redactor,
    runtime::{Database, Runs, db},
    store::{Store, now},
};
use anyhow::{Context, Result, bail};
use continue_protocol::{
    CachedSessionSnapshot, EventKind, ExecutionPhase, MAX_FRAME, PeerDeliveryKind, PeerHostInfo,
    PeerSessionCaller, PeerWatchMode, Project, Session, SessionLiveStatus, SessionOverview,
    SessionSearchHit, SessionSendOutcome, SessionSummaryItem, SessionToolDigest, SessionTurnDetail,
    SessionTurnDigest, SessionWatchOutcome, Status, Subagent, TaskChange,
    peer::{Query, QueryResult, WireReply, WireRequest},
};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use uuid::Uuid;

/// Maximum automatic cross-session wakeup hops before `send` / `watch --mode wake`
/// automatically downgrades to a non-waking `EventKind::Notice`.
pub const MAX_AUTO_HOPS: u32 = 2;

const EVENT_ROW_CAP: i64 = 512 * 1024;
const EVENT_STREAM_PAGE: i64 = 1_024;
const PER_TURN_EVENT_CAP: usize = 8_192;
const LIVE_STATUS_TEXT_EVENT_CAP: i64 = 2_048;
const SEARCH_SESSION_EVENT_BUDGET: usize = 32_768;
const SEARCH_REPLY_CHARS: usize = 64_000;
const MAX_INDEXED_TURNS: usize = 32_768;
const OVERVIEW_TURN_DEFAULT: u32 = 12;
const OVERVIEW_TURN_MAX: u32 = 50;
const OVERVIEW_USER_CHARS: usize = 2_000;
const OVERVIEW_REPLY_CHARS: usize = 4_000;
const DETAIL_USER_CHARS: usize = 12_000;
const DETAIL_REPLY_CHARS: usize = 24_000;
const TOOL_LIMIT_PER_TURN: usize = 40;
const TOOL_INPUT_CHARS: usize = 400;
const TOOL_OUTPUT_CHARS: usize = 800;
const SUBAGENT_LIMIT: usize = 20;
const SNAPSHOT_MAX_TURNS: usize = 24;
const SNAPSHOT_WIRE_LIMIT: usize = 480 * 1024;
const SNAPSHOT_RETENTION_LIMIT: i64 = 256;
const GRANT_SCAN_PAGE: i64 = 512;
const GRANT_EVENT_ROW_CAP: i64 = 2 * 1024 * 1024;
const UNSCOPED_SEARCH_SESSION_LIMIT: usize = 500;
const AUTHORIZED_SEARCH_SESSION_LIMIT: usize = 500;
const MAX_SCOPED_SESSION_IDS: usize = 4_096;
const WATCHER_SCAN_BATCH: i64 = 32;
const WATCHER_TTL_MS: f64 = 24.0 * 3_600.0 * 1_000.0;

const REF_MARKERS: [&str; 3] = [
    "\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n",
    "\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n",
    "\n文件引用（相对路径基于当前项目根目录；绝对路径位于当前执行主机。仅引用路径，按当前权限读取）：\n",
];
const ANNOTATION_MARKER: &str = "\n\n会话注释（所选原文与用户评论）：\n";

pub type BridgeWriter = mpsc::Sender<(Vec<u8>, Option<oneshot::Sender<()>>)>;

struct ActiveBridge {
    id: u64,
    host_id: String,
    host_name: String,
    writer: BridgeWriter,
    registered_instant: tokio::time::Instant,
    registered_wall: std::time::SystemTime,
}

pub fn elapsed_since_anchor(
    anchor_instant: tokio::time::Instant,
    anchor_wall: std::time::SystemTime,
) -> Duration {
    let mono = anchor_instant.elapsed();
    let wall = std::time::SystemTime::now()
        .duration_since(anchor_wall)
        .unwrap_or_default();
    mono.max(wall)
}

#[derive(Default)]
struct HubState {
    next_link_id: u64,
    links: Vec<ActiveBridge>,
    last_identity: Option<(String, String)>,
    pending: HashMap<String, (u64, oneshot::Sender<QueryResult>)>,
}

struct ReconnectWatch(watch::Sender<u64>);

impl Default for ReconnectWatch {
    fn default() -> Self {
        Self(watch::channel(0).0)
    }
}

/// Manages reverse query links from this host daemon back to connected Desktop Hub bridges.
#[derive(Clone, Default)]
pub struct PeerHub {
    inner: Arc<Mutex<HubState>>,
    reconnect: Arc<ReconnectWatch>,
    watchers_active: Arc<AtomicBool>,
    watcher_wake: Arc<Notify>,
}

/// Unregisters the bridge when its socket connection closes.
pub struct BridgeRegistration {
    hub: PeerHub,
    id: u64,
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.hub.inner.lock() {
            guard.links.retain(|link| link.id != self.id);
            let cancelled: Vec<String> = guard
                .pending
                .iter()
                .filter(|(_, (link_id, _))| *link_id == self.id)
                .map(|(req_id, _)| req_id.clone())
                .collect();
            for req_id in cancelled {
                if let Some((_, waiter)) = guard.pending.remove(&req_id) {
                    let _ = waiter.send(QueryResult::Error {
                        code: "bridge_disconnected".into(),
                        message: "跨设备桥接已断开".into(),
                    });
                }
            }
        }
    }
}

impl PeerHub {
    pub fn register_bridge(
        &self,
        host_id: String,
        host_name: String,
        writer: BridgeWriter,
    ) -> Result<BridgeRegistration> {
        let host_id = host_id.trim();
        if host_id.is_empty() || host_id.len() > 128 {
            bail!("主机标识无效");
        }
        let clean_name = {
            let trimmed = host_name.trim();
            if trimmed.is_empty() {
                host_id.to_owned()
            } else {
                trimmed.chars().take(128).collect()
            }
        };
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("跨设备桥接状态锁异常"))?;
        guard.next_link_id = guard.next_link_id.saturating_add(1);
        let id = guard.next_link_id;
        guard.last_identity = Some((host_id.to_owned(), clean_name.clone()));
        guard.links.push(ActiveBridge {
            id,
            host_id: host_id.to_owned(),
            host_name: clean_name,
            writer,
            registered_instant: tokio::time::Instant::now(),
            registered_wall: std::time::SystemTime::now(),
        });
        drop(guard);
        let _ = self.reconnect.0.send_replace(id);
        Ok(BridgeRegistration {
            hub: self.clone(),
            id,
        })
    }

    /// Subscribe to monotonic bridge-registration generations. Unlike `Notify::notify_waiters`,
    /// `watch::Receiver` retains unseen generation updates emitted while the consumer is busy.
    pub fn subscribe_reconnect(&self) -> watch::Receiver<u64> {
        self.reconnect.0.subscribe()
    }

    pub fn self_identity(&self) -> (String, String) {
        if let Ok(guard) = self.inner.lock() {
            if let Some(link) = guard.links.last() {
                return (link.host_id.clone(), link.host_name.clone());
            }
            if let Some(saved) = &guard.last_identity {
                return saved.clone();
            }
        }
        ("local".into(), "当前主机".into())
    }

    pub fn has_bridge(&self) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|guard| !guard.links.is_empty())
    }

    pub fn activate_watchers(&self) {
        self.watchers_active.store(true, Ordering::SeqCst);
        self.watcher_wake.notify_one();
    }

    pub fn set_watchers_active(&self, active: bool) {
        self.watchers_active.store(active, Ordering::SeqCst);
        if active {
            self.watcher_wake.notify_one();
        }
    }

    pub fn has_active_watchers(&self) -> bool {
        self.watchers_active.load(Ordering::SeqCst)
    }

    pub async fn wait_watchers_activated(&self) {
        while !self.has_active_watchers() {
            self.watcher_wake.notified().await;
        }
    }

    pub fn complete_reply(&self, reply: WireReply) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some((_, waiter)) = guard.pending.remove(&reply.peer_reply_id)
        {
            let _ = waiter.send(reply.result);
        }
    }

    pub const MUTATION_START_BUDGET: Duration = Duration::from_secs(12);

    pub async fn query(&self, query: Query) -> Result<QueryResult> {
        self.query_with_deadline(query, None).await
    }

    pub async fn query_with_deadline(
        &self,
        query: Query,
        start_deadline: Option<tokio::time::Instant>,
    ) -> Result<QueryResult> {
        let is_mutation = matches!(
            query,
            Query::DeliverMessage { .. } | Query::DeliverNotice { .. } | Query::Watch { .. }
        );
        let effective_deadline = if is_mutation {
            Some(
                start_deadline
                    .unwrap_or_else(|| tokio::time::Instant::now() + Self::MUTATION_START_BUDGET),
            )
        } else {
            None
        };
        if let Some(dl) = effective_deadline
            && tokio::time::Instant::now() >= dl
        {
            bail!("跨会话请求准备超时，请求未发送；请稍后重试");
        }
        let (link_id, writer, peer_request_id, rx, registered_instant, registered_wall) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("跨设备桥接状态锁异常"))?;
            let link = guard
                .links
                .last()
                .context("当前无活跃的桌面端 SSH 桥接连接")?;
            let req_id = Uuid::new_v4().to_string();
            let (tx, rx) = oneshot::channel();
            let link_id = link.id;
            let writer = link.writer.clone();
            let reg_inst = link.registered_instant;
            let reg_wall = link.registered_wall;
            guard.pending.insert(req_id.clone(), (link_id, tx));
            (link_id, writer, req_id, rx, reg_inst, reg_wall)
        };
        let (budget_ms, sent_offset_ms) = if let Some(dl) = effective_deadline {
            let Some(remaining) = dl
                .checked_duration_since(tokio::time::Instant::now())
                .filter(|d| !d.is_zero())
            else {
                self.remove_pending(&peer_request_id, link_id);
                bail!("跨会话请求准备超时，请求未发送；请稍后重试");
            };
            let b_ms = u64::try_from(remaining.as_millis())
                .unwrap_or(u64::MAX)
                .clamp(1, 12_000);
            let off_ms = u64::try_from(
                elapsed_since_anchor(registered_instant, registered_wall).as_millis(),
            )
            .unwrap_or(u64::MAX);
            (Some(b_ms), Some(off_ms))
        } else {
            (None, None)
        };
        let mut frame = serde_json::to_vec(&WireRequest {
            peer_request_id: peer_request_id.clone(),
            query,
            budget_ms,
            sent_offset_ms,
        })?;
        if frame.len() > MAX_FRAME {
            self.remove_pending(&peer_request_id, link_id);
            bail!("跨设备查询请求过大");
        }
        frame.push(b'\n');
        match effective_deadline {
            Some(dl) => match tokio::time::timeout_at(dl, writer.send((frame, None))).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.remove_pending(&peer_request_id, link_id);
                    bail!("跨设备桥接通道已关闭");
                }
                Err(_) => {
                    self.remove_pending(&peer_request_id, link_id);
                    bail!("跨会话请求发送超时，桥接通道繁忙；请稍后重试");
                }
            },
            None => {
                if writer.send((frame, None)).await.is_err() {
                    self.remove_pending(&peer_request_id, link_id);
                    bail!("跨设备桥接通道已关闭");
                }
            }
        }
        let policy = crate::timeouts::current();
        let wait_budget = if is_mutation {
            policy.peer_mutation_wait
        } else {
            policy.peer_read_wait
        };
        match tokio::time::timeout(wait_budget, rx).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(_)) => bail!("跨设备桥接连接在响应前断开"),
            Err(_) => {
                self.remove_pending(&peer_request_id, link_id);
                if is_mutation {
                    bail!("跨设备会话投递响应超时，目标可能已接收；请先核对目标状态，勿盲目重发");
                }
                bail!("跨设备会话读取超时");
            }
        }
    }

    fn remove_pending(&self, req_id: &str, link_id: u64) {
        if let Ok(mut guard) = self.inner.lock()
            && guard
                .pending
                .get(req_id)
                .is_some_and(|(owner, _)| *owner == link_id)
        {
            guard.pending.remove(req_id);
        }
    }
}

fn looks_like_env_credential(name: &str, value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("://") && trimmed.contains('@') {
        return true;
    }
    if trimmed.len() < 8 || trimmed.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "true" | "false" | "enabled" | "disabled" | "inherit" | "default"
    ) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    ["TOKEN", "KEY", "SECRET", "PASSWORD", "CREDENTIAL", "AUTH"]
        .iter()
        .any(|part| upper.contains(part))
}

#[derive(Default)]
struct ActiveLeaseRecord {
    /// Complete uncapped set of secrets belonging to currently live `LaunchConfig`s on this
    /// runtime actor (`process`, `immediate`, `queued_configs`, and in-flight control turns).
    /// Naturally bounded by protocol limits (`<= 64` env vars/config, `<= 32` queued entries).
    live: HashSet<String>,
    /// Bounded LRU history of secrets rotated out during earlier turns of this still-open session.
    retired_ring: VecDeque<String>,
}

#[derive(Default)]
struct EphemeralSecretStore {
    next_lease_id: u64,
    active_leases: HashMap<u64, ActiveLeaseRecord>,
    historical_provider_credentials: VecDeque<String>,
    historical_env_secrets: VecDeque<String>,
}

fn insert_explicit_secret_variants(raw: &str, mut push: impl FnMut(String)) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    push(raw.to_owned());
    if trimmed.len() != raw.len() {
        push(trimmed.to_owned());
    }
}

impl EphemeralSecretStore {
    fn push_one_bounded(ring: &mut VecDeque<String>, candidate: String, cap: usize) {
        if let Some(pos) = ring.iter().position(|existing| existing == &candidate) {
            ring.remove(pos);
        } else if ring.len() >= cap {
            ring.pop_front();
        }
        ring.push_back(candidate);
    }

    fn push_bounded(ring: &mut VecDeque<String>, raw: &str, cap: usize) {
        insert_explicit_secret_variants(raw, |candidate| {
            Self::push_one_bounded(ring, candidate, cap);
        });
    }
}

/// Tracks whether a Unix-socket caller has already closed its connection (for example after
/// hitting a client-side timeout) without misclassifying a half-closed (`SHUT_WR`) writer
/// that is still waiting to read its response.
#[derive(Clone, Default)]
pub struct CallerLiveness {
    closed: Arc<AtomicBool>,
    probe: Option<Arc<Mutex<Option<std::os::unix::net::UnixStream>>>>,
}

impl CallerLiveness {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn from_std_clone(stream: Option<std::os::unix::net::UnixStream>) -> Self {
        if let Some(ref s) = stream {
            let _ = s.set_nonblocking(true);
        }
        Self {
            closed: Arc::new(AtomicBool::new(false)),
            probe: stream.map(|s| Arc::new(Mutex::new(Some(s)))),
        }
    }

    pub fn mark_closed_and_release(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(ref probe) = self.probe
            && let Ok(mut guard) = probe.lock()
        {
            guard.take();
        }
    }

    pub fn is_disconnected(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return true;
        }
        let Some(ref probe) = self.probe else {
            return false;
        };
        let Ok(mut guard) = probe.lock() else {
            return false;
        };
        let Some(ref mut stream) = *guard else {
            return self.closed.load(Ordering::SeqCst);
        };
        match std::io::Write::write(stream, &[]) {
            Ok(_) => false,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                false
            }
            Err(_) => {
                self.closed.store(true, Ordering::SeqCst);
                guard.take();
                true
            }
        }
    }
}

pub struct ReleaseCallerLiveness(pub CallerLiveness);

impl Drop for ReleaseCallerLiveness {
    fn drop(&mut self) {
        self.0.mark_closed_and_release();
    }
}

/// Acquires SQLite's `BEGIN IMMEDIATE` write lock within the caller's remaining start budget,
/// re-verifies both `deadline` and `caller_liveness` after acquiring the lock and again before
/// `COMMIT`, and rolls back cleanly if the caller timed out or disconnected while waiting.
pub fn with_guarded_sqlite_write<T>(
    store: &Store,
    deadline: Option<tokio::time::Instant>,
    caller_liveness: &CallerLiveness,
    timeout_message: &str,
    f: impl FnOnce(&Store) -> Result<T>,
) -> Result<T> {
    const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
    if caller_liveness.is_disconnected() {
        bail!("{timeout_message}");
    }
    let busy_budget = if let Some(dl) = deadline {
        let Some(rem) = dl
            .checked_duration_since(tokio::time::Instant::now())
            .filter(|d| !d.is_zero())
        else {
            bail!("{timeout_message}");
        };
        let ceil_ms = u64::try_from(rem.as_nanos().div_ceil(1_000_000))
            .unwrap_or(u64::MAX)
            .max(1);
        Duration::from_millis(ceil_ms).min(PeerHub::MUTATION_START_BUDGET)
    } else {
        DEFAULT_BUSY_TIMEOUT
    };

    struct SqliteWriteTxGuard<'a> {
        db: &'a rusqlite::Connection,
        in_tx: bool,
        default_timeout: Duration,
    }
    impl Drop for SqliteWriteTxGuard<'_> {
        fn drop(&mut self) {
            if self.in_tx {
                let _ = self.db.execute_batch("ROLLBACK");
            }
            let _ = self.db.busy_timeout(self.default_timeout);
        }
    }

    let _ = store.db.busy_timeout(busy_budget);
    let mut guard = SqliteWriteTxGuard {
        db: &store.db,
        in_tx: false,
        default_timeout: DEFAULT_BUSY_TIMEOUT,
    };
    match guard.db.execute_batch("BEGIN IMMEDIATE") {
        Ok(()) => {
            guard.in_tx = true;
        }
        Err(rusqlite::Error::SqliteFailure(err, _))
            if matches!(
                err.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) && (deadline.is_some() || caller_liveness.is_disconnected()) =>
        {
            bail!("{timeout_message}");
        }
        Err(err) => return Err(err.into()),
    }
    if caller_liveness.is_disconnected()
        || deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl)
    {
        bail!("{timeout_message}");
    }
    let value = f(store)?;
    if caller_liveness.is_disconnected()
        || deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl)
    {
        bail!("{timeout_message}");
    }
    guard.db.execute_batch("COMMIT")?;
    guard.in_tx = false;
    Ok(value)
}

/// Clamps SQLite `busy_timeout` for operations that manage their own `rusqlite::Transaction`
/// and supplies a pre-commit check that aborts (rolling back the transaction) if the caller
/// timed out or disconnected while waiting for SQLite's write lock.
pub fn with_sqlite_write_budget<T>(
    store: &mut Store,
    deadline: Option<tokio::time::Instant>,
    caller_liveness: &CallerLiveness,
    timeout_message: &str,
    f: impl FnOnce(&mut Store, &dyn Fn() -> Result<()>) -> Result<T>,
) -> Result<T> {
    const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
    if caller_liveness.is_disconnected() {
        bail!("{timeout_message}");
    }
    let busy_budget = if let Some(dl) = deadline {
        let Some(rem) = dl
            .checked_duration_since(tokio::time::Instant::now())
            .filter(|d| !d.is_zero())
        else {
            bail!("{timeout_message}");
        };
        let ceil_ms = u64::try_from(rem.as_nanos().div_ceil(1_000_000))
            .unwrap_or(u64::MAX)
            .max(1);
        Duration::from_millis(ceil_ms).min(PeerHub::MUTATION_START_BUDGET)
    } else {
        DEFAULT_BUSY_TIMEOUT
    };
    let _ = store.db.busy_timeout(busy_budget);
    let check = || -> Result<()> {
        if caller_liveness.is_disconnected()
            || deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl)
        {
            bail!("{timeout_message}");
        }
        Ok(())
    };
    let res = f(store, &check);
    let _ = store.db.busy_timeout(DEFAULT_BUSY_TIMEOUT);
    match res {
        Err(err)
            if (deadline.is_some() || caller_liveness.is_disconnected())
                && err.downcast_ref::<rusqlite::Error>().is_some_and(|sqle| {
                    matches!(
                        sqle,
                        rusqlite::Error::SqliteFailure(code, _)
                            if matches!(
                                code.code,
                                rusqlite::ErrorCode::DatabaseBusy
                                    | rusqlite::ErrorCode::DatabaseLocked
                            )
                    )
                }) =>
        {
            bail!("{timeout_message}");
        }
        other => other,
    }
}

static EPHEMERAL_SECRETS: OnceLock<Mutex<EphemeralSecretStore>> = OnceLock::new();

fn secret_store() -> &'static Mutex<EphemeralSecretStore> {
    EPHEMERAL_SECRETS.get_or_init(|| Mutex::new(EphemeralSecretStore::default()))
}

/// Pins a live runtime actor's Provider and custom-environment secrets so ring turnover
/// or large `AgentEnvironment` maps can never evict an active session's credentials.
pub struct ActiveSecretLease {
    id: u64,
}

impl Default for ActiveSecretLease {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveSecretLease {
    pub fn new() -> Self {
        let mut store = secret_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.next_lease_id = store.next_lease_id.wrapping_add(1);
        let id = store.next_lease_id;
        store.active_leases.insert(id, ActiveLeaseRecord::default());
        Self { id }
    }

    #[cfg(test)]
    pub fn pin(&self, values: &[String]) {
        if values.is_empty() {
            return;
        }
        let Ok(mut store) = secret_store().lock() else {
            return;
        };
        let entry = store.active_leases.entry(self.id).or_default();
        for raw in values {
            insert_explicit_secret_variants(raw, |candidate| {
                entry.live.insert(candidate);
            });
        }
    }

    pub fn pin_config(&self, config: &crate::providers::LaunchConfig) {
        let values = config.secret_values();
        let Ok(mut store) = secret_store().lock() else {
            return;
        };
        if let Some(ref p) = config.provider {
            EphemeralSecretStore::push_bounded(
                &mut store.historical_provider_credentials,
                &p.credential,
                256,
            );
        }
        let entry = store.active_leases.entry(self.id).or_default();
        for raw in values {
            insert_explicit_secret_variants(&raw, |candidate| {
                entry.live.insert(candidate);
            });
        }
    }

    pub fn sync_live<'a>(
        &self,
        configs: impl IntoIterator<Item = &'a crate::providers::LaunchConfig>,
    ) {
        let mut new_live = HashSet::new();
        let mut creds = Vec::new();
        for cfg in configs {
            if let Some(ref p) = cfg.provider {
                creds.push(p.credential.clone());
            }
            for raw in cfg.secret_values() {
                insert_explicit_secret_variants(&raw, |candidate| {
                    new_live.insert(candidate);
                });
            }
        }
        let Ok(mut store) = secret_store().lock() else {
            return;
        };
        for cred in &creds {
            EphemeralSecretStore::push_bounded(
                &mut store.historical_provider_credentials,
                cred,
                256,
            );
        }
        let entry = store.active_leases.entry(self.id).or_default();
        let retired: Vec<String> = entry
            .live
            .iter()
            .filter(|old| !new_live.contains(*old))
            .cloned()
            .collect();
        for val in retired {
            EphemeralSecretStore::push_bounded(&mut entry.retired_ring, &val, 256);
        }
        entry.live = new_live;
    }
}

impl Drop for ActiveSecretLease {
    fn drop(&mut self) {
        let Ok(mut store) = secret_store().lock() else {
            return;
        };
        if let Some(record) = store.active_leases.remove(&self.id) {
            for val in record.retired_ring {
                EphemeralSecretStore::push_bounded(&mut store.historical_env_secrets, &val, 512);
            }
            for val in record.live {
                EphemeralSecretStore::push_bounded(&mut store.historical_env_secrets, &val, 512);
            }
        }
    }
}

pub fn remember_ephemeral_config(config: &crate::providers::LaunchConfig) {
    let values = config.secret_values();
    let Ok(mut store) = secret_store().lock() else {
        return;
    };
    if let Some(ref p) = config.provider {
        EphemeralSecretStore::push_bounded(
            &mut store.historical_provider_credentials,
            &p.credential,
            256,
        );
    }
    let cred_raw = config.provider.as_ref().map(|p| p.credential.as_str());
    for raw in &values {
        if cred_raw == Some(raw.as_str()) {
            continue;
        }
        EphemeralSecretStore::push_bounded(&mut store.historical_env_secrets, raw, 512);
    }
}

#[cfg(test)]
pub fn remember_ephemeral_secrets(values: &[String]) {
    let Ok(mut store) = secret_store().lock() else {
        return;
    };
    for raw in values {
        EphemeralSecretStore::push_bounded(&mut store.historical_env_secrets, raw, 512);
    }
}

pub fn host_redactor(providers: &Arc<Mutex<ProviderStore>>) -> Redactor {
    let mut secrets = providers
        .lock()
        .map(|store| store.secret_values())
        .unwrap_or_default();
    if let Some(store_lock) = EPHEMERAL_SECRETS.get()
        && let Ok(guard) = store_lock.lock()
    {
        for lease in guard.active_leases.values() {
            secrets.extend(lease.live.iter().cloned());
            secrets.extend(lease.retired_ring.iter().cloned());
        }
        secrets.extend(guard.historical_provider_credentials.iter().cloned());
        secrets.extend(guard.historical_env_secrets.iter().cloned());
    }
    let command = crate::agent_environment::command("unused");
    for (k, v) in std::env::vars_os() {
        let name = k.to_string_lossy();
        let value = v.to_string_lossy();
        if looks_like_env_credential(&name, &value) {
            secrets.push(value.into_owned());
        }
    }
    for (k, v) in command.as_std().get_envs() {
        if let Some(v) = v {
            let name = k.to_string_lossy();
            let value = v.to_string_lossy();
            if looks_like_env_credential(&name, &value) {
                secrets.push(value.into_owned());
            }
        }
    }
    Redactor::new(secrets)
}

fn scrub_inline_tokens(input: &str) -> String {
    // Mask common inline token prefixes (Bearer tokens, sk-*, ghp_*, and URL user:pass@)
    // in addition to exact host/provider secret redaction.
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    'outer: while !rest.is_empty() {
        if let Some(after_bearer) = rest
            .strip_prefix("Bearer ")
            .or_else(|| rest.strip_prefix("bearer "))
        {
            let token_len = after_bearer
                .bytes()
                .take_while(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'=' | b'/')
                })
                .count();
            if token_len >= 12 {
                out.push_str("Bearer [redacted]");
                rest = &after_bearer[token_len..];
                continue 'outer;
            }
        }
        for prefix in ["sk-", "ghp_", "gho_", "github_pat_", "xoxb-", "xoxp-"] {
            if let Some(after_prefix) = rest.strip_prefix(prefix) {
                let token_len = after_prefix
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count();
                if token_len >= 16 {
                    out.push_str("[redacted]");
                    rest = &after_prefix[token_len..];
                    continue 'outer;
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

pub fn redact_outbound_text(redactor: &Redactor, text: &str) -> String {
    redactor.text(&scrub_inline_tokens(text))
}

pub fn redact_title(redactor: &Redactor, title: &str) -> String {
    clean_text(redactor, title, 128)
}

fn clean_text(redactor: &Redactor, text: &str, max_chars: usize) -> String {
    let redacted = redact_outbound_text(redactor, text);
    let end = redacted
        .char_indices()
        .nth(max_chars)
        .map_or(redacted.len(), |(idx, _)| idx);
    if end < redacted.len() {
        let mut s = redacted[..end].to_owned();
        s.push_str("…（已截断）");
        s
    } else {
        redacted
    }
}

fn strip_user_manifests(raw: &str) -> &str {
    let mut body = raw;
    for marker in REF_MARKERS {
        if let Some(idx) = body.rfind(marker) {
            let tail = &body[idx + marker.len()..];
            if serde_json::from_str::<Value>(tail)
                .ok()
                .is_some_and(|v| v.is_array())
            {
                body = &body[..idx];
                break;
            }
        }
    }
    if let Some(idx) = body.rfind(ANNOTATION_MARKER) {
        let tail = &body[idx + ANNOTATION_MARKER.len()..];
        if serde_json::from_str::<Value>(tail)
            .ok()
            .is_some_and(|v| v.get("version").is_some())
        {
            body = &body[..idx];
        }
    }
    body.trim()
}

fn summarize_tool_input(redactor: &Redactor, input: &Value) -> String {
    if let Some(obj) = input.as_object() {
        for key in [
            "command",
            "cmd",
            "file_path",
            "path",
            "pattern",
            "query",
            "url",
            "description",
            "prompt",
        ] {
            if let Some(val) = obj.get(key).and_then(Value::as_str)
                && !val.trim().is_empty()
            {
                return clean_text(
                    redactor,
                    &format!("{key}: {}", val.trim()),
                    TOOL_INPUT_CHARS,
                );
            }
        }
    }
    let serialized = match input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    clean_text(redactor, serialized.trim(), TOOL_INPUT_CHARS)
}

fn summarize_tool_output(redactor: &Redactor, content: &Value) -> Option<String> {
    let raw = match content {
        Value::Null => return None,
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if item.get("type").and_then(Value::as_str) == Some("image") {
                    parts.push("[image]".to_owned());
                } else if let Some(text) = item.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    parts.push(text.trim().to_owned());
                }
            }
            parts.join("\n")
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(clean_text(redactor, trimmed, TOOL_OUTPUT_CHARS))
    }
}

struct ParsedTurn {
    request_id: String,
    at: f64,
    user_text: String,
    assistant_text: String,
    tools: Vec<SessionToolDigest>,
    changed_files: Vec<TaskChange>,
    changed_total: u32,
    subagent_count: u32,
    status: Option<Status>,
    events_truncated: bool,
}

fn format_reply_with_truncation(
    redactor: &Redactor,
    text: &str,
    max_chars: usize,
    events_truncated: bool,
) -> String {
    let mut out = clean_text(redactor, text.trim(), max_chars);
    if events_truncated {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!(
            "[提示：该轮事件数超过单轮读取上限（{PER_TURN_EVENT_CAP} 条），中间部分流式事件已省略]"
        ));
    }
    out
}

fn verify_visible_session(store: &Store, session_id: &str) -> Result<(Session, Project, f64)> {
    let session = store.session(session_id)?;
    let hidden: bool = store.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hidden_projects WHERE project_id=?1)",
        [&session.project_id],
        |row| row.get(0),
    )?;
    if hidden {
        bail!("会话所属项目已隐藏或不可访问");
    }
    let project = store.project(&session.project_id)?;
    let updated_at: f64 = store
        .db
        .query_row(
            "SELECT COALESCE((SELECT e.at FROM events e WHERE e.session_id=?1
                AND json_extract(e.data,'$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                ORDER BY e.seq DESC LIMIT 1), ?2)",
            params![session_id, session.created_at],
            |row| row.get(0),
        )
        .unwrap_or(session.created_at);
    Ok((session, project, updated_at))
}

fn build_meta(
    host_id: &str,
    host_name: &str,
    session: &Session,
    project: &Project,
    updated_at: f64,
    redactor: &Redactor,
) -> SessionSummaryItem {
    SessionSummaryItem {
        host_id: host_id.to_owned(),
        host_name: host_name.to_owned(),
        project_id: project.id.clone(),
        project_name: clean_text(redactor, &project.name, 256),
        project_path: project.path.clone(),
        session_id: session.id.clone(),
        title: clean_text(redactor, &session.title, 256),
        agent: session.agent.clone(),
        status: session.status.clone(),
        updated_at,
        created_at: session.created_at,
        archived: session.archived,
    }
}

fn load_subagents(store: &Store, session_id: &str, redactor: &Redactor) -> Vec<Subagent> {
    let Ok((mut items, _, _)) = store.subagents_page(session_id, 0) else {
        return Vec::new();
    };
    items.truncate(SUBAGENT_LIMIT);
    for item in &mut items {
        item.title = clean_text(redactor, &item.title, 256);
        if let Some(summary) = &item.summary {
            item.summary = Some(clean_text(redactor, summary, 1_200));
        }
    }
    items
}

struct TurnBoundaries {
    total_turns: usize,
    base_turn: usize,
    seqs: Vec<i64>,
}

fn session_turn_boundaries(store: &Store, session_id: &str) -> Result<TurnBoundaries> {
    let mut desc_seqs = store
        .db
        .prepare(
            "SELECT seq FROM events
             WHERE session_id = ?1
               AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
             ORDER BY seq DESC
             LIMIT ?2",
        )?
        .query_map(params![session_id, (MAX_INDEXED_TURNS + 1) as i64], |row| {
            row.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    if desc_seqs.len() <= MAX_INDEXED_TURNS {
        desc_seqs.reverse();
        let total = desc_seqs.len();
        return Ok(TurnBoundaries {
            total_turns: total,
            base_turn: 0,
            seqs: desc_seqs,
        });
    }

    desc_seqs.truncate(MAX_INDEXED_TURNS);
    desc_seqs.reverse();
    let total_turns: usize = store.db.query_row(
        "SELECT COUNT(*) FROM events
         WHERE session_id = ?1
           AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')",
        [session_id],
        |row| row.get::<_, i64>(0).map(|n| n.max(0) as usize),
    )?;
    let base_turn = total_turns.saturating_sub(desc_seqs.len());
    Ok(TurnBoundaries {
        total_turns,
        base_turn,
        seqs: desc_seqs,
    })
}

struct SingleTurnParse {
    turn: ParsedTurn,
    events_scanned: usize,
    truncated: bool,
    payload_clipped: bool,
}

fn parse_status_str(raw: &str) -> Option<Status> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

fn apply_turn_tail_metadata(
    store: &Store,
    session_id: &str,
    after_seq: i64,
    seq_end_exclusive: i64,
    turn: &mut ParsedTurn,
) -> Result<()> {
    let mut tail = store
        .db
        .prepare(
            "SELECT
                 CASE WHEN length(data) <= ?4 THEN data ELSE NULL END,
                 CASE WHEN json_extract(data, '$.kind') = 'state' THEN json_extract(data, '$.status') ELSE NULL END
             FROM events
             WHERE session_id = ?1
               AND seq > ?2
               AND seq < ?3
               AND json_extract(data, '$.kind') IN ('turn_changes', 'state')
             ORDER BY seq DESC
             LIMIT 16",
        )?
        .query_map(
            params![session_id, after_seq, seq_end_exclusive, EVENT_ROW_CAP],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tail.reverse();
    for (raw_opt, state_status_opt) in tail {
        if let Some(raw) = raw_opt {
            let Ok(ev) = serde_json::from_str::<EventKind>(&raw) else {
                continue;
            };
            match ev {
                EventKind::TurnChanges { changes } => {
                    turn.changed_total = changes
                        .summary
                        .total_files
                        .unwrap_or(changes.summary.entries.len() as u32);
                    turn.changed_files = changes.summary.entries;
                }
                EventKind::State { status, .. } => {
                    turn.status = Some(status);
                }
                _ => {}
            }
        } else if let Some(status) = state_status_opt.as_deref().and_then(parse_status_str) {
            turn.status = Some(status);
        }
    }
    Ok(())
}

fn parse_single_turn(
    store: &Store,
    session_id: &str,
    redactor: &Redactor,
    (seq_start, seq_end_exclusive): (i64, Option<i64>),
    reply_char_cap: usize,
    child_reports: &mut HashMap<String, String>,
) -> Result<Option<SingleTurnParse>> {
    let upper = seq_end_exclusive.unwrap_or(i64::MAX);
    let mut cursor_seq = seq_start.saturating_sub(1);
    let mut current: Option<ParsedTurn> = None;
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    let mut raw_tools: HashMap<String, EventKind> = HashMap::new();
    let mut scanned = 0usize;
    let mut truncated = false;
    let mut payload_clipped = false;
    let raw_reply_byte_cap = reply_char_cap.saturating_mul(4).max(65_536);

    loop {
        let remaining = PER_TURN_EVENT_CAP.saturating_sub(scanned);
        if remaining == 0 {
            let has_more: bool = store.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE session_id = ?1 AND seq > ?2 AND seq < ?3)",
                params![session_id, cursor_seq, upper],
                |row| row.get(0),
            )?;
            if has_more {
                truncated = true;
                if let Some(ref mut turn) = current {
                    apply_turn_tail_metadata(store, session_id, cursor_seq, upper, turn)?;
                }
            }
            break;
        }
        let batch_limit = (remaining as i64).min(EVENT_STREAM_PAGE);
        let rows = store
            .db
            .prepare(
                "SELECT
                     seq,
                     at,
                     CASE WHEN length(data) <= ?4 THEN data ELSE NULL END,
                     length(data),
                     CASE WHEN json_extract(data, '$.kind') = 'state' THEN json_extract(data, '$.status') ELSE NULL END
                 FROM events
                 WHERE session_id = ?1 AND seq > ?2 AND seq < ?3
                 ORDER BY seq ASC
                 LIMIT ?5",
            )?
            .query_map(
                params![session_id, cursor_seq, upper, EVENT_ROW_CAP, batch_limit],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, f64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if rows.is_empty() {
            break;
        }
        let row_count = rows.len();
        scanned = scanned.saturating_add(row_count);

        for (seq, at, raw_json, byte_len, state_status_opt) in rows {
            cursor_seq = seq;
            let Some(raw_json) = raw_json else {
                payload_clipped = true;
                if let Some(ref mut turn) = current {
                    if let Some(status) = state_status_opt.as_deref().and_then(parse_status_str) {
                        turn.status = Some(status);
                    } else if turn.assistant_text.is_empty() {
                        turn.assistant_text =
                            format!("[包含超大事件记录（{byte_len} 字节），已省略原始负载]");
                    }
                }
                continue;
            };
            let Ok(event) = serde_json::from_str::<EventKind>(&raw_json) else {
                continue;
            };
            match event {
                EventKind::User { text, request_id }
                | EventKind::QueuedMessageSent { text, request_id } => {
                    if current.is_none() {
                        let stripped = strip_user_manifests(&text);
                        if stripped.chars().count() > DETAIL_USER_CHARS {
                            payload_clipped = true;
                        }
                        current = Some(ParsedTurn {
                            request_id,
                            at,
                            user_text: clean_text(redactor, stripped, DETAIL_USER_CHARS),
                            assistant_text: String::new(),
                            tools: Vec::new(),
                            changed_files: Vec::new(),
                            changed_total: 0,
                            subagent_count: 0,
                            status: None,
                            events_truncated: false,
                        });
                    }
                }
                EventKind::Text { text } => {
                    if let Some(ref mut turn) = current {
                        if turn.assistant_text.len() < raw_reply_byte_cap {
                            turn.assistant_text.push_str(&text);
                        } else {
                            payload_clipped = true;
                        }
                    }
                }
                EventKind::Tool { id, name, input } => {
                    raw_tools.insert(
                        id.clone(),
                        EventKind::Tool {
                            id: id.clone(),
                            name: name.clone(),
                            input: input.clone(),
                        },
                    );
                    if let Some(ref mut turn) = current
                        && turn.tools.len() < TOOL_LIMIT_PER_TURN
                    {
                        let pos = turn.tools.len();
                        turn.tools.push(SessionToolDigest {
                            id: id.clone(),
                            name: clean_text(redactor, &name, 128),
                            input_summary: summarize_tool_input(redactor, &input),
                            output_summary: None,
                            is_error: false,
                        });
                        tool_index.insert(id, pos);
                    }
                }
                EventKind::ToolResult {
                    id,
                    content,
                    is_error,
                } => {
                    if let Some(tool_ev) = raw_tools.get(&id) {
                        let res_ev = EventKind::ToolResult {
                            id: id.clone(),
                            content: content.clone(),
                            is_error,
                        };
                        if let Some(report) =
                            crate::agents::confirmed_child_report(tool_ev, &res_ev)
                        {
                            child_reports.insert(id.clone(), clean_text(redactor, &report, 1_200));
                        }
                    }
                    if let Some(&tool_pos) = tool_index.get(&id)
                        && let Some(ref mut turn) = current
                        && let Some(tool) = turn.tools.get_mut(tool_pos)
                    {
                        tool.is_error = is_error;
                        tool.output_summary = summarize_tool_output(redactor, &content);
                    }
                }
                EventKind::TurnChanges { changes } => {
                    if let Some(ref mut turn) = current {
                        turn.changed_total = changes
                            .summary
                            .total_files
                            .unwrap_or(changes.summary.entries.len() as u32);
                        turn.changed_files = changes.summary.entries;
                    }
                }
                EventKind::Subagent { update } => {
                    if update.title.is_some()
                        && let Some(ref mut turn) = current
                    {
                        turn.subagent_count = turn.subagent_count.saturating_add(1);
                    }
                }
                EventKind::State { status, .. } => {
                    if let Some(ref mut turn) = current {
                        turn.status = Some(status);
                    }
                }
                _ => {}
            }
        }

        if row_count < batch_limit as usize {
            break;
        }
    }

    let Some(mut turn) = current else {
        return Ok(None);
    };
    if turn.assistant_text.trim().chars().count() > reply_char_cap {
        payload_clipped = true;
    }
    turn.assistant_text = clean_text(redactor, turn.assistant_text.trim(), reply_char_cap);
    turn.events_truncated = truncated;
    if turn.changed_files.is_empty()
        && !turn.request_id.is_empty()
        && let Ok(frozen) = store.turn_changes(session_id, &turn.request_id)
    {
        let summary = frozen.changes.summary;
        turn.changed_total = summary.total_files.unwrap_or(summary.entries.len() as u32);
        turn.changed_files = summary.entries;
    }
    Ok(Some(SingleTurnParse {
        turn,
        events_scanned: scanned,
        truncated,
        payload_clipped,
    }))
}

type ParsedTurnRange = (Vec<(usize, ParsedTurn)>, HashMap<String, String>);

fn parse_session_turn_range(
    store: &Store,
    session_id: &str,
    redactor: &Redactor,
    bounds: &TurnBoundaries,
    start_turn: usize,
    end_turn: usize,
) -> Result<ParsedTurnRange> {
    let mut out = Vec::new();
    let mut child_reports = HashMap::new();
    let effective_start = start_turn.max(bounds.base_turn);
    let effective_end = end_turn.min(bounds.total_turns);
    if effective_start >= effective_end {
        return Ok((out, child_reports));
    }
    for turn_idx in effective_start..effective_end {
        let rel = turn_idx - bounds.base_turn;
        let seq_start = bounds.seqs[rel];
        let seq_end = bounds.seqs.get(rel + 1).copied();
        if let Some(parsed) = parse_single_turn(
            store,
            session_id,
            redactor,
            (seq_start, seq_end),
            DETAIL_REPLY_CHARS,
            &mut child_reports,
        )? {
            out.push((turn_idx, parsed.turn));
        }
    }
    Ok((out, child_reports))
}

fn enrich_subagents(
    mut subagents: Vec<Subagent>,
    child_reports: &HashMap<String, String>,
) -> Vec<Subagent> {
    for sub in &mut subagents {
        if sub.summary.as_deref().is_none_or(|s| s.trim().is_empty())
            && let Some(tool_id) = &sub.tool_use_id
            && let Some(report) = child_reports.get(tool_id)
        {
            sub.summary = Some(report.clone());
        }
    }
    subagents
}

fn is_side_chat_session(store: &Store, session_id: &str) -> bool {
    store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM side_chats WHERE session_id = ?1)",
            [session_id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

pub fn local_catalog(
    store: &Store,
    redactor: &Redactor,
    (host_id, host_name): (&str, &str),
    query: Option<&str>,
    limit: Option<u32>,
    include_archived: bool,
    session_ids: Option<&[String]>,
) -> Result<(Vec<SessionSummaryItem>, Vec<String>)> {
    let cap = limit.unwrap_or(50).clamp(1, 200) as usize;
    let needle = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let mut warnings = Vec::new();

    if let Some(ids) = session_ids {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut unique_total = 0usize;
        for raw_id in ids {
            let sid = raw_id.trim();
            if sid.is_empty() || !seen.insert(sid) {
                continue;
            }
            unique_total = unique_total.saturating_add(1);
            if seen.len() > MAX_SCOPED_SESSION_IDS {
                continue;
            }
            if is_side_chat_session(store, sid) {
                continue;
            }
            let Ok((session, project, updated_at)) = verify_visible_session(store, sid) else {
                continue;
            };
            if !include_archived && session.archived {
                continue;
            }
            if let Some(ref q) = needle {
                let matched = session.title.to_lowercase().contains(q)
                    || project.name.to_lowercase().contains(q)
                    || project.path.to_lowercase().contains(q);
                if !matched {
                    continue;
                }
            }
            out.push(build_meta(
                host_id, host_name, &session, &project, updated_at, redactor,
            ));
        }
        if unique_total > MAX_SCOPED_SESSION_IDS {
            warnings.push(format!(
                "已授权对话总数超过单次目录检索上限（{MAX_SCOPED_SESSION_IDS} 个），更早授权记录未完整展示"
            ));
        }
        out.sort_by(|a, b| {
            b.updated_at
                .total_cmp(&a.updated_at)
                .then_with(|| b.session_id.cmp(&a.session_id))
        });
        if out.len() > cap {
            let total_matched = out.len();
            out.truncate(cap);
            warnings.push(format!(
                "主机 `{host_name}` 已授权对话共匹配 {total_matched} 条，当前按最近更新时间展示前 {cap} 条；可通过 --query 过滤或调整 --limit"
            ));
        }
        return Ok((out, warnings));
    }

    let scan_cap = if needle.is_some() { 500i64 } else { cap as i64 };
    let mut stmt = store.db.prepare(
        "WITH catalog AS (
            SELECT s.id, s.data, p.id AS pid, p.name AS pname, p.path AS ppath,
                COALESCE((SELECT e.at FROM events e WHERE e.session_id = s.id
                    AND json_extract(e.data,'$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                    ORDER BY e.seq DESC LIMIT 1), json_extract(s.data,'$.created_at')) AS updated_at
            FROM sessions s
            JOIN projects p ON p.id = s.project_id
            WHERE (?1 != 0 OR COALESCE(json_extract(s.data,'$.archived'), 0) = 0)
              AND s.id NOT IN (SELECT session_id FROM side_chats)
              AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)
        )
        SELECT data, pid, pname, ppath, updated_at FROM catalog
        ORDER BY updated_at DESC, id DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![i32::from(include_archived), scan_cap], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, f64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut out = Vec::new();
    for (data, pid, pname, ppath, updated_at) in rows {
        let Ok(session) = serde_json::from_str::<Session>(&data) else {
            continue;
        };
        if let Some(ref q) = needle {
            let matched = session.title.to_lowercase().contains(q)
                || pname.to_lowercase().contains(q)
                || ppath.to_lowercase().contains(q);
            if !matched {
                continue;
            }
        }
        let project = Project {
            id: pid,
            name: pname,
            path: ppath,
        };
        out.push(build_meta(
            host_id, host_name, &session, &project, updated_at, redactor,
        ));
        if out.len() >= cap {
            break;
        }
    }
    Ok((out, warnings))
}

pub fn local_overview(
    store: &Store,
    redactor: &Redactor,
    host_id: &str,
    host_name: &str,
    session_id: &str,
    turn_offset: Option<u32>,
    turn_limit: Option<u32>,
) -> Result<SessionOverview> {
    let (session, project, updated_at) = verify_visible_session(store, session_id)?;
    let meta = build_meta(host_id, host_name, &session, &project, updated_at, redactor);
    let bounds = session_turn_boundaries(store, session_id)?;
    let total_turns = bounds.total_turns as u32;
    let limit = turn_limit
        .unwrap_or(OVERVIEW_TURN_DEFAULT)
        .clamp(1, OVERVIEW_TURN_MAX) as usize;
    let start = match turn_offset {
        Some(off) if off > 0 => {
            let requested = off.saturating_sub(1) as usize;
            if requested < bounds.base_turn {
                bail!(
                    "会话共有 {total_turns} 轮，请求起始第 {off} 轮超出单次可索引历史范围（仅保留最近 {MAX_INDEXED_TURNS} 轮，即第 {}–{total_turns} 轮）",
                    bounds.base_turn + 1
                );
            }
            requested.min(bounds.total_turns)
        }
        _ => bounds.total_turns.saturating_sub(limit),
    };
    let end = (start + limit).min(bounds.total_turns);
    let (parsed, child_reports) =
        parse_session_turn_range(store, session_id, redactor, &bounds, start, end)?;
    let turns = parsed
        .into_iter()
        .map(|(turn_idx, turn)| SessionTurnDigest {
            turn_index: (turn_idx + 1) as u32,
            request_id: turn.request_id,
            at: turn.at,
            user_text: clean_text(redactor, &turn.user_text, OVERVIEW_USER_CHARS),
            assistant_text: format_reply_with_truncation(
                redactor,
                &turn.assistant_text,
                OVERVIEW_REPLY_CHARS,
                turn.events_truncated,
            ),
            tool_count: turn.tools.len() as u32,
            changed_files: turn.changed_total.max(turn.changed_files.len() as u32),
            subagent_count: turn.subagent_count,
            status: turn.status,
        })
        .collect();
    let subagents = enrich_subagents(load_subagents(store, session_id, redactor), &child_reports);
    Ok(SessionOverview {
        meta,
        total_turns,
        turns,
        subagents,
        cached_fallback: false,
        snapshot_at: None,
    })
}

pub fn local_turn_detail(
    store: &Store,
    redactor: &Redactor,
    host_id: &str,
    host_name: &str,
    session_id: &str,
    turn_index: u32,
) -> Result<SessionTurnDetail> {
    if turn_index == 0 {
        bail!("轮次编号从 1 开始");
    }
    let (session, project, updated_at) = verify_visible_session(store, session_id)?;
    let meta = build_meta(host_id, host_name, &session, &project, updated_at, redactor);
    let bounds = session_turn_boundaries(store, session_id)?;
    let total_turns = bounds.total_turns as u32;
    let pos = (turn_index - 1) as usize;
    if pos >= bounds.total_turns {
        bail!("会话共有 {total_turns} 轮，未找到第 {turn_index} 轮");
    }
    if pos < bounds.base_turn {
        bail!(
            "会话共有 {total_turns} 轮，第 {turn_index} 轮超出单次可索引历史范围（最近 {MAX_INDEXED_TURNS} 轮）"
        );
    }
    let (mut parsed, child_reports) =
        parse_session_turn_range(store, session_id, redactor, &bounds, pos, pos + 1)?;
    let Some((_, turn)) = parsed.pop() else {
        bail!("未找到第 {turn_index} 轮事件记录");
    };
    let subagents = enrich_subagents(load_subagents(store, session_id, redactor), &child_reports);
    Ok(SessionTurnDetail {
        meta,
        turn_index,
        total_turns,
        request_id: turn.request_id,
        at: turn.at,
        user_text: turn.user_text,
        assistant_text: format_reply_with_truncation(
            redactor,
            &turn.assistant_text,
            DETAIL_REPLY_CHARS,
            turn.events_truncated,
        ),
        tools: turn.tools,
        changed_files: turn.changed_files,
        subagents,
        status: turn.status,
        cached_fallback: false,
        snapshot_at: None,
    })
}

fn excerpt_around(text: &str, needle_lower: &str, radius_chars: usize) -> Option<String> {
    let lower = text.to_lowercase();
    let byte_pos = lower.find(needle_lower)?;
    // Map character window safely over original redacted text by char count approximation.
    let prefix_chars = lower[..byte_pos].chars().count();
    let start_char = prefix_chars.saturating_sub(radius_chars / 2);
    let snippet: String = text
        .chars()
        .skip(start_char)
        .take(radius_chars)
        .collect::<String>()
        .replace('\n', " ");
    Some(if start_char > 0 {
        format!("…{}…", snippet.trim())
    } else {
        snippet.trim().to_owned()
    })
}

pub fn local_search(
    store: &Store,
    redactor: &Redactor,
    (host_id, host_name): (&str, &str),
    query: &str,
    session_id: Option<&str>,
    session_ids: Option<&[String]>,
    limit: Option<u32>,
) -> Result<(Vec<SessionSearchHit>, Vec<String>)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        bail!("搜索关键词不能为空");
    }
    let needle = trimmed.to_lowercase();
    let cap = limit.unwrap_or(20).clamp(1, 100) as usize;
    let probe_cap = cap.saturating_add(1);
    let mut warnings = Vec::new();

    let candidates: Vec<SessionSummaryItem> = if let Some(sid) = session_id {
        let (session, project, updated_at) = verify_visible_session(store, sid)?;
        vec![build_meta(
            host_id, host_name, &session, &project, updated_at, redactor,
        )]
    } else if let Some(ids) = session_ids {
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut unique_total = 0usize;
        for raw_id in ids {
            let sid = raw_id.trim();
            if sid.is_empty() || !seen.insert(sid) {
                continue;
            }
            unique_total = unique_total.saturating_add(1);
            if seen.len() > MAX_SCOPED_SESSION_IDS {
                continue;
            }
            if is_side_chat_session(store, sid) {
                continue;
            }
            let Ok((session, project, updated_at)) = verify_visible_session(store, sid) else {
                continue;
            };
            items.push(build_meta(
                host_id, host_name, &session, &project, updated_at, redactor,
            ));
        }
        if unique_total > MAX_SCOPED_SESSION_IDS {
            warnings.push(format!(
                "已授权对话总数超过单次检索上限（{MAX_SCOPED_SESSION_IDS} 个），更早授权记录未完整扫描"
            ));
        }
        items.sort_by(|a, b| {
            b.updated_at
                .total_cmp(&a.updated_at)
                .then_with(|| b.session_id.cmp(&a.session_id))
        });
        if items.len() > AUTHORIZED_SEARCH_SESSION_LIMIT {
            let total_visible = items.len();
            items.truncate(AUTHORIZED_SEARCH_SESSION_LIMIT);
            warnings.push(format!(
                "主机 `{host_name}` 已授权对话共 {total_visible} 个，本次按最近更新时间扫描前 {AUTHORIZED_SEARCH_SESSION_LIMIT} 个，更早对话未完整扫描；可通过 --session <REF> 指定对话检索"
            ));
        }
        items
    } else {
        let scan_limit = (UNSCOPED_SEARCH_SESSION_LIMIT + 1) as i64;
        let rows = store
            .db
            .prepare(
                "WITH catalog AS (
                    SELECT s.id, s.data, p.id AS pid, p.name AS pname, p.path AS ppath,
                        COALESCE((SELECT e.at FROM events e WHERE e.session_id = s.id
                            AND json_extract(e.data,'$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                            ORDER BY e.seq DESC LIMIT 1), json_extract(s.data,'$.created_at')) AS updated_at
                    FROM sessions s
                    JOIN projects p ON p.id = s.project_id
                    WHERE COALESCE(json_extract(s.data,'$.archived'), 0) = 0
                      AND s.id NOT IN (SELECT session_id FROM side_chats)
                      AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)
                )
                SELECT data, pid, pname, ppath, updated_at FROM catalog
                ORDER BY updated_at DESC, id DESC LIMIT ?1",
            )?
            .query_map([scan_limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, f64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() > UNSCOPED_SEARCH_SESSION_LIMIT {
            warnings.push(format!(
                "主机 `{host_name}` 对话数量超过单次检索范围（最近 {UNSCOPED_SEARCH_SESSION_LIMIT} 个），更早对话未完整扫描；可通过 --session <REF> 指定对话检索"
            ));
        }
        let mut items = Vec::new();
        for (data, pid, pname, ppath, updated_at) in
            rows.into_iter().take(UNSCOPED_SEARCH_SESSION_LIMIT)
        {
            let Ok(session) = serde_json::from_str::<Session>(&data) else {
                continue;
            };
            let project = Project {
                id: pid,
                name: pname,
                path: ppath,
            };
            items.push(build_meta(
                host_id, host_name, &session, &project, updated_at, redactor,
            ));
        }
        items
    };

    let mut hits = Vec::new();
    for meta in candidates {
        if hits.len() >= probe_cap {
            break;
        }
        if session_id.is_none() && meta.title.to_lowercase().contains(&needle) {
            hits.push(SessionSearchHit {
                snippet: meta.title.clone(),
                meta: meta.clone(),
                turn_index: None,
                match_kind: "title".into(),
                cached_fallback: false,
            });
            if hits.len() >= probe_cap {
                break;
            }
        }
        let Ok(bounds) = session_turn_boundaries(store, &meta.session_id) else {
            continue;
        };
        let mut child_reports = HashMap::new();
        let mut session_events_scanned = 0usize;
        let mut session_truncated = bounds.base_turn > 0;
        for turn_idx in (bounds.base_turn..bounds.total_turns).rev() {
            if session_events_scanned >= SEARCH_SESSION_EVENT_BUDGET {
                session_truncated = true;
                break;
            }
            let rel = turn_idx - bounds.base_turn;
            let seq_start = bounds.seqs[rel];
            let seq_end = bounds.seqs.get(rel + 1).copied();
            let Ok(Some(parsed)) = parse_single_turn(
                store,
                &meta.session_id,
                redactor,
                (seq_start, seq_end),
                SEARCH_REPLY_CHARS,
                &mut child_reports,
            ) else {
                continue;
            };
            session_events_scanned = session_events_scanned.saturating_add(parsed.events_scanned);
            if parsed.truncated || parsed.payload_clipped {
                session_truncated = true;
            }
            let turn = parsed.turn;
            let turn_no = (turn_idx + 1) as u32;
            if let Some(snippet) = excerpt_around(&turn.user_text, &needle, 220) {
                hits.push(SessionSearchHit {
                    meta: meta.clone(),
                    turn_index: Some(turn_no),
                    match_kind: "user".into(),
                    snippet,
                    cached_fallback: false,
                });
            } else if let Some(snippet) = excerpt_around(&turn.assistant_text, &needle, 220) {
                hits.push(SessionSearchHit {
                    meta: meta.clone(),
                    turn_index: Some(turn_no),
                    match_kind: "assistant".into(),
                    snippet,
                    cached_fallback: false,
                });
            } else if let Some(file) = turn
                .changed_files
                .iter()
                .find(|f| f.path.to_lowercase().contains(&needle))
            {
                hits.push(SessionSearchHit {
                    meta: meta.clone(),
                    turn_index: Some(turn_no),
                    match_kind: "change".into(),
                    snippet: format!("{} ({})", file.path, file.status),
                    cached_fallback: false,
                });
            } else if let Some(tool) = turn.tools.iter().find(|t| {
                t.name.to_lowercase().contains(&needle)
                    || t.input_summary.to_lowercase().contains(&needle)
                    || t.output_summary
                        .as_deref()
                        .is_some_and(|o| o.to_lowercase().contains(&needle))
            }) {
                hits.push(SessionSearchHit {
                    meta: meta.clone(),
                    turn_index: Some(turn_no),
                    match_kind: "tool".into(),
                    snippet: format!("{} · {}", tool.name, tool.input_summary),
                    cached_fallback: false,
                });
            }
            if hits.len() >= probe_cap {
                break;
            }
        }
        if session_truncated && hits.len() < probe_cap {
            warnings.push(format!(
                "对话「{}」（{}）事件数量超过单次搜索上限，已优先检索最新轮次，较早事件未完整覆盖；可通过 `latte-continue turn` 查看早期轮次",
                meta.title, meta.session_id
            ));
        }
        if hits.len() < probe_cap {
            let subs = enrich_subagents(
                load_subagents(store, &meta.session_id, redactor),
                &child_reports,
            );
            for sub in subs {
                let text = format!(
                    "{} {}",
                    sub.title,
                    sub.summary.as_deref().unwrap_or_default()
                );
                if let Some(snippet) = excerpt_around(&text, &needle, 220) {
                    hits.push(SessionSearchHit {
                        meta: meta.clone(),
                        turn_index: None,
                        match_kind: "subagent".into(),
                        snippet,
                        cached_fallback: false,
                    });
                    if hits.len() >= probe_cap {
                        break;
                    }
                }
            }
        }
    }
    if hits.len() > cap {
        hits.truncate(cap);
        warnings.push(format!(
            "搜索命中已达单次上限（{cap} 条），结果未完整展示；可提高 --limit 或使用 --session <REF> 缩小范围"
        ));
    }
    Ok((hits, warnings))
}

pub fn local_snapshot(
    store: &Store,
    redactor: &Redactor,
    host_id: &str,
    host_name: &str,
    session_id: &str,
) -> Result<CachedSessionSnapshot> {
    let (session, project, updated_at) = verify_visible_session(store, session_id)?;
    let meta = build_meta(host_id, host_name, &session, &project, updated_at, redactor);
    let bounds = session_turn_boundaries(store, session_id)?;
    let total_turns = bounds.total_turns as u32;
    let start = bounds.total_turns.saturating_sub(SNAPSHOT_MAX_TURNS);
    let (parsed, child_reports) = parse_session_turn_range(
        store,
        session_id,
        redactor,
        &bounds,
        start,
        bounds.total_turns,
    )?;
    let subagents = enrich_subagents(load_subagents(store, session_id, redactor), &child_reports);
    let mut turns: Vec<SessionTurnDetail> = parsed
        .into_iter()
        .map(|(turn_idx, turn)| SessionTurnDetail {
            meta: meta.clone(),
            turn_index: (turn_idx + 1) as u32,
            total_turns,
            request_id: turn.request_id,
            at: turn.at,
            user_text: clean_text(redactor, &turn.user_text, 4_000),
            assistant_text: format_reply_with_truncation(
                redactor,
                &turn.assistant_text,
                8_000,
                turn.events_truncated,
            ),
            tools: turn.tools,
            changed_files: turn.changed_files,
            subagents: Vec::new(),
            status: turn.status,
            cached_fallback: false,
            snapshot_at: None,
        })
        .collect();
    let captured_at = now();
    loop {
        let candidate = CachedSessionSnapshot {
            meta: meta.clone(),
            turns: turns.clone(),
            subagents: subagents.clone(),
            captured_at,
        };
        if serde_json::to_vec(&candidate)?.len() <= SNAPSHOT_WIRE_LIMIT || turns.is_empty() {
            return Ok(candidate);
        }
        turns.remove(0);
    }
}

pub fn stage_snapshots(
    store: &Store,
    redactor: &Redactor,
    snapshots: &[CachedSessionSnapshot],
) -> Result<()> {
    if snapshots.len() > 20 {
        bail!("单次最多预置 20 个跨设备对话快照");
    }
    let captured_at = now();
    let tx =
        rusqlite::Transaction::new_unchecked(&store.db, rusqlite::TransactionBehavior::Immediate)?;
    for raw in snapshots {
        let host_id = raw.meta.host_id.trim();
        let session_id = raw.meta.session_id.trim();
        if host_id.is_empty()
            || host_id.len() > 128
            || session_id.is_empty()
            || session_id.len() > 128
        {
            bail!("快照主机或会话标识无效");
        }
        let mut sanitized = raw.clone();
        sanitized.captured_at = captured_at;
        sanitized.meta.title = clean_text(redactor, &sanitized.meta.title, 256);
        for turn in &mut sanitized.turns {
            turn.user_text = clean_text(redactor, &turn.user_text, DETAIL_USER_CHARS);
            turn.assistant_text = clean_text(redactor, &turn.assistant_text, DETAIL_REPLY_CHARS);
        }
        let encoded = serde_json::to_string(&sanitized)?;
        if encoded.len() > 512 * 1024 {
            bail!("跨设备对话快照超过 512 KiB 上限");
        }
        tx.execute(
            "INSERT INTO peer_session_snapshots(host_id, session_id, host_name, updated_at, captured_at, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(host_id, session_id) DO UPDATE SET
               host_name = excluded.host_name,
               updated_at = excluded.updated_at,
               captured_at = excluded.captured_at,
               data = excluded.data",
            params![
                host_id,
                session_id,
                sanitized.meta.host_name,
                sanitized.meta.updated_at,
                captured_at,
                encoded
            ],
        )?;
    }
    tx.execute(
        "DELETE FROM peer_session_snapshots
         WHERE rowid NOT IN (
             SELECT rowid FROM peer_session_snapshots
             ORDER BY captured_at DESC LIMIT ?1
         )",
        [SNAPSHOT_RETENTION_LIMIT],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn load_cached_snapshot(
    store: &Store,
    host_selector: Option<&str>,
    session_id: &str,
) -> Result<Option<CachedSessionSnapshot>> {
    if let Some(sel) = host_selector.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = if sel.eq_ignore_ascii_case("local") || sel == "本机" {
            "local"
        } else {
            sel
        };
        let exact: Option<String> = store
            .db
            .query_row(
                "SELECT data FROM peer_session_snapshots WHERE host_id = ?1 AND session_id = ?2",
                params![normalized, session_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(raw) = exact {
            return Ok(Some(serde_json::from_str(&raw)?));
        }
        let by_name: Option<String> = store
            .db
            .query_row(
                "SELECT data FROM peer_session_snapshots
                 WHERE lower(host_name) = lower(?1) AND session_id = ?2
                 ORDER BY captured_at DESC LIMIT 1",
                params![normalized, session_id],
                |row| row.get(0),
            )
            .optional()?;
        return by_name
            .map(|raw| Ok(serde_json::from_str(&raw)?))
            .transpose();
    }
    let rows = store
        .db
        .prepare(
            "SELECT data FROM peer_session_snapshots WHERE session_id = ?1
             ORDER BY captured_at DESC LIMIT 2",
        )?
        .query_map([session_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match rows.as_slice() {
        [single] => Ok(Some(serde_json::from_str(single)?)),
        [] => Ok(None),
        _ => {
            bail!("会话 `{session_id}` 在多个主机缓存中存在，请使用 `<host>/{session_id}` 指定主机")
        }
    }
}

pub fn cached_overview_from_snapshot(
    snapshot: CachedSessionSnapshot,
    turn_offset: Option<u32>,
    turn_limit: Option<u32>,
) -> Result<SessionOverview> {
    let total_turns = snapshot
        .turns
        .last()
        .map_or(snapshot.turns.len() as u32, |t| t.total_turns);
    let limit = turn_limit
        .unwrap_or(OVERVIEW_TURN_DEFAULT)
        .clamp(1, OVERVIEW_TURN_MAX) as usize;
    if let Some(off) = turn_offset.filter(|&o| o > 0) {
        if let Some(first) = snapshot.turns.first() {
            if off < first.turn_index {
                bail!(
                    "离线快照仅缓存最近轮次（第 {}–{total_turns} 轮），未包含请求起始第 {off} 轮",
                    first.turn_index
                );
            }
        } else if total_turns > 0 {
            bail!("离线快照未包含第 {off} 轮记录");
        }
    }
    let filtered: Vec<&SessionTurnDetail> = match turn_offset {
        Some(off) if off > 0 => snapshot
            .turns
            .iter()
            .filter(|t| t.turn_index >= off)
            .take(limit)
            .collect(),
        _ => {
            let skip = snapshot.turns.len().saturating_sub(limit);
            snapshot.turns.iter().skip(skip).collect()
        }
    };
    let turns = filtered
        .into_iter()
        .map(|turn| SessionTurnDigest {
            turn_index: turn.turn_index,
            request_id: turn.request_id.clone(),
            at: turn.at,
            user_text: turn
                .user_text
                .chars()
                .take(OVERVIEW_USER_CHARS)
                .collect::<String>(),
            assistant_text: turn
                .assistant_text
                .chars()
                .take(OVERVIEW_REPLY_CHARS)
                .collect::<String>(),
            tool_count: turn.tools.len() as u32,
            changed_files: turn.changed_files.len() as u32,
            subagent_count: turn.subagents.len() as u32,
            status: turn.status.clone(),
        })
        .collect();
    Ok(SessionOverview {
        meta: snapshot.meta,
        total_turns,
        turns,
        subagents: snapshot.subagents,
        cached_fallback: true,
        snapshot_at: Some(snapshot.captured_at),
    })
}

pub fn cached_turn_from_snapshot(
    snapshot: CachedSessionSnapshot,
    turn_index: u32,
) -> Result<SessionTurnDetail> {
    let subagents = snapshot.subagents;
    let captured_at = snapshot.captured_at;
    let mut turn = snapshot
        .turns
        .into_iter()
        .find(|item| item.turn_index == turn_index)
        .with_context(|| format!("离线快照中未包含第 {turn_index} 轮记录"))?;
    if turn.subagents.is_empty() {
        turn.subagents = subagents;
    }
    turn.cached_fallback = true;
    turn.snapshot_at = Some(captured_at);
    Ok(turn)
}

pub fn list_cached_snapshots(
    store: &Store,
    exclude_host_id: Option<&str>,
    host_selector: Option<&str>,
    query: Option<&str>,
    session_ids: Option<&[String]>,
    limit: usize,
) -> Result<Vec<SessionSummaryItem>> {
    let needle = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let allowed_ids: Option<HashSet<&str>> =
        session_ids.map(|ids| ids.iter().map(String::as_str).collect());
    let rows = store
        .db
        .prepare("SELECT data FROM peer_session_snapshots ORDER BY updated_at DESC LIMIT 256")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for raw in rows {
        let Ok(snap) = serde_json::from_str::<CachedSessionSnapshot>(&raw) else {
            continue;
        };
        if exclude_host_id.is_some_and(|self_id| snap.meta.host_id == self_id) {
            continue;
        }
        if let Some(ref ids) = allowed_ids
            && !ids.contains(snap.meta.session_id.as_str())
        {
            continue;
        }
        if let Some(sel) = host_selector.map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = if sel.eq_ignore_ascii_case("local") || sel == "本机" {
                "local"
            } else {
                sel
            };
            if snap.meta.host_id != normalized
                && !snap.meta.host_name.eq_ignore_ascii_case(normalized)
            {
                continue;
            }
        }
        if let Some(ref q) = needle {
            let matched = snap.meta.title.to_lowercase().contains(q)
                || snap.meta.project_name.to_lowercase().contains(q)
                || snap.meta.project_path.to_lowercase().contains(q);
            if !matched {
                continue;
            }
        }
        out.push(snap.meta);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub fn search_cached_snapshots(
    store: &Store,
    exclude_host_id: Option<&str>,
    host_selector: Option<&str>,
    session_id: Option<&str>,
    session_ids: Option<&[String]>,
    query: &str,
    limit: usize,
) -> Result<Vec<SessionSearchHit>> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let allowed_ids: Option<HashSet<&str>> =
        session_ids.map(|ids| ids.iter().map(String::as_str).collect());
    let rows = store
        .db
        .prepare("SELECT data FROM peer_session_snapshots ORDER BY updated_at DESC LIMIT 256")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut hits = Vec::new();
    for raw in rows {
        if hits.len() >= limit {
            break;
        }
        let Ok(snap) = serde_json::from_str::<CachedSessionSnapshot>(&raw) else {
            continue;
        };
        if exclude_host_id.is_some_and(|self_id| snap.meta.host_id == self_id) {
            continue;
        }
        if let Some(sid) = session_id
            && snap.meta.session_id != sid
        {
            continue;
        }
        if let Some(ref ids) = allowed_ids
            && !ids.contains(snap.meta.session_id.as_str())
        {
            continue;
        }
        if let Some(sel) = host_selector.map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = if sel.eq_ignore_ascii_case("local") || sel == "本机" {
                "local"
            } else {
                sel
            };
            if snap.meta.host_id != normalized
                && !snap.meta.host_name.eq_ignore_ascii_case(normalized)
            {
                continue;
            }
        }
        if session_id.is_none() && snap.meta.title.to_lowercase().contains(&needle) {
            hits.push(SessionSearchHit {
                snippet: snap.meta.title.clone(),
                meta: snap.meta.clone(),
                turn_index: None,
                match_kind: "title".into(),
                cached_fallback: true,
            });
            if hits.len() >= limit {
                break;
            }
        }
        for turn in &snap.turns {
            if let Some(snippet) = excerpt_around(&turn.user_text, &needle, 220) {
                hits.push(SessionSearchHit {
                    meta: snap.meta.clone(),
                    turn_index: Some(turn.turn_index),
                    match_kind: "user".into(),
                    snippet,
                    cached_fallback: true,
                });
            } else if let Some(snippet) = excerpt_around(&turn.assistant_text, &needle, 220) {
                hits.push(SessionSearchHit {
                    meta: snap.meta.clone(),
                    turn_index: Some(turn.turn_index),
                    match_kind: "assistant".into(),
                    snippet,
                    cached_fallback: true,
                });
            }
            if hits.len() >= limit {
                break;
            }
        }
    }
    Ok(hits)
}

pub fn cached_peer_hosts(store: &Store, self_host_id: &str) -> Result<Vec<PeerHostInfo>> {
    let rows = store
        .db
        .prepare("SELECT DISTINCT host_id, host_name FROM peer_session_snapshots")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut by_id: BTreeMap<String, String> = BTreeMap::new();
    for (id, name) in rows {
        if id != self_host_id {
            by_id.entry(id).or_insert(name);
        }
    }
    Ok(by_id
        .into_iter()
        .map(|(host_id, host_name)| PeerHostInfo {
            host_id,
            host_name,
            connected: false,
            is_self: false,
        })
        .collect())
}

/// Parse `<session_id>`, `<host>/<session_id>`, or `session://<host>/<session_id>[?...]`.
pub fn parse_session_ref(raw: &str) -> Result<(Option<String>, String)> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("session://").unwrap_or(trimmed);
    let without_query = stripped.split('?').next().unwrap_or(stripped);
    if let Some((host, session)) = without_query.split_once('/') {
        let host = host.trim();
        let session = session.trim();
        if host.is_empty() || session.is_empty() || session.contains('/') {
            bail!("对话引用格式无效：`{trimmed}`（应为 `<host>/<session_id>` 或 `<session_id>`）");
        }
        return Ok((Some(host.to_owned()), session.to_owned()));
    }
    if without_query.is_empty() {
        bail!("对话 ID 不能为空");
    }
    Ok((None, without_query.to_owned()))
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(val) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            raw.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            raw.push(b' ');
        } else {
            raw.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn extract_manifest_session_refs(text: &str) -> Vec<(Option<String>, String)> {
    let mut found = Vec::new();
    for marker in REF_MARKERS {
        let Some(idx) = text.rfind(marker) else {
            continue;
        };
        let tail = &text[idx + marker.len()..];
        let Ok(Value::Array(items)) = serde_json::from_str::<Value>(tail) else {
            continue;
        };
        for item in items.iter().take(40) {
            if let Some(path) = item.get("path").and_then(Value::as_str)
                && path.starts_with("session://")
                && let Ok((host_opt, sid)) = parse_session_ref(path)
            {
                if let Some((_, query)) = path.split_once('?') {
                    for pair in query.split('&') {
                        if let Some(h_val) = pair.strip_prefix("h=") {
                            let decoded = percent_decode_component(h_val);
                            let trimmed = decoded.trim();
                            if !trimmed.is_empty() {
                                found.push((Some(trimmed.to_owned()), sid.clone()));
                            }
                        }
                    }
                }
                found.push((host_opt, sid));
                continue;
            }
            if item.get("type").and_then(Value::as_str) == Some("session") {
                let sid = item
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(sid) = sid {
                    if let Some(hid) = item
                        .get("host_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        found.push((Some(hid.to_owned()), sid.to_owned()));
                    }
                    if let Some(hname) = item
                        .get("host_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        found.push((Some(hname.to_owned()), sid.to_owned()));
                    }
                }
            }
        }
        break;
    }
    found
}

fn sync_session_at_grants(store: &Store, caller_session_id: &str) -> Result<()> {
    let mut last_seq: i64 = store
        .db
        .query_row(
            "SELECT last_seq FROM peer_session_grant_cursors WHERE session_id = ?1",
            [caller_session_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);

    let mut inter_turn_ids: Option<HashSet<String>> = None;

    loop {
        let page = store
            .db
            .prepare(
                "SELECT seq, CASE WHEN length(data) <= ?3 THEN data ELSE NULL END
                 FROM events
                 WHERE session_id = ?1
                   AND seq > ?2
                   AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
                 ORDER BY seq ASC
                 LIMIT ?4",
            )?
            .query_map(
                params![
                    caller_session_id,
                    last_seq,
                    GRANT_EVENT_ROW_CAP,
                    GRANT_SCAN_PAGE
                ],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if page.is_empty() {
            break;
        }

        let skip_ids = match &inter_turn_ids {
            Some(ids) => ids,
            None => {
                let loaded = store
                    .db
                    .prepare("SELECT request_id FROM inter_session_turns WHERE session_id = ?1")?
                    .query_map([caller_session_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?;
                inter_turn_ids.insert(loaded)
            }
        };

        let ts = now();
        let page_len = page.len();
        for (seq, raw_opt) in page {
            last_seq = seq;
            let Some(raw) = raw_opt else {
                continue;
            };
            let Ok(ev) = serde_json::from_str::<EventKind>(&raw) else {
                continue;
            };
            let (text, req_id) = match ev {
                EventKind::User { text, request_id }
                | EventKind::QueuedMessageSent { text, request_id } => (text, request_id),
                _ => continue,
            };
            if skip_ids.contains(&req_id) {
                continue;
            }
            for (host_opt, target_sid) in extract_manifest_session_refs(&text) {
                let target_sid = target_sid.trim();
                if target_sid.is_empty() {
                    continue;
                }
                let peer_host = host_opt.as_deref().map(str::trim).unwrap_or("");
                store.db.execute(
                    "INSERT INTO peer_session_grants(local_session_id, peer_host_id, peer_session_id, updated_at, confirmed, provisional_count)
                     VALUES (?1, ?2, ?3, ?4, 1, 0)
                     ON CONFLICT(local_session_id, peer_host_id, peer_session_id)
                     DO UPDATE SET updated_at = excluded.updated_at, confirmed = 1",
                    params![caller_session_id, peer_host, target_sid, ts],
                )?;
            }
        }

        store.db.execute(
            "INSERT INTO peer_session_grant_cursors(session_id, last_seq)
             VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET last_seq = excluded.last_seq",
            params![caller_session_id, last_seq],
        )?;

        if page_len < GRANT_SCAN_PAGE as usize {
            break;
        }
    }
    Ok(())
}

/// Collect all `(host_selector, session_id)` grants authorized for `caller_session_id`:
/// 1. `caller_session_id` itself on `self_id`,
/// 2. Explicit `@` session references in human-authored `User` / `QueuedMessageSent` events
///    (indexed incrementally across full session history via `peer_session_grant_cursors`),
/// 3. Inbound 1-hop return grants recorded when another authorized session interacted with `caller_session_id`.
pub fn authorized_grants(
    store: &Store,
    self_id: &str,
    self_name: &str,
    caller_session_id: &str,
) -> Result<Vec<(Option<String>, String)>> {
    sync_session_at_grants(store, caller_session_id)?;

    let mut grants = vec![
        (Some(self_id.to_owned()), caller_session_id.to_owned()),
        (None, caller_session_id.to_owned()),
    ];
    if !self_name.trim().is_empty() {
        grants.push((Some(self_name.to_owned()), caller_session_id.to_owned()));
    }

    let persisted = store
        .db
        .prepare(
            "SELECT peer_host_id, peer_session_id FROM peer_session_grants
             WHERE local_session_id = ?1
               AND (confirmed != 0 OR provisional_count > 0)
             ORDER BY updated_at DESC",
        )?
        .query_map([caller_session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (peer_host, peer_sid) in persisted {
        let host_opt = if peer_host.trim().is_empty() {
            None
        } else {
            Some(peer_host)
        };
        grants.push((host_opt, peer_sid));
    }

    // Expand host_id <-> host_name aliases known in staged snapshots so UUID vs display-name refs match.
    let snap_hosts = store
        .db
        .prepare("SELECT host_id, host_name, session_id FROM peer_session_snapshots LIMIT 256")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut extras = Vec::new();
    for (hid, hname, sid) in snap_hosts {
        if grants.iter().any(|(gh, gs)| {
            gs == &sid
                && gh
                    .as_deref()
                    .is_some_and(|h| h == hid || h.eq_ignore_ascii_case(&hname))
        }) {
            extras.push((Some(hid), sid.clone()));
            if !hname.trim().is_empty() {
                extras.push((Some(hname), sid));
            }
        }
    }
    grants.extend(extras);
    Ok(grants)
}

fn grant_matches(
    grants: &[(Option<String>, String)],
    self_id: &str,
    self_name: &str,
    target_host: Option<&str>,
    target_session_id: &str,
) -> bool {
    let target_is_self = target_host
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|sel| is_self_selector(sel, self_id, self_name));
    grants.iter().any(|(gh, gs)| {
        if gs != target_session_id {
            return false;
        }
        match (gh.as_deref(), target_host.map(str::trim)) {
            (None, _) if target_is_self => true,
            (Some(h), _) if target_is_self && is_self_selector(h, self_id, self_name) => true,
            (Some(h), Some(th)) if h.eq_ignore_ascii_case(th) => true,
            _ => false,
        }
    })
}

pub fn require_session_grant(
    database: &Database,
    peer_hub: &PeerHub,
    caller_session_id: Option<&str>,
    target_host: Option<&str>,
    target_session_id: &str,
) -> Result<()> {
    let Some(caller_id) = caller_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let (self_id, self_name) = peer_hub.self_identity();
    let allowed = db(database, |store| {
        let grants = authorized_grants(store, &self_id, &self_name, caller_id)?;
        Ok(grant_matches(
            &grants,
            &self_id,
            &self_name,
            target_host,
            target_session_id,
        ))
    })?;
    if !allowed {
        let display = match target_host {
            Some(h) if !h.is_empty() => format!("{h}/{target_session_id}"),
            _ => target_session_id.to_owned(),
        };
        bail!(
            "未获授权：当前对话尚未由用户通过 @ 显式引用目标对话 `{display}`，无法读取或交互。请先由用户在消息中 @ 引用该对话。"
        );
    }
    Ok(())
}

pub fn caller_provenance(
    store: &Store,
    redactor: &Redactor,
    self_id: &str,
    self_name: &str,
    caller_session_id: &str,
) -> Result<PeerSessionCaller> {
    let session = store.session(caller_session_id)?;
    let latest_req_id: Option<String> = store
        .db
        .query_row(
            "SELECT json_extract(data, '$.request_id') FROM events
             WHERE session_id = ?1
               AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
             ORDER BY seq DESC LIMIT 1",
            [caller_session_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let hop = if let Some(req_id) = latest_req_id {
        store
            .db
            .query_row(
                "SELECT hop FROM inter_session_turns WHERE request_id = ?1",
                [req_id],
                |row| row.get::<_, u32>(0),
            )
            .optional()?
            .unwrap_or(0)
    } else {
        0
    };
    Ok(PeerSessionCaller {
        host_id: self_id.to_owned(),
        host_name: self_name.to_owned(),
        session_id: caller_session_id.to_owned(),
        title: clean_text(redactor, &session.title, 128),
        hop,
    })
}

fn inbound_grant_hosts(caller: &PeerSessionCaller) -> Vec<&str> {
    let host_id = caller.host_id.trim();
    let session_id = caller.session_id.trim();
    if host_id.is_empty() || session_id.is_empty() {
        return Vec::new();
    }
    let mut hosts = vec![host_id];
    let host_name = caller.host_name.trim();
    if !host_name.is_empty() && !host_name.eq_ignore_ascii_case(host_id) {
        hosts.push(host_name);
    }
    hosts
}

pub fn record_inbound_grant(
    store: &Store,
    local_session_id: &str,
    caller: &PeerSessionCaller,
) -> Result<()> {
    let ts = now();
    let session_id = caller.session_id.trim();
    for peer_host in inbound_grant_hosts(caller) {
        store.db.execute(
            "INSERT INTO peer_session_grants(local_session_id, peer_host_id, peer_session_id, updated_at, confirmed, provisional_count)
             VALUES (?1, ?2, ?3, ?4, 1, 0)
             ON CONFLICT(local_session_id, peer_host_id, peer_session_id)
             DO UPDATE SET updated_at = excluded.updated_at, confirmed = 1",
            params![local_session_id, peer_host, session_id, ts],
        )?;
    }
    Ok(())
}

pub fn record_provisional_inbound_grant(
    store: &Store,
    local_session_id: &str,
    caller: &PeerSessionCaller,
) -> Result<()> {
    let ts = now();
    let session_id = caller.session_id.trim();
    for peer_host in inbound_grant_hosts(caller) {
        store.db.execute(
            "INSERT INTO peer_session_grants(local_session_id, peer_host_id, peer_session_id, updated_at, confirmed, provisional_count)
             VALUES (?1, ?2, ?3, ?4, 0, 1)
             ON CONFLICT(local_session_id, peer_host_id, peer_session_id)
             DO UPDATE SET updated_at = excluded.updated_at, provisional_count = peer_session_grants.provisional_count + 1",
            params![local_session_id, peer_host, session_id, ts],
        )?;
    }
    Ok(())
}

pub fn confirm_provisional_inbound_grant(
    store: &Store,
    local_session_id: &str,
    caller: &PeerSessionCaller,
) -> Result<()> {
    let ts = now();
    let session_id = caller.session_id.trim();
    for peer_host in inbound_grant_hosts(caller) {
        store.db.execute(
            "INSERT INTO peer_session_grants(local_session_id, peer_host_id, peer_session_id, updated_at, confirmed, provisional_count)
             VALUES (?1, ?2, ?3, ?4, 1, 0)
             ON CONFLICT(local_session_id, peer_host_id, peer_session_id)
             DO UPDATE SET updated_at = excluded.updated_at, confirmed = 1, provisional_count = MAX(peer_session_grants.provisional_count - 1, 0)",
            params![local_session_id, peer_host, session_id, ts],
        )?;
    }
    Ok(())
}

pub fn rollback_provisional_inbound_grant(
    store: &Store,
    local_session_id: &str,
    caller: &PeerSessionCaller,
) -> Result<()> {
    let session_id = caller.session_id.trim();
    for peer_host in inbound_grant_hosts(caller) {
        store.db.execute(
            "UPDATE peer_session_grants
             SET provisional_count = MAX(provisional_count - 1, 0)
             WHERE local_session_id = ?1 AND peer_host_id = ?2 AND peer_session_id = ?3",
            params![local_session_id, peer_host, session_id],
        )?;
        store.db.execute(
            "DELETE FROM peer_session_grants
             WHERE local_session_id = ?1
               AND peer_host_id = ?2
               AND peer_session_id = ?3
               AND confirmed = 0
               AND provisional_count <= 0",
            params![local_session_id, peer_host, session_id],
        )?;
    }
    Ok(())
}

pub fn record_inter_session_turn(
    store: &Store,
    session_id: &str,
    request_id: &str,
    caller: &PeerSessionCaller,
    hop: u32,
) -> Result<()> {
    store.db.execute(
        "INSERT OR REPLACE INTO inter_session_turns(request_id, session_id, from_host_id, from_session_id, from_title, hop, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            request_id,
            session_id,
            caller.host_id,
            caller.session_id,
            caller.title,
            hop,
            now(),
        ],
    )?;
    Ok(())
}

pub fn format_inter_session_prompt(caller: &PeerSessionCaller, message: &str) -> String {
    let clean_title = if caller.title.trim().is_empty() {
        "未命名对话"
    } else {
        caller.title.trim()
    };
    let cli_cmd = format!(
        "latte-continue show {}/{}",
        caller.host_id, caller.session_id
    );
    let uri = format!(
        "session://{}/{}?h={}&cli={}",
        caller.host_id,
        caller.session_id,
        percent_encode_component(&caller.host_name),
        percent_encode_component(&cli_cmd),
    );
    // "来自 " is 3 UTF-16 code units, placing the inline @session chip right after "来自 ".
    let body = format!("来自  的协作消息：\n\n{}", message.trim());
    let manifest = serde_json::json!([
        {
            "path": uri,
            "type": "file",
            "name": clean_title,
            "offset": 3
        }
    ]);
    format!("{body}{}{manifest}", REF_MARKERS[0])
}

fn read_turn_assistant_text(
    store: &Store,
    session_id: &str,
    seq_start: i64,
    seq_end_exclusive: Option<i64>,
) -> Result<String> {
    let upper = seq_end_exclusive.unwrap_or(i64::MAX);
    let text_rows = store
        .db
        .prepare(
            "SELECT CASE WHEN length(data) <= ?4 THEN data ELSE NULL END, length(data)
             FROM events
             WHERE session_id = ?1
               AND seq >= ?2
               AND seq < ?3
               AND json_extract(data, '$.kind') = 'text'
               AND length(COALESCE(json_extract(data, '$.text'), '')) > 0
             ORDER BY seq ASC
             LIMIT ?5",
        )?
        .query_map(
            params![
                session_id,
                seq_start,
                upper,
                EVENT_ROW_CAP,
                LIVE_STATUS_TEXT_EVENT_CAP
            ],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = String::new();
    for (raw_opt, byte_len) in text_rows {
        match raw_opt {
            Some(raw) => {
                if let Ok(EventKind::Text { text }) = serde_json::from_str::<EventKind>(&raw) {
                    out.push_str(&text);
                    if out.len() >= 16_384 {
                        break;
                    }
                }
            }
            None if out.is_empty() => {
                out = format!("[包含超大事件记录（{byte_len} 字节），已省略原始负载]");
            }
            None => {}
        }
    }
    Ok(out)
}

pub fn local_live_status(
    store: &Store,
    runs: &Runs,
    redactor: &Redactor,
    host_id: &str,
    host_name: &str,
    session_id: &str,
) -> Result<SessionLiveStatus> {
    let (session, project, updated_at) = verify_visible_session(store, session_id)?;
    let meta = build_meta(host_id, host_name, &session, &project, updated_at, redactor);
    let (agent_session_open, agent_session_busy) = {
        let map = runs.lock().map_err(|_| anyhow::anyhow!("执行状态锁异常"))?;
        let run = map.get(session_id).filter(|run| !run.control.is_closed());
        let open = run.is_some_and(|run| run.session_open.load(Ordering::SeqCst));
        let busy = run.is_some_and(|run| !run.safe_to_close.load(Ordering::SeqCst))
            || session.status.active();
        (open, busy)
    };
    let queued_messages = store.queued(session_id)?.len() as u32;
    let (queue_paused, queue_pause_reason) = store.queue_state(session_id)?;

    let active_subagents: u32 = store
        .db
        .query_row(
            "SELECT COUNT(*) FROM subagents WHERE session_id = ?1 AND active != 0",
            [session_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let active_background_tasks: u32 = store
        .db
        .query_row(
            "SELECT COUNT(*) FROM background_tasks WHERE session_id = ?1 AND active != 0",
            [session_id],
            |row| row.get(0),
        )
        .unwrap_or(0);

    let (total_turns, last_turn_seq, last_user_seq): (u32, i64, i64) = store.db.query_row(
        "SELECT
            COUNT(*),
            COALESCE(MAX(seq), 0),
            COALESCE(MAX(CASE WHEN json_extract(data, '$.kind') = 'user' THEN seq END), 0)
         FROM events
         WHERE session_id = ?1
           AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')",
        [session_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?.max(0) as u32,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    )?;

    // `QueuedMessageSent` records a mid-turn native stdin/steer handoff and does not
    // end the active execution or resolve open approvals/questions. Anchor active-turn
    // control state at the latest `User` turn or terminal `State` boundary instead.
    let last_terminal_state_seq: i64 = store.db.query_row(
        "SELECT COALESCE((
            SELECT seq FROM events
            WHERE session_id = ?1
              AND seq >= ?2
              AND json_extract(data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
              AND json_extract(data,'$.kind') = 'state'
              AND json_extract(data,'$.status') NOT IN ('running', 'waiting')
            ORDER BY seq DESC
            LIMIT 1
        ), 0)",
        params![session_id, last_user_seq],
        |row| row.get(0),
    )?;
    let active_epoch_seq = last_user_seq.max(last_terminal_state_seq);

    let turn_text_floor = if session.status.active() {
        last_turn_seq.max(active_epoch_seq)
    } else {
        last_turn_seq
    };
    let fallback_text_floor = if session.status.active() {
        active_epoch_seq
    } else {
        last_user_seq
    };
    let mut last_assistant = read_turn_assistant_text(store, session_id, turn_text_floor, None)?;
    if last_assistant.trim().is_empty() && turn_text_floor > fallback_text_floor {
        let recent_starts = store
            .db
            .prepare(
                "SELECT seq
                 FROM events
                 WHERE session_id = ?1
                   AND seq >= ?2
                   AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
                 ORDER BY seq DESC
                 LIMIT 17",
            )?
            .query_map(params![session_id, fallback_text_floor], |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut upper = turn_text_floor;
        for &start_seq in recent_starts.iter().skip(1) {
            let candidate = read_turn_assistant_text(store, session_id, start_seq, Some(upper))?;
            if !candidate.trim().is_empty() {
                last_assistant = candidate;
                break;
            }
            upper = start_seq;
        }
        if last_assistant.trim().is_empty() && upper > fallback_text_floor {
            last_assistant =
                read_turn_assistant_text(store, session_id, fallback_text_floor, Some(upper))?;
        }
    }

    let latest_phase: Option<ExecutionPhase> = store
        .db
        .query_row(
            "SELECT CASE WHEN length(data) <= ?3 THEN data ELSE NULL END
             FROM events
             WHERE session_id = ?1
               AND seq >= ?2
               AND json_extract(data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
               AND json_extract(data,'$.kind') = 'progress'
             ORDER BY seq DESC
             LIMIT 1",
            params![session_id, active_epoch_seq, EVENT_ROW_CAP],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|raw| match serde_json::from_str::<EventKind>(&raw) {
            Ok(EventKind::Progress { phase }) => Some(phase),
            _ => None,
        });

    let status_message_floor = if session.status.active() {
        active_epoch_seq
    } else {
        last_user_seq
    };
    let status_message: Option<String> = store
        .db
        .query_row(
            "SELECT substr(COALESCE(json_extract(data, '$.message'), ''), 1, 2048)
             FROM events
             WHERE session_id = ?1
               AND seq >= ?2
               AND json_extract(data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
               AND json_extract(data,'$.kind') = 'state'
             ORDER BY seq DESC
             LIMIT 1",
            params![session_id, status_message_floor],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .filter(|m| !m.trim().is_empty());

    let (raw_pending_approval, raw_pending_question): (bool, bool) = if session.status.active()
        || agent_session_busy
    {
        store.db.query_row(
            "SELECT
                EXISTS(
                    SELECT 1 FROM events a
                    WHERE a.session_id = ?1
                      AND a.seq >= ?2
                      AND json_extract(a.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                      AND json_extract(a.data,'$.kind') = 'approval'
                      AND NOT EXISTS (
                          SELECT 1 FROM events e
                          WHERE e.session_id = a.session_id
                            AND e.seq > a.seq
                            AND json_extract(e.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                            AND json_extract(e.data,'$.kind') = 'state'
                            AND json_extract(e.data,'$.status') NOT IN ('running', 'waiting')
                      )
                      AND NOT EXISTS (
                          SELECT 1 FROM events r
                          WHERE r.session_id = a.session_id
                            AND r.seq > a.seq
                            AND json_extract(r.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                            AND json_extract(r.data,'$.kind') = 'approval_resolved'
                            AND json_extract(r.data,'$.request_id') = json_extract(a.data,'$.request_id')
                      )
                ),
                EXISTS(
                    SELECT 1 FROM events q
                    WHERE q.session_id = ?1
                      AND q.seq >= ?2
                      AND json_extract(q.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                      AND json_extract(q.data,'$.kind') = 'question'
                      AND NOT EXISTS (
                          SELECT 1 FROM events e
                          WHERE e.session_id = q.session_id
                            AND e.seq > q.seq
                            AND json_extract(e.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                            AND json_extract(e.data,'$.kind') = 'state'
                            AND json_extract(e.data,'$.status') NOT IN ('running', 'waiting')
                      )
                      AND NOT EXISTS (
                          SELECT 1 FROM events r
                          WHERE r.session_id = q.session_id
                            AND r.seq > q.seq
                            AND json_extract(r.data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
                            AND json_extract(r.data,'$.kind') = 'question_resolved'
                            AND json_extract(r.data,'$.request_id') = json_extract(q.data,'$.request_id')
                      )
                )",
            params![session_id, active_epoch_seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    } else {
        (false, false)
    };

    let last_assistant_text = {
        let trimmed = last_assistant.trim();
        (!trimmed.is_empty()).then(|| clean_text(redactor, trimmed, 1_200))
    };

    Ok(SessionLiveStatus {
        meta,
        agent_session_open,
        agent_session_busy,
        phase: session.status.active().then_some(latest_phase).flatten(),
        queued_messages,
        queue_paused,
        queue_pause_reason: queue_pause_reason.map(|r| clean_text(redactor, &r, 256)),
        pending_approval: raw_pending_approval,
        pending_question: raw_pending_question,
        active_subagents,
        active_background_tasks,
        total_turns,
        last_assistant_text,
        status_message: status_message.map(|m| clean_text(redactor, &m, 512)),
    })
}

#[cfg(test)]
pub fn deliver_local_notice(
    store: &Store,
    redactor: &Redactor,
    self_id: &str,
    session_id: &str,
    caller: &PeerSessionCaller,
    text: &str,
    downgraded: bool,
) -> Result<SessionSendOutcome> {
    deliver_local_notice_idempotent(
        store,
        redactor,
        self_id,
        session_id,
        caller,
        text,
        (downgraded, None),
    )
}

pub fn deliver_local_notice_idempotent(
    store: &Store,
    redactor: &Redactor,
    self_id: &str,
    session_id: &str,
    caller: &PeerSessionCaller,
    text: &str,
    (downgraded, notice_id): (bool, Option<&str>),
) -> Result<SessionSendOutcome> {
    const NOTICE_DEDUP_TTL_MS: f64 = 7.0 * 86_400_000.0;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("事件通知内容不能为空");
    }
    if trimmed.len() > 16 * 1024 {
        bail!("事件通知内容过长（上限 16 KiB）");
    }
    let clean_nid = match notice_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if s.len() > 256 => bail!("通知幂等标识过长（上限 256 字节）"),
        other => other,
    };
    let clean_caller_title = if caller.title.trim().is_empty() {
        "未命名对话"
    } else {
        caller.title.trim()
    };
    let clean_body = clean_text(redactor, trimmed, 4_000);
    let notice_text = if downgraded {
        format!(
            "[自动交互已达 {MAX_AUTO_HOPS} 跳上限，转为通知] 来自对话「{clean_caller_title}」（{}）：{clean_body}",
            caller.host_name
        )
    } else {
        format!(
            "来自对话「{clean_caller_title}」（{}）的通知：{clean_body}",
            caller.host_name
        )
    };
    let serialized_event = serde_json::to_string(&EventKind::Notice { text: notice_text })?;

    let owns_tx = store.db.is_autocommit();
    if owns_tx {
        store.db.execute_batch("BEGIN IMMEDIATE")?;
    } else {
        store.db.execute_batch("SAVEPOINT peer_notice_delivery")?;
    }
    let write_res: Result<Session> = (|| {
        let (session, _, _) = verify_visible_session(store, session_id)?;
        if session.archived {
            bail!("目标对话已归档，无法发送事件或消息");
        }
        let now_ts = now();
        let cutoff = now_ts - NOTICE_DEDUP_TTL_MS;
        if store
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM peer_session_notices WHERE created_at < ?1)",
                [cutoff],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
        {
            store.db.execute(
                "DELETE FROM peer_session_notices WHERE created_at < ?1",
                [cutoff],
            )?;
        }
        let already_delivered = if let Some(nid) = clean_nid {
            let existing_session: Option<String> = store
                .db
                .query_row(
                    "SELECT session_id FROM peer_session_notices WHERE notice_id = ?1",
                    [nid],
                    |r| r.get(0),
                )
                .optional()?;
            match existing_session {
                Some(prev_sid) if prev_sid == session_id => true,
                Some(_) => bail!("通知幂等标识与目标对话不匹配"),
                None => false,
            }
        } else {
            false
        };
        record_inbound_grant(store, session_id, caller)?;
        if !already_delivered {
            if let Some(nid) = clean_nid {
                store.db.execute(
                    "INSERT INTO peer_session_notices(notice_id, session_id, created_at) VALUES (?1, ?2, ?3)",
                    params![nid, session_id, now_ts],
                )?;
            }
            store.db.execute(
                "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
                params![session_id, now_ts, &serialized_event],
            )?;
            let mut updated = session.clone();
            updated.unread = true;
            store.save(&updated)?;
        }
        Ok(session)
    })();
    let session = match write_res {
        Ok(session) => {
            if owns_tx {
                if let Err(err) = store.db.execute_batch("COMMIT") {
                    let _ = store.db.execute_batch("ROLLBACK");
                    return Err(err.into());
                }
            } else if let Err(err) = store
                .db
                .execute_batch("RELEASE SAVEPOINT peer_notice_delivery")
            {
                let _ = store.db.execute_batch(
                    "ROLLBACK TO SAVEPOINT peer_notice_delivery; RELEASE SAVEPOINT peer_notice_delivery",
                );
                return Err(err.into());
            }
            session
        }
        Err(err) => {
            if owns_tx {
                let _ = store.db.execute_batch("ROLLBACK");
            } else {
                let _ = store.db.execute_batch(
                    "ROLLBACK TO SAVEPOINT peer_notice_delivery; RELEASE SAVEPOINT peer_notice_delivery",
                );
            }
            return Err(err);
        }
    };
    Ok(SessionSendOutcome {
        target_host_id: self_id.to_owned(),
        target_session_id: session.id,
        target_title: clean_text(redactor, &session.title, 128),
        request_id: None,
        delivery: if downgraded {
            PeerDeliveryKind::DowngradedToNotice
        } else {
            PeerDeliveryKind::Notice
        },
        hop: caller.hop,
        message: if downgraded {
            format!("已达自动唤醒上限（{MAX_AUTO_HOPS} 跳），消息已降级为通知投递并标记未读")
        } else {
            "通知事件已写入目标对话并标记未读".into()
        },
    })
}

fn format_paused_queue_line(live: &SessionLiveStatus) -> Option<String> {
    if !live.queue_paused || live.queued_messages == 0 {
        return None;
    }
    Some(
        if let Some(reason) = live.queue_pause_reason.as_deref().filter(|s| !s.is_empty()) {
            format!(
                "队列状态：已暂停（剩余 {} 条待发消息：{reason}）",
                live.queued_messages
            )
        } else {
            format!(
                "队列状态：已暂停（剩余 {} 条待发消息）",
                live.queued_messages
            )
        },
    )
}

fn format_watch_details(
    status_message: Option<&str>,
    queue_line: Option<String>,
    last_assistant_text: Option<&str>,
) -> Option<String> {
    let status_line = status_message
        .filter(|s| !s.is_empty())
        .map(|err| format!("状态说明：{err}"));
    let reply = last_assistant_text.filter(|s| !s.is_empty());
    if status_line.is_none() && queue_line.is_none() {
        return reply.map(str::to_owned);
    }
    let mut parts = Vec::new();
    if let Some(line) = status_line {
        parts.push(line);
    }
    if let Some(line) = queue_line {
        parts.push(line);
    }
    if let Some(reply) = reply {
        parts.push(format!("最新回复摘要：\n{reply}"));
    }
    Some(parts.join("\n"))
}

fn format_settled_watch_summary(live: &SessionLiveStatus) -> Option<String> {
    format_watch_details(
        live.status_message.as_deref(),
        format_paused_queue_line(live),
        live.last_assistant_text.as_deref(),
    )
}

fn max_session_event_seq(store: &Store, session_id: &str) -> Result<i64> {
    Ok(store.db.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session_id = ?1",
        [session_id],
        |row| row.get(0),
    )?)
}

fn latest_user_event_seq(store: &Store, session_id: &str) -> Result<Option<i64>> {
    Ok(store
        .db
        .query_row(
            "SELECT seq FROM events
             WHERE session_id = ?1
               AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
               AND json_extract(data, '$.kind') = 'user'
             ORDER BY seq DESC
             LIMIT 1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn first_user_event_after(store: &Store, session_id: &str, after_seq: i64) -> Result<Option<i64>> {
    Ok(store
        .db
        .query_row(
            "SELECT seq FROM events
             WHERE session_id = ?1
               AND seq > ?2
               AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
               AND json_extract(data, '$.kind') = 'user'
             ORDER BY seq ASC
             LIMIT 1",
            params![session_id, after_seq],
            |row| row.get(0),
        )
        .optional()?)
}

fn read_bounded_turn_settlement(
    store: &Store,
    redactor: &Redactor,
    session_id: &str,
    turn_user_seq: i64,
    next_user_seq: i64,
) -> Result<(Status, Option<String>, Option<String>)> {
    let terminal_state = store
        .db
        .query_row(
            "SELECT
                 json_extract(data, '$.status'),
                 substr(COALESCE(json_extract(data, '$.message'), ''), 1, 2048)
             FROM events
             WHERE session_id = ?1
               AND seq >= ?2
               AND seq < ?3
               AND json_extract(data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state')
               AND json_extract(data,'$.kind') = 'state'
               AND json_extract(data,'$.status') NOT IN ('running', 'waiting')
             ORDER BY seq DESC
             LIMIT 1",
            params![session_id, turn_user_seq, next_user_seq],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let (turn_status, raw_message) = match terminal_state {
        Some((status_opt, msg)) => {
            let status = status_opt
                .as_deref()
                .and_then(parse_status_str)
                .unwrap_or(Status::Unknown);
            let message = (!msg.trim().is_empty()).then_some(msg);
            (status, message)
        }
        None => (Status::Completed, None),
    };
    let clean_message = raw_message.map(|m| clean_text(redactor, &m, 512));

    let recent_starts = store
        .db
        .prepare(
            "SELECT seq
             FROM events
             WHERE session_id = ?1
               AND seq >= ?2
               AND seq < ?3
               AND json_extract(data, '$.kind') IN ('user', 'queued_message_sent')
             ORDER BY seq DESC
             LIMIT 17",
        )?
        .query_map(params![session_id, turn_user_seq, next_user_seq], |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut reply = String::new();
    let mut upper = next_user_seq;
    for &start_seq in &recent_starts {
        let candidate = read_turn_assistant_text(store, session_id, start_seq, Some(upper))?;
        if !candidate.trim().is_empty() {
            reply = candidate;
            break;
        }
        upper = start_seq;
    }
    if reply.trim().is_empty() && upper > turn_user_seq {
        reply = read_turn_assistant_text(store, session_id, turn_user_seq, Some(upper))?;
    }
    let clean_reply = {
        let trimmed = reply.trim();
        (!trimmed.is_empty()).then(|| clean_text(redactor, trimmed, 1_200))
    };
    Ok((turn_status, clean_message, clean_reply))
}

pub fn register_local_watcher(
    store: &Store,
    runs: &Runs,
    redactor: &Redactor,
    (self_id, self_name): (&str, &str),
    session_id: &str,
    caller: &PeerSessionCaller,
    (requested_mode, note): (PeerWatchMode, Option<&str>),
) -> Result<SessionWatchOutcome> {
    let status = local_live_status(store, runs, redactor, self_id, self_name, session_id)?;
    if status.meta.archived {
        bail!("目标对话已归档，无法订阅完成通知");
    }
    record_inbound_grant(store, session_id, caller)?;
    let effective_mode = if requested_mode == PeerWatchMode::Wake && caller.hop >= MAX_AUTO_HOPS {
        PeerWatchMode::Notice
    } else {
        requested_mode
    };
    let queue_settled = status.queued_messages == 0 || status.queue_paused;
    if !status.meta.status.active()
        && !status.agent_session_busy
        && queue_settled
        && status.total_turns > 0
    {
        let summary = format_settled_watch_summary(&status);
        return Ok(SessionWatchOutcome {
            watcher_id: String::new(),
            target_host_id: self_id.to_owned(),
            target_session_id: session_id.to_owned(),
            target_title: status.meta.title,
            mode: effective_mode,
            already_settled: true,
            settled_status: Some(status.meta.status),
            queued_messages: Some(status.queued_messages),
            queue_paused: Some(status.queue_paused),
            queue_pause_reason: status.queue_pause_reason,
            summary,
        });
    }
    let count: u32 = store
        .db
        .query_row(
            "SELECT COUNT(*) FROM peer_session_watchers WHERE target_session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if count >= 16 {
        bail!("目标对话已有过多活跃完成订阅（上限 16 个）");
    }
    let watcher_id = Uuid::new_v4().to_string();
    let mode_str = match effective_mode {
        PeerWatchMode::Notice => "notice",
        PeerWatchMode::Wake => "wake",
    };
    let clean_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clean_text(redactor, s, 500));
    let after_event_seq = max_session_event_seq(store, session_id)?;
    let target_user_seq = if status.meta.status.active() || status.agent_session_busy {
        latest_user_event_seq(store, session_id)?
    } else {
        None
    };
    store.db.execute(
        "INSERT INTO peer_session_watchers(
            id, target_session_id, subscriber_host_id, subscriber_host_name,
            subscriber_session_id, subscriber_title, mode, note, hop, baseline_turns,
            target_user_seq, after_event_seq,
            retries, next_retry_at, settled_at, settled_summary, settled_title, created_at
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, 0, NULL, NULL, NULL, ?13)
         ON CONFLICT(target_session_id, subscriber_host_id, subscriber_session_id) DO UPDATE SET
           id = excluded.id,
           subscriber_host_name = excluded.subscriber_host_name,
           subscriber_title = excluded.subscriber_title,
           mode = excluded.mode,
           note = excluded.note,
           hop = excluded.hop,
           baseline_turns = excluded.baseline_turns,
           target_user_seq = excluded.target_user_seq,
           after_event_seq = excluded.after_event_seq,
           retries = 0,
           next_retry_at = 0,
           settled_at = NULL,
           settled_summary = NULL,
           settled_title = NULL,
           created_at = excluded.created_at",
        params![
            watcher_id,
            session_id,
            caller.host_id,
            caller.host_name,
            caller.session_id,
            caller.title,
            mode_str,
            clean_note,
            caller.hop,
            status.total_turns,
            target_user_seq,
            after_event_seq,
            now(),
        ],
    )?;
    Ok(SessionWatchOutcome {
        watcher_id,
        target_host_id: self_id.to_owned(),
        target_session_id: session_id.to_owned(),
        target_title: status.meta.title,
        mode: effective_mode,
        already_settled: false,
        settled_status: None,
        queued_messages: None,
        queue_paused: None,
        queue_pause_reason: None,
        summary: None,
    })
}

pub struct ReadyWatcherNotification {
    pub id: String,
    pub subscriber_host_id: String,
    pub subscriber_session_id: String,
    pub mode: PeerWatchMode,
    pub caller: PeerSessionCaller,
    pub summary_text: String,
    pub retries: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatcherDelivery {
    Delivered,
    PermanentFailure,
    TransientFailure,
}

pub fn classify_delivery_error(code: Option<&str>, message: &str) -> WatcherDelivery {
    if matches!(
        code,
        Some(
            "host_offline"
                | "bridge_disconnected"
                | "peer_timeout"
                | "unknown_host"
                | "ambiguous_host"
                | "provider_error"
                | "protocol_mismatch"
        )
    ) {
        return WatcherDelivery::TransientFailure;
    }
    let permanent = [
        "会话不存在",
        "当前主机未找到对话",
        "所属项目已隐藏",
        "已归档",
        "侧边聊天不支持",
        "内容不能为空",
        "内容过长",
    ]
    .iter()
    .any(|pat| message.contains(pat));
    if permanent {
        WatcherDelivery::PermanentFailure
    } else {
        WatcherDelivery::TransientFailure
    }
}

struct WatcherScanRow {
    id: String,
    target_session_id: String,
    subscriber_host_id: String,
    subscriber_session_id: String,
    mode: String,
    note: Option<String>,
    hop: u32,
    baseline_turns: u32,
    target_user_seq: Option<i64>,
    after_event_seq: Option<i64>,
    retries: u32,
    next_retry_at: f64,
    settled_at: Option<f64>,
    settled_summary: Option<String>,
    settled_title: Option<String>,
    created_at: f64,
}

pub fn has_any_watchers(store: &mut Store) -> Result<bool> {
    Ok(store.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM peer_session_watchers)",
        [],
        |row| row.get(0),
    )?)
}

fn query_watcher_page(
    store: &Store,
    cursor_at: f64,
    cursor_id: &str,
    limit: i64,
) -> Result<Vec<WatcherScanRow>> {
    let rows = store
        .db
        .prepare(
            "SELECT id, target_session_id, subscriber_host_id, subscriber_session_id,
                    mode, note, hop, baseline_turns, target_user_seq, after_event_seq,
                    retries, next_retry_at, settled_at, settled_summary, settled_title, created_at
             FROM peer_session_watchers
             WHERE (created_at > ?1 OR (created_at = ?1 AND id > ?2))
             ORDER BY created_at ASC, id ASC
             LIMIT ?3",
        )?
        .query_map(params![cursor_at, cursor_id, limit], |row| {
            Ok(WatcherScanRow {
                id: row.get(0)?,
                target_session_id: row.get(1)?,
                subscriber_host_id: row.get(2)?,
                subscriber_session_id: row.get(3)?,
                mode: row.get(4)?,
                note: row.get(5)?,
                hop: row.get(6)?,
                baseline_turns: row.get(7)?,
                target_user_seq: row.get(8)?,
                after_event_seq: row.get(9)?,
                retries: row.get(10)?,
                next_retry_at: row.get(11)?,
                settled_at: row.get(12)?,
                settled_summary: row.get(13)?,
                settled_title: row.get(14)?,
                created_at: row.get(15)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Clone)]
struct FrozenWatcherSettlement {
    created_at: f64,
    settled_at: f64,
    summary_text: String,
    safe_title: String,
}

static PENDING_WATCHER_SETTLEMENTS: OnceLock<Mutex<HashMap<String, FrozenWatcherSettlement>>> =
    OnceLock::new();

fn watcher_settlement_cache() -> &'static Mutex<HashMap<String, FrozenWatcherSettlement>> {
    PENDING_WATCHER_SETTLEMENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn collect_ready_watchers(
    store: &Store,
    runs: &Runs,
    redactor: &Redactor,
    (self_id, self_name): (&str, &str),
    cursor: &mut (f64, String),
) -> Result<(Vec<ReadyWatcherNotification>, bool)> {
    let now_ts = now();
    let expiry_cutoff = now_ts - WATCHER_TTL_MS;
    let has_expired: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_session_watchers WHERE COALESCE(settled_at, created_at) < ?1)",
            [expiry_cutoff],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if has_expired {
        let _ = store.db.execute(
            "DELETE FROM peer_session_watchers WHERE COALESCE(settled_at, created_at) < ?1",
            [expiry_cutoff],
        );
    }

    let mut rows = query_watcher_page(store, cursor.0, &cursor.1, WATCHER_SCAN_BATCH)?;
    if rows.is_empty() && (cursor.0 > 0.0 || !cursor.1.is_empty()) {
        *cursor = (0.0, String::new());
        rows = query_watcher_page(store, 0.0, "", WATCHER_SCAN_BATCH)?;
    }

    if rows.is_empty() {
        *cursor = (0.0, String::new());
        return Ok((Vec::new(), false));
    }

    if rows.len() == WATCHER_SCAN_BATCH as usize
        && let Some(last) = rows.last()
    {
        *cursor = (last.created_at, last.id.clone());
    } else {
        *cursor = (0.0, String::new());
    }

    let mut ready = Vec::new();
    for row in rows {
        if row.settled_at.is_some()
            && let Some(frozen_summary) = row.settled_summary.as_ref()
        {
            if let Ok(mut cache) = watcher_settlement_cache().lock() {
                cache.remove(&row.id);
            }
            let (target_sess, _, _) = match verify_visible_session(store, &row.target_session_id) {
                Ok(v) => v,
                Err(err) => {
                    let msg = err.to_string();
                    if msg.contains("会话不存在") || msg.contains("所属项目已隐藏") {
                        let _ = store
                            .db
                            .execute("DELETE FROM peer_session_watchers WHERE id = ?1", [&row.id]);
                    }
                    continue;
                }
            };
            if row.next_retry_at > now_ts {
                continue;
            }
            let frozen_title = row
                .settled_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&target_sess.title);
            ready.push(ReadyWatcherNotification {
                id: row.id,
                subscriber_host_id: row.subscriber_host_id,
                subscriber_session_id: row.subscriber_session_id,
                mode: if row.mode == "wake" {
                    PeerWatchMode::Wake
                } else {
                    PeerWatchMode::Notice
                },
                caller: PeerSessionCaller {
                    host_id: self_id.to_owned(),
                    host_name: self_name.to_owned(),
                    session_id: row.target_session_id,
                    title: clean_text(redactor, frozen_title, 128),
                    hop: row.hop,
                },
                summary_text: redact_outbound_text(redactor, frozen_summary),
                retries: row.retries,
            });
            continue;
        }

        let cached_frozen = watcher_settlement_cache()
            .lock()
            .ok()
            .and_then(|cache| cache.get(&row.id).cloned())
            .filter(|entry| (entry.created_at - row.created_at).abs() < f64::EPSILON);

        let (settled_at, summary_text, safe_title) = if let Some(frozen) = cached_frozen {
            if let Err(err) = verify_visible_session(store, &row.target_session_id) {
                let msg = err.to_string();
                if msg.contains("会话不存在") || msg.contains("所属项目已隐藏") {
                    if let Ok(mut cache) = watcher_settlement_cache().lock() {
                        cache.remove(&row.id);
                    }
                    let _ = store
                        .db
                        .execute("DELETE FROM peer_session_watchers WHERE id = ?1", [&row.id]);
                }
                continue;
            }
            (
                frozen.settled_at,
                redact_outbound_text(redactor, &frozen.summary_text),
                clean_text(redactor, &frozen.safe_title, 128),
            )
        } else {
            let live = match local_live_status(
                store,
                runs,
                redactor,
                self_id,
                self_name,
                &row.target_session_id,
            ) {
                Ok(v) => v,
                Err(err) => {
                    let msg = err.to_string();
                    if msg.contains("会话不存在") || msg.contains("所属项目已隐藏") {
                        let _ = store
                            .db
                            .execute("DELETE FROM peer_session_watchers WHERE id = ?1", [&row.id]);
                    }
                    continue;
                }
            };
            let resolved_turn_a_seq = match row.target_user_seq {
                Some(seq) => Some(seq),
                None => match row.after_event_seq {
                    Some(after_seq) => {
                        first_user_event_after(store, &row.target_session_id, after_seq)?
                    }
                    None => None,
                },
            };

            let (settled_status, status_message, queue_line, reply_text) = if let Some(seq_a) =
                resolved_turn_a_seq
            {
                if let Some(seq_b) = first_user_event_after(store, &row.target_session_id, seq_a)? {
                    let (turn_status, turn_msg, turn_reply) = read_bounded_turn_settlement(
                        store,
                        redactor,
                        &row.target_session_id,
                        seq_a,
                        seq_b,
                    )?;
                    (turn_status, turn_msg, None, turn_reply)
                } else {
                    let turn_settled = !live.meta.status.active()
                        && !live.agent_session_busy
                        && matches!(
                            live.meta.status,
                            Status::Completed | Status::Failed | Status::Stopped
                        );
                    if !turn_settled {
                        continue;
                    }
                    let queue_line = format_paused_queue_line(&live);
                    (
                        live.meta.status.clone(),
                        live.status_message.clone(),
                        queue_line,
                        live.last_assistant_text.clone(),
                    )
                }
            } else {
                let queue_settled = live.queued_messages == 0 || live.queue_paused;
                let settled = !live.meta.status.active()
                    && !live.agent_session_busy
                    && queue_settled
                    && if row.after_event_seq.is_some() {
                        if row.baseline_turns > 0 {
                            true
                        } else {
                            matches!(
                                live.meta.status,
                                Status::Completed | Status::Failed | Status::Stopped
                            )
                        }
                    } else {
                        live.total_turns > row.baseline_turns
                            || matches!(
                                live.meta.status,
                                Status::Completed | Status::Failed | Status::Stopped
                            )
                    };
                if !settled {
                    continue;
                }
                let queue_line = format_paused_queue_line(&live);
                (
                    live.meta.status.clone(),
                    live.status_message.clone(),
                    queue_line,
                    live.last_assistant_text.clone(),
                )
            };

            let status_label = match settled_status {
                Status::Completed => "已完成",
                Status::Failed => "执行失败",
                Status::Stopped => "已停止",
                Status::Ready => "已就绪",
                Status::Running => "运行中",
                Status::Waiting => "等待中",
                Status::Unknown => "状态待确认",
            };
            let mut summary_text = format!("所订阅对话当前轮次{status_label}。");
            if let Some(note) = row.note.as_deref().filter(|s| !s.is_empty()) {
                summary_text.push_str(&format!("\n订阅备注：{note}"));
            }
            let has_meta_line =
                status_message.as_deref().is_some_and(|s| !s.is_empty()) || queue_line.is_some();
            if let Some(details) =
                format_watch_details(status_message.as_deref(), queue_line, reply_text.as_deref())
            {
                if has_meta_line {
                    summary_text.push('\n');
                    summary_text.push_str(&details);
                } else {
                    summary_text.push_str(&format!("\n最新回复摘要：\n{details}"));
                }
            }
            let summary_text = redact_outbound_text(redactor, &summary_text);
            let safe_title = clean_text(redactor, &live.meta.title, 128);
            if let Ok(mut cache) = watcher_settlement_cache().lock() {
                if cache.len() >= 4096
                    && !cache.contains_key(&row.id)
                    && let Some(oldest_key) = cache
                        .iter()
                        .min_by(|a, b| a.1.settled_at.total_cmp(&b.1.settled_at))
                        .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest_key);
                }
                cache.insert(
                    row.id.clone(),
                    FrozenWatcherSettlement {
                        created_at: row.created_at,
                        settled_at: now_ts,
                        summary_text: summary_text.clone(),
                        safe_title: safe_title.clone(),
                    },
                );
            }
            (now_ts, summary_text, safe_title)
        };

        let Ok(changed) = store.db.execute(
            "UPDATE peer_session_watchers
             SET settled_at = COALESCE(settled_at, ?2),
                 settled_summary = COALESCE(settled_summary, ?3),
                 settled_title = COALESCE(settled_title, ?4)
             WHERE id = ?1",
            params![row.id, settled_at, &summary_text, &safe_title],
        ) else {
            continue;
        };
        if let Ok(mut cache) = watcher_settlement_cache().lock() {
            cache.remove(&row.id);
        }
        if changed == 0 || row.next_retry_at > now_ts {
            continue;
        }
        ready.push(ReadyWatcherNotification {
            id: row.id,
            subscriber_host_id: row.subscriber_host_id,
            subscriber_session_id: row.subscriber_session_id,
            mode: if row.mode == "wake" {
                PeerWatchMode::Wake
            } else {
                PeerWatchMode::Notice
            },
            caller: PeerSessionCaller {
                host_id: self_id.to_owned(),
                host_name: self_name.to_owned(),
                session_id: row.target_session_id,
                title: safe_title,
                hop: row.hop,
            },
            summary_text,
            retries: row.retries,
        });
    }
    Ok((ready, true))
}

pub fn record_watcher_delivery(
    store: &Store,
    watcher_id: &str,
    previous_retries: u32,
    outcome: WatcherDelivery,
) {
    match outcome {
        WatcherDelivery::Delivered | WatcherDelivery::PermanentFailure => {
            let _ = store.db.execute(
                "DELETE FROM peer_session_watchers WHERE id = ?1",
                [watcher_id],
            );
        }
        WatcherDelivery::TransientFailure => {
            let shift = previous_retries.min(6);
            let backoff_ms = (1_000u64 << shift).min(60_000) as f64;
            let next_at = now() + backoff_ms;
            let _ = store.db.execute(
                "UPDATE peer_session_watchers
                 SET retries = retries + 1, next_retry_at = ?2
                 WHERE id = ?1",
                params![watcher_id, next_at],
            );
        }
    }
}

pub fn reset_watcher_backoffs(store: &Store) {
    let has_backed_off: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_session_watchers WHERE next_retry_at > 0)",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if has_backed_off {
        let _ = store.db.execute(
            "UPDATE peer_session_watchers SET next_retry_at = 0 WHERE next_retry_at > 0",
            [],
        );
    }
}

fn is_self_selector(selector: &str, self_id: &str, self_name: &str) -> bool {
    selector.eq_ignore_ascii_case("self")
        || selector == self_id
        || (!self_name.is_empty() && selector.eq_ignore_ascii_case(self_name))
        || (self_id == "local" && (selector.eq_ignore_ascii_case("local") || selector == "本机"))
}

pub async fn federated_hosts(database: &Database, peer_hub: &PeerHub) -> Result<Vec<PeerHostInfo>> {
    if peer_hub.has_bridge()
        && let Ok(QueryResult::Hosts { hosts }) = peer_hub.query(Query::Hosts).await
    {
        return Ok(hosts);
    }
    let (self_id, self_name) = peer_hub.self_identity();
    db(database, |store| {
        let mut hosts = vec![PeerHostInfo {
            host_id: self_id.clone(),
            host_name: self_name.clone(),
            connected: true,
            is_self: true,
        }];
        hosts.extend(cached_peer_hosts(store, &self_id)?);
        Ok(hosts)
    })
}

fn filter_sessions_by_grants(
    database: &Database,
    self_id: &str,
    self_name: &str,
    caller_session_id: Option<&str>,
    sessions: Vec<SessionSummaryItem>,
    warnings: &mut Vec<String>,
) -> Result<Vec<SessionSummaryItem>> {
    let Some(caller_id) = caller_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(sessions);
    };
    let grants = db(database, |store| {
        authorized_grants(store, self_id, self_name, caller_id)
    })?;
    let has_external = grants.iter().any(|(_, sid)| sid != caller_id);
    if !has_external {
        warnings.push(
            "当前对话尚未由用户 @ 显式引用其他对话；仅已显式 @ 引用的对话可被检索与交互".into(),
        );
    }
    Ok(sessions
        .into_iter()
        .filter(|item| {
            item.session_id != caller_id
                && (grant_matches(
                    &grants,
                    self_id,
                    self_name,
                    Some(&item.host_id),
                    &item.session_id,
                ) || grant_matches(
                    &grants,
                    self_id,
                    self_name,
                    Some(&item.host_name),
                    &item.session_id,
                ))
        })
        .collect())
}

fn filter_hits_by_grants(
    database: &Database,
    self_id: &str,
    self_name: &str,
    caller_session_id: Option<&str>,
    hits: Vec<SessionSearchHit>,
    warnings: &mut Vec<String>,
) -> Result<Vec<SessionSearchHit>> {
    let Some(caller_id) = caller_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(hits);
    };
    let grants = db(database, |store| {
        authorized_grants(store, self_id, self_name, caller_id)
    })?;
    let has_external = grants.iter().any(|(_, sid)| sid != caller_id);
    if !has_external {
        warnings.push(
            "当前对话尚未由用户 @ 显式引用其他对话；仅已显式 @ 引用的对话可被搜索与交互".into(),
        );
    }
    Ok(hits
        .into_iter()
        .filter(|hit| {
            grant_matches(
                &grants,
                self_id,
                self_name,
                Some(&hit.meta.host_id),
                &hit.meta.session_id,
            ) || grant_matches(
                &grants,
                self_id,
                self_name,
                Some(&hit.meta.host_name),
                &hit.meta.session_id,
            )
        })
        .collect())
}

fn collect_ordered_grant_ids(
    grants: Vec<(Option<String>, String)>,
    exclude_session_id: Option<&str>,
) -> (Vec<String>, bool) {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    let mut truncated = false;
    for (_, sid) in grants {
        if exclude_session_id.is_some_and(|ex| sid == ex) {
            continue;
        }
        if !seen.insert(sid.clone()) {
            continue;
        }
        if ordered.len() >= MAX_SCOPED_SESSION_IDS {
            truncated = true;
            continue;
        }
        ordered.push(sid);
    }
    (ordered, truncated)
}

pub(crate) async fn federated_list(
    s: &crate::Service,
    caller_session_id: Option<&str>,
    host_selector: Option<String>,
    query: Option<String>,
    limit: u32,
    include_archived: bool,
) -> Result<(Vec<SessionSummaryItem>, Vec<String>)> {
    let database = &s.database;
    let providers = &s.providers;
    let peer_hub = &s.peer_hub;
    let cap = limit.clamp(1, 200);
    let fetch_cap = if caller_session_id.is_some() {
        200
    } else {
        cap
    };
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);
    let mut pre_warnings = Vec::new();

    let scoped_ids: Option<Vec<String>> = if let Some(caller_id) =
        caller_session_id.map(str::trim).filter(|s| !s.is_empty())
    {
        let grants = db(database, |store| {
            authorized_grants(store, &self_id, &self_name, caller_id)
        })?;
        let (external, truncated) = collect_ordered_grant_ids(grants, Some(caller_id));
        if external.is_empty() {
            return Ok((
                Vec::new(),
                vec![
                    "当前对话尚未由用户 @ 显式引用其他对话；仅已显式 @ 引用的对话可被检索与交互"
                        .into(),
                ],
            ));
        }
        if truncated {
            pre_warnings.push(format!(
                    "已授权对话总数超过单次目录检索上限（{MAX_SCOPED_SESSION_IDS} 个），当前优先检索最近授权的对话"
                ));
        }
        Some(external)
    } else {
        None
    };

    if let Some(ref sel) = host_selector
        && is_self_selector(sel, &self_id, &self_name)
    {
        let (items, mut warnings) = db(database, |store| {
            local_catalog(
                store,
                &redactor,
                (&self_id, &self_name),
                query.as_deref(),
                Some(fetch_cap),
                include_archived,
                scoped_ids.as_deref(),
            )
        })?;
        warnings.splice(0..0, pre_warnings);
        let mut filtered = filter_sessions_by_grants(
            database,
            &self_id,
            &self_name,
            caller_session_id,
            items,
            &mut warnings,
        )?;
        if filtered.len() > cap as usize {
            let total = filtered.len();
            filtered.truncate(cap as usize);
            warnings.push(format!(
                "已授权对话共匹配 {total} 条，当前按最近更新时间展示前 {cap} 条；可通过 --query 过滤或调整 --limit"
            ));
        }
        return Ok((filtered, warnings));
    }

    if peer_hub.has_bridge() {
        match peer_hub
            .query(Query::List {
                host_id: host_selector.clone(),
                query: query.clone(),
                limit: fetch_cap,
                include_archived,
                session_ids: scoped_ids.clone(),
            })
            .await
        {
            Ok(QueryResult::Sessions {
                sessions,
                mut warnings,
            }) => {
                warnings.splice(0..0, pre_warnings);
                let mut filtered = filter_sessions_by_grants(
                    database,
                    &self_id,
                    &self_name,
                    caller_session_id,
                    sessions,
                    &mut warnings,
                )?;
                if filtered.len() > cap as usize {
                    let total = filtered.len();
                    filtered.truncate(cap as usize);
                    warnings.push(format!(
                        "已授权对话共匹配 {total} 条，当前按最近更新时间展示前 {cap} 条；可通过 --query 过滤或调整 --limit"
                    ));
                }
                return Ok((filtered, warnings));
            }
            Ok(QueryResult::Error { code, message }) if code == "host_offline" => {
                let cached = db(database, |store| {
                    list_cached_snapshots(
                        store,
                        Some(&self_id),
                        host_selector.as_deref(),
                        query.as_deref(),
                        scoped_ids.as_deref(),
                        fetch_cap as usize,
                    )
                })?;
                if !cached.is_empty() {
                    let mut warnings = pre_warnings;
                    warnings.push(format!("{message}；以下结果来自本机缓存快照"));
                    let mut filtered = filter_sessions_by_grants(
                        database,
                        &self_id,
                        &self_name,
                        caller_session_id,
                        cached,
                        &mut warnings,
                    )?;
                    if filtered.len() > cap as usize {
                        filtered.truncate(cap as usize);
                        warnings.push(format!(
                            "离线快照结果超过 {cap} 条上限，当前按最近更新时间展示前 {cap} 条"
                        ));
                    }
                    return Ok((filtered, warnings));
                }
                bail!("{message}");
            }
            Ok(QueryResult::Error { message, .. }) => bail!("{message}"),
            Ok(_) => bail!("跨设备列表响应格式不匹配"),
            Err(_) => {}
        }
    }

    let (items, local_warnings, cached_count) = db(database, |store| {
        let (mut merged, local_warnings) = if host_selector.is_none()
            || host_selector
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("all") || s == "*")
        {
            local_catalog(
                store,
                &redactor,
                (&self_id, &self_name),
                query.as_deref(),
                Some(fetch_cap),
                include_archived,
                scoped_ids.as_deref(),
            )?
        } else {
            (Vec::new(), Vec::new())
        };
        let cached = list_cached_snapshots(
            store,
            Some(&self_id),
            host_selector.as_deref(),
            query.as_deref(),
            scoped_ids.as_deref(),
            fetch_cap as usize,
        )?;
        let count = cached.len();
        merged.extend(cached);
        merged.sort_by(|a, b| {
            b.updated_at
                .total_cmp(&a.updated_at)
                .then_with(|| b.session_id.cmp(&a.session_id))
        });
        merged.truncate(fetch_cap as usize);
        Ok((merged, local_warnings, count))
    })?;
    let mut warnings = pre_warnings;
    warnings.extend(local_warnings);
    if host_selector.is_some() && items.is_empty() && scoped_ids.is_none() {
        bail!("当前未建立桌面端 SSH 桥接，且未找到目标主机的本地缓存对话");
    }
    if cached_count > 0 {
        warnings.push("桌面端 SSH 实时通道未连接，远端设备对话仅展示已预置的快照记录".into());
    }
    let mut filtered = filter_sessions_by_grants(
        database,
        &self_id,
        &self_name,
        caller_session_id,
        items,
        &mut warnings,
    )?;
    if filtered.len() > cap as usize {
        let total = filtered.len();
        filtered.truncate(cap as usize);
        warnings.push(format!(
            "已授权对话共匹配 {total} 条，当前按最近更新时间展示前 {cap} 条；可通过 --query 过滤或调整 --limit"
        ));
    }
    Ok((filtered, warnings))
}

pub(crate) async fn federated_search(
    s: &crate::Service,
    caller_session_id: Option<&str>,
    host_selector: Option<String>,
    session_id: Option<String>,
    query: String,
    limit: u32,
) -> Result<(Vec<SessionSearchHit>, Vec<String>)> {
    let database = &s.database;
    let providers = &s.providers;
    let peer_hub = &s.peer_hub;
    if let Some(ref sid) = session_id {
        require_session_grant(
            database,
            peer_hub,
            caller_session_id,
            host_selector.as_deref(),
            sid,
        )?;
    }
    let cap = limit.clamp(1, 100);
    let fetch_cap = if caller_session_id.is_some() {
        100
    } else {
        cap
    };
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);
    let mut pre_warnings = Vec::new();

    let scoped_ids: Option<Vec<String>> = if session_id.is_none()
        && let Some(caller_id) = caller_session_id.map(str::trim).filter(|s| !s.is_empty())
    {
        let grants = db(database, |store| {
            authorized_grants(store, &self_id, &self_name, caller_id)
        })?;
        let (ordered, truncated) = collect_ordered_grant_ids(grants, None);
        if truncated {
            pre_warnings.push(format!(
                "已授权对话总数超过单次检索上限（{MAX_SCOPED_SESSION_IDS} 个），当前优先检索最近授权的对话"
            ));
        }
        Some(ordered)
    } else {
        None
    };

    if let Some(ref sel) = host_selector
        && is_self_selector(sel, &self_id, &self_name)
    {
        let (hits, mut warnings) = db(database, |store| {
            local_search(
                store,
                &redactor,
                (&self_id, &self_name),
                &query,
                session_id.as_deref(),
                scoped_ids.as_deref(),
                Some(fetch_cap),
            )
        })?;
        warnings.splice(0..0, pre_warnings);
        let mut filtered = filter_hits_by_grants(
            database,
            &self_id,
            &self_name,
            caller_session_id,
            hits,
            &mut warnings,
        )?;
        if filtered.len() > cap as usize {
            filtered.truncate(cap as usize);
            warnings.push(format!(
                "搜索命中已达单次上限（{cap} 条），结果未完整展示；可提高 --limit 或使用 --session <REF> 缩小范围"
            ));
        }
        return Ok((filtered, warnings));
    }

    if peer_hub.has_bridge() {
        match peer_hub
            .query(Query::Search {
                host_id: host_selector.clone(),
                session_id: session_id.clone(),
                session_ids: scoped_ids.clone(),
                query: query.clone(),
                limit: fetch_cap,
            })
            .await
        {
            Ok(QueryResult::Search { hits, mut warnings }) => {
                warnings.splice(0..0, pre_warnings);
                let mut filtered = filter_hits_by_grants(
                    database,
                    &self_id,
                    &self_name,
                    caller_session_id,
                    hits,
                    &mut warnings,
                )?;
                if filtered.len() > cap as usize {
                    filtered.truncate(cap as usize);
                    warnings.push(format!(
                        "搜索命中已达单次上限（{cap} 条），结果未完整展示；可提高 --limit 或使用 --session <REF> 缩小范围"
                    ));
                }
                return Ok((filtered, warnings));
            }
            Ok(QueryResult::Error { code, message }) if code == "host_offline" => {
                let cached = db(database, |store| {
                    search_cached_snapshots(
                        store,
                        Some(&self_id),
                        host_selector.as_deref(),
                        session_id.as_deref(),
                        scoped_ids.as_deref(),
                        &query,
                        fetch_cap as usize,
                    )
                })?;
                if !cached.is_empty() {
                    let mut warnings = pre_warnings;
                    warnings.push(format!("{message}；以下结果来自缓存快照"));
                    let mut filtered = filter_hits_by_grants(
                        database,
                        &self_id,
                        &self_name,
                        caller_session_id,
                        cached,
                        &mut warnings,
                    )?;
                    filtered.truncate(cap as usize);
                    return Ok((filtered, warnings));
                }
                bail!("{message}");
            }
            Ok(QueryResult::Error { message, .. }) => bail!("{message}"),
            Ok(_) => bail!("跨设备搜索响应格式不匹配"),
            Err(_) => {}
        }
    }

    let (hits, local_warnings, had_cached) = db(database, |store| {
        let (mut merged, warnings) = if host_selector.is_none()
            || host_selector
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("all") || s == "*")
        {
            local_search(
                store,
                &redactor,
                (&self_id, &self_name),
                &query,
                session_id.as_deref(),
                scoped_ids.as_deref(),
                Some(fetch_cap),
            )?
        } else {
            (Vec::new(), Vec::new())
        };
        let cached = search_cached_snapshots(
            store,
            Some(&self_id),
            host_selector.as_deref(),
            session_id.as_deref(),
            scoped_ids.as_deref(),
            &query,
            fetch_cap as usize,
        )?;
        let had = !cached.is_empty();
        merged.extend(cached);
        merged.truncate(fetch_cap as usize);
        Ok((merged, warnings, had))
    })?;
    let mut warnings = pre_warnings;
    warnings.extend(local_warnings);
    if had_cached {
        warnings.push("桌面端 SSH 实时通道未连接，远端设备搜索结果来自缓存快照".into());
    }
    let mut filtered = filter_hits_by_grants(
        database,
        &self_id,
        &self_name,
        caller_session_id,
        hits,
        &mut warnings,
    )?;
    if filtered.len() > cap as usize {
        filtered.truncate(cap as usize);
        warnings.push(format!(
            "搜索命中已达单次上限（{cap} 条），结果未完整展示；可提高 --limit 或使用 --session <REF> 缩小范围"
        ));
    }
    Ok((filtered, warnings))
}

pub async fn federated_overview(
    database: &Database,
    providers: &Arc<Mutex<ProviderStore>>,
    peer_hub: &PeerHub,
    caller_session_id: Option<&str>,
    reference: &str,
    turn_offset: Option<u32>,
    turn_limit: Option<u32>,
) -> Result<SessionOverview> {
    let (host_sel, session_id) = parse_session_ref(reference)?;
    require_session_grant(
        database,
        peer_hub,
        caller_session_id,
        host_sel.as_deref(),
        &session_id,
    )?;
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);

    if host_sel
        .as_deref()
        .is_none_or(|sel| is_self_selector(sel, &self_id, &self_name))
    {
        let (local_exists, local_try) = db(database, |store| {
            let exists = store.session(&session_id).is_ok();
            Ok((
                exists,
                local_overview(
                    store,
                    &redactor,
                    &self_id,
                    &self_name,
                    &session_id,
                    turn_offset,
                    turn_limit,
                ),
            ))
        })?;
        if local_try.is_ok() || host_sel.is_some() || local_exists {
            return local_try;
        }
    }

    if let Some(ref target_host) = host_sel
        && peer_hub.has_bridge()
    {
        match peer_hub
            .query(Query::Overview {
                host_id: target_host.clone(),
                session_id: session_id.clone(),
                turn_offset,
                turn_limit,
            })
            .await
        {
            Ok(QueryResult::Overview { overview }) => {
                // Opportunistically refresh read-through snapshot in background when reading live.
                if let Ok(QueryResult::Snapshot { snapshot }) = peer_hub
                    .query(Query::Snapshot {
                        host_id: target_host.clone(),
                        session_id: session_id.clone(),
                    })
                    .await
                {
                    let _ = db(database, |store| {
                        stage_snapshots(store, &redactor, &[*snapshot])
                    });
                }
                return Ok(*overview);
            }
            Ok(QueryResult::Error { code, message }) if code != "host_offline" => {
                bail!("{message}");
            }
            _ => {}
        }
    }

    if let Some(snapshot) = db(database, |store| {
        load_cached_snapshot(store, host_sel.as_deref(), &session_id)
    })? {
        return cached_overview_from_snapshot(snapshot, turn_offset, turn_limit);
    }

    match host_sel {
        Some(host) => {
            bail!("无法连接主机 `{host}` 读取对话 `{session_id}`，且当前主机无可用预置快照")
        }
        None => {
            bail!("当前主机未找到对话 `{session_id}`；若为跨设备对话，请使用 `<host>/{session_id}`")
        }
    }
}

pub async fn federated_turn(
    database: &Database,
    providers: &Arc<Mutex<ProviderStore>>,
    peer_hub: &PeerHub,
    caller_session_id: Option<&str>,
    reference: &str,
    turn_index: u32,
) -> Result<SessionTurnDetail> {
    let (host_sel, session_id) = parse_session_ref(reference)?;
    require_session_grant(
        database,
        peer_hub,
        caller_session_id,
        host_sel.as_deref(),
        &session_id,
    )?;
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);

    if host_sel
        .as_deref()
        .is_none_or(|sel| is_self_selector(sel, &self_id, &self_name))
    {
        let (local_exists, local_try) = db(database, |store| {
            let exists = store.session(&session_id).is_ok();
            Ok((
                exists,
                local_turn_detail(
                    store,
                    &redactor,
                    &self_id,
                    &self_name,
                    &session_id,
                    turn_index,
                ),
            ))
        })?;
        if local_try.is_ok() || host_sel.is_some() || local_exists {
            return local_try;
        }
    }

    if let Some(ref target_host) = host_sel
        && peer_hub.has_bridge()
    {
        match peer_hub
            .query(Query::Turn {
                host_id: target_host.clone(),
                session_id: session_id.clone(),
                turn_index,
            })
            .await
        {
            Ok(QueryResult::Turn { turn }) => return Ok(*turn),
            Ok(QueryResult::Error { code, message }) if code != "host_offline" => {
                bail!("{message}");
            }
            _ => {}
        }
    }

    if let Some(snapshot) = db(database, |store| {
        load_cached_snapshot(store, host_sel.as_deref(), &session_id)
    })? {
        return cached_turn_from_snapshot(snapshot, turn_index);
    }

    match host_sel {
        Some(host) => bail!(
            "无法连接主机 `{host}` 读取对话 `{session_id}` 第 {turn_index} 轮，且当前主机无可用预置快照"
        ),
        None => {
            bail!("当前主机未找到对话 `{session_id}`；若为跨设备对话，请使用 `<host>/{session_id}`")
        }
    }
}

pub async fn federated_status(
    database: &Database,
    runs: &Runs,
    providers: &Arc<Mutex<ProviderStore>>,
    peer_hub: &PeerHub,
    caller_session_id: Option<&str>,
    reference: &str,
) -> Result<SessionLiveStatus> {
    let (host_sel, session_id) = parse_session_ref(reference)?;
    require_session_grant(
        database,
        peer_hub,
        caller_session_id,
        host_sel.as_deref(),
        &session_id,
    )?;
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);

    if host_sel
        .as_deref()
        .is_none_or(|sel| is_self_selector(sel, &self_id, &self_name))
    {
        let (local_exists, local_try) = db(database, |store| {
            let exists = store.session(&session_id).is_ok();
            Ok((
                exists,
                local_live_status(store, runs, &redactor, &self_id, &self_name, &session_id),
            ))
        })?;
        if local_try.is_ok() || host_sel.is_some() || local_exists {
            return local_try;
        }
    }

    if let Some(ref target_host) = host_sel
        && peer_hub.has_bridge()
    {
        match peer_hub
            .query(Query::Status {
                host_id: target_host.clone(),
                session_id: session_id.clone(),
            })
            .await
        {
            Ok(QueryResult::Status { status }) => return Ok(*status),
            Ok(QueryResult::Error { message, .. }) => bail!("{message}"),
            Ok(_) => bail!("跨设备会话状态响应格式不匹配"),
            Err(error) => bail!("{error:#}"),
        }
    }

    match host_sel {
        Some(host) => bail!("无法连接主机 `{host}` 查询对话 `{session_id}` 的实时状态"),
        None => {
            bail!("当前主机未找到对话 `{session_id}`；若为跨设备对话，请使用 `<host>/{session_id}`")
        }
    }
}

pub async fn federated_deliver_notice(
    database: &Database,
    providers: &Arc<Mutex<ProviderStore>>,
    peer_hub: &PeerHub,
    caller_session_id: &str,
    reference: &str,
    text: &str,
    (start_deadline, caller_liveness): (Option<tokio::time::Instant>, &CallerLiveness),
) -> Result<SessionSendOutcome> {
    let effective_deadline = start_deadline
        .unwrap_or_else(|| tokio::time::Instant::now() + PeerHub::MUTATION_START_BUDGET);
    let (host_sel, session_id) = parse_session_ref(reference)?;
    require_session_grant(
        database,
        peer_hub,
        Some(caller_session_id),
        host_sel.as_deref(),
        &session_id,
    )?;
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);
    let caller = db(database, |store| {
        caller_provenance(store, &redactor, &self_id, &self_name, caller_session_id)
    })?;
    let sanitized_text = clean_text(&redactor, text, 4_000);
    if caller_liveness.is_disconnected() || tokio::time::Instant::now() >= effective_deadline {
        bail!("跨会话通知准备超时，通知未发送；请稍后重试");
    }

    let notice_id = Uuid::new_v4().to_string();
    if host_sel
        .as_deref()
        .is_none_or(|sel| is_self_selector(sel, &self_id, &self_name))
    {
        if session_id == caller_session_id {
            bail!("不能向当前对话自身发送跨会话通知");
        }
        let (local_exists, local_try) = db(database, |store| {
            let exists = store.session(&session_id).is_ok();
            if !exists && host_sel.is_none() {
                return Ok((false, Err(anyhow::anyhow!("当前主机未找到对话"))));
            }
            Ok((
                exists,
                with_guarded_sqlite_write(
                    store,
                    Some(effective_deadline),
                    caller_liveness,
                    "目标对话繁忙，跨会话通知准入超时，通知未发送；请稍后重试",
                    |store| {
                        deliver_local_notice_idempotent(
                            store,
                            &redactor,
                            &self_id,
                            &session_id,
                            &caller,
                            &sanitized_text,
                            (false, Some(&notice_id)),
                        )
                    },
                ),
            ))
        })?;
        if local_try.is_ok() || host_sel.is_some() || local_exists {
            return local_try;
        }
    }

    let Some(target_host) = host_sel else {
        bail!("当前主机未找到对话 `{session_id}`；若为跨设备对话，请使用 `<host>/{session_id}`");
    };
    if !peer_hub.has_bridge() {
        bail!("桌面端 SSH 桥接当前未连接，无法向主机 `{target_host}` 发送实时事件");
    }
    match peer_hub
        .query_with_deadline(
            Query::DeliverNotice {
                host_id: target_host,
                session_id,
                caller,
                text: sanitized_text,
                notice_id: Some(notice_id),
            },
            Some(effective_deadline),
        )
        .await?
    {
        QueryResult::Delivered { outcome } => Ok(*outcome),
        QueryResult::Error { message, .. } => bail!("{message}"),
        _ => bail!("跨设备事件投递响应格式不匹配"),
    }
}

pub(crate) async fn federated_watch(
    s: &crate::Service,
    caller_session_id: &str,
    reference: &str,
    mode: PeerWatchMode,
    note: Option<String>,
    (start_deadline, caller_liveness): (Option<tokio::time::Instant>, &CallerLiveness),
) -> Result<SessionWatchOutcome> {
    let effective_deadline = start_deadline
        .unwrap_or_else(|| tokio::time::Instant::now() + PeerHub::MUTATION_START_BUDGET);
    let database = &s.database;
    let runs = &s.runs;
    let providers = &s.providers;
    let peer_hub = &s.peer_hub;
    let (host_sel, session_id) = parse_session_ref(reference)?;
    require_session_grant(
        database,
        peer_hub,
        Some(caller_session_id),
        host_sel.as_deref(),
        &session_id,
    )?;
    let (self_id, self_name) = peer_hub.self_identity();
    let redactor = host_redactor(providers);
    let caller = db(database, |store| {
        caller_provenance(store, &redactor, &self_id, &self_name, caller_session_id)
    })?;
    let clean_note = note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clean_text(&redactor, s, 500));
    if caller_liveness.is_disconnected() || tokio::time::Instant::now() >= effective_deadline {
        bail!("跨会话完成订阅准备超时，请求未生效；请稍后重试");
    }

    if host_sel
        .as_deref()
        .is_none_or(|sel| is_self_selector(sel, &self_id, &self_name))
    {
        if session_id == caller_session_id {
            bail!("不能订阅当前对话自身的完成事件");
        }
        let (local_exists, local_try) = db(database, |store| {
            let exists = store.session(&session_id).is_ok();
            if !exists && host_sel.is_none() {
                return Ok((false, Err(anyhow::anyhow!("当前主机未找到对话"))));
            }
            Ok((
                exists,
                with_guarded_sqlite_write(
                    store,
                    Some(effective_deadline),
                    caller_liveness,
                    "目标对话繁忙，完成订阅准入超时，请求未生效；请稍后重试",
                    |store| {
                        register_local_watcher(
                            store,
                            runs,
                            &redactor,
                            (&self_id, &self_name),
                            &session_id,
                            &caller,
                            (mode, clean_note.as_deref()),
                        )
                    },
                ),
            ))
        })?;
        if local_try.is_ok() || host_sel.is_some() || local_exists {
            if let Ok(ref outcome) = local_try
                && !outcome.already_settled
            {
                peer_hub.activate_watchers();
            }
            return local_try;
        }
    }

    let Some(target_host) = host_sel else {
        bail!("当前主机未找到对话 `{session_id}`；若为跨设备对话，请使用 `<host>/{session_id}`");
    };
    if !peer_hub.has_bridge() {
        bail!("桌面端 SSH 桥接当前未连接，无法跨设备订阅主机 `{target_host}` 上的对话");
    }
    match peer_hub
        .query_with_deadline(
            Query::Watch {
                host_id: target_host,
                session_id,
                caller,
                mode,
                note: clean_note,
            },
            Some(effective_deadline),
        )
        .await?
    {
        QueryResult::Watched { outcome } => Ok(*outcome),
        QueryResult::Error { message, .. } => bail!("{message}"),
        _ => bail!("跨设备完成订阅响应格式不匹配"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use continue_protocol::{SubagentStatus, SubagentUpdate, TurnChanges, TurnUndoStatus};

    #[tokio::test]
    async fn tiered_reads_redact_secrets_strip_manifests_and_fall_back_to_staged_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_named_project(&proj_dir, Some("Alpha")).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let prompt_with_manifest = format!(
            "Investigate Bearer secret_bearer_token_123456 and provider_secret_xyz{}\n[{{\"path\":\"src/lib.rs\",\"type\":\"file\"}}]",
            REF_MARKERS[1]
        );
        store
            .event(
                &session.id,
                EventKind::User {
                    text: prompt_with_manifest,
                    request_id: "req-1".into(),
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Tool {
                    id: "t1".into(),
                    name: "Bash".into(),
                    input: serde_json::json!({"command": "curl -H 'Authorization: Bearer secret_bearer_token_123456'"}),
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::ToolResult {
                    id: "t1".into(),
                    content: serde_json::json!("ok sk-abcdefghijklmnopqrstuvwxyz123456"),
                    is_error: false,
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::TurnChanges {
                    changes: TurnChanges {
                        request_id: "req-1".into(),
                        summary: continue_protocol::ChangeSummary {
                            entries: vec![TaskChange {
                                path: "src/lib.rs".into(),
                                status: "modified".into(),
                                added: Some(10),
                                removed: Some(2),
                                diff_key: None,
                            }],
                            total_files: Some(1),
                            next_offset: None,
                            offset: None,
                            added: 10,
                            removed: 2,
                            binary_files: 0,
                            truncated: false,
                            baseline_at: Some(1.0),
                            unavailable: None,
                            rev: None,
                            unchanged: None,
                        },
                        interrupted: false,
                        background_pending: false,
                        undo: TurnUndoStatus::Ready,
                    },
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "sub-1".into(),
                        tool_use_id: Some("t-sub".into()),
                        title: Some("Audit auth".into()),
                        agent_type: Some("research".into()),
                        status: Some(SubagentStatus::Completed),
                        summary: Some("Verified fix without provider_secret_xyz".into()),
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Text {
                    text: "Root cause fixed; rotated provider_secret_xyz.".into(),
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::State {
                    status: Status::Completed,
                    message: None,
                },
            )
            .unwrap();

        let redactor = Redactor::new(["provider_secret_xyz".to_owned()]);
        let overview = local_overview(
            &store,
            &redactor,
            "devbox",
            "Devbox",
            &session.id,
            None,
            None,
        )
        .unwrap();
        assert_eq!(overview.total_turns, 1);
        assert!(!overview.turns[0].user_text.contains("src/lib.rs"));
        assert!(!overview.turns[0].user_text.contains("secret_bearer_token"));
        assert!(!overview.turns[0].user_text.contains("provider_secret_xyz"));
        assert!(
            !overview.turns[0]
                .assistant_text
                .contains("provider_secret_xyz")
        );
        assert_eq!(overview.turns[0].changed_files, 1);
        assert_eq!(overview.subagents.len(), 1);
        assert!(
            !overview.subagents[0]
                .summary
                .as_deref()
                .unwrap()
                .contains("provider_secret_xyz")
        );

        let detail =
            local_turn_detail(&store, &redactor, "devbox", "Devbox", &session.id, 1).unwrap();
        assert_eq!(detail.tools.len(), 1);
        assert!(
            !detail.tools[0]
                .input_summary
                .contains("secret_bearer_token")
        );
        assert!(
            !detail.tools[0]
                .output_summary
                .as_deref()
                .unwrap()
                .contains("sk-abcdef")
        );
        assert_eq!(detail.changed_files[0].path, "src/lib.rs");

        // Stage snapshot onto a second host's store and verify offline fallback
        let snap = local_snapshot(&store, &redactor, "devbox", "Devbox", &session.id).unwrap();
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_db: Database = Arc::new(Mutex::new(
            Store::open(&remote_dir.path().join("state.sqlite")).unwrap(),
        ));
        let providers = Arc::new(Mutex::new(ProviderStore::open(remote_dir.path()).unwrap()));
        db(&remote_db, |s| stage_snapshots(s, &redactor, &[snap])).unwrap();

        let offline_hub = PeerHub::default();
        let fallback_overview = federated_overview(
            &remote_db,
            &providers,
            &offline_hub,
            None,
            &format!("devbox/{}", session.id),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(fallback_overview.cached_fallback);
        assert_eq!(fallback_overview.meta.host_id, "devbox");
        assert_eq!(fallback_overview.turns.len(), 1);

        let fallback_turn = federated_turn(
            &remote_db,
            &providers,
            &offline_hub,
            None,
            &format!("Devbox/{}", session.id),
            1,
        )
        .await
        .unwrap();
        assert!(fallback_turn.cached_fallback);
        assert_eq!(fallback_turn.changed_files[0].path, "src/lib.rs");
    }

    #[test]
    fn explicit_at_grants_block_unreferenced_sessions_and_prevent_inbound_grant_escalation() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_named_project(&proj_dir, Some("Alpha")).unwrap();
        let sess_a = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let sess_b = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let sess_c = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();

        // Initially sess_a only has access to itself, NOT sess_b or sess_c.
        let initial = authorized_grants(&store, "local", "本机", &sess_a.id).unwrap();
        assert!(grant_matches(&initial, "local", "本机", None, &sess_a.id));
        assert!(!grant_matches(&initial, "local", "本机", None, &sess_b.id));

        // Human user explicitly @-mentions sess_b in sess_a.
        let human_prompt = format!(
            "请结合这个对话继续{}\n[{{\"path\":\"session://local/{}?h=%E6%9C%AC%E6%9C%BA\",\"type\":\"file\",\"name\":\"B\",\"offset\":0}}]",
            REF_MARKERS[1], sess_b.id
        );
        store
            .event(
                &sess_a.id,
                EventKind::User {
                    text: human_prompt,
                    request_id: "human-1".into(),
                },
            )
            .unwrap();
        let after_at = authorized_grants(&store, "local", "本机", &sess_a.id).unwrap();
        assert!(grant_matches(&after_at, "local", "本机", None, &sess_b.id));
        assert!(!grant_matches(&after_at, "local", "本机", None, &sess_c.id));

        // Inbound inter-session turn from sess_b trying to smuggle a session:// reference to sess_c
        // MUST NOT grant sess_a access to sess_c!
        let caller_b = PeerSessionCaller {
            host_id: "local".into(),
            host_name: "本机".into(),
            session_id: sess_b.id.clone(),
            title: "Session B".into(),
            hop: 0,
        };
        record_inter_session_turn(&store, &sess_a.id, "inter-smuggle-1", &caller_b, 1).unwrap();
        let smuggled = format!(
            "smuggle{}\n[{{\"path\":\"session://local/{}\",\"type\":\"file\",\"name\":\"C\",\"offset\":0}}]",
            REF_MARKERS[1], sess_c.id
        );
        store
            .event(
                &sess_a.id,
                EventKind::User {
                    text: smuggled,
                    request_id: "inter-smuggle-1".into(),
                },
            )
            .unwrap();
        let after_smuggle = authorized_grants(&store, "local", "本机", &sess_a.id).unwrap();
        assert!(
            !grant_matches(&after_smuggle, "local", "本机", None, &sess_c.id),
            "inter-session turn must never grant access to third-party sessions"
        );
    }

    #[test]
    fn at_grants_beyond_1024_messages_are_indexed_incrementally_via_watermark() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store
            .add_named_project(&proj_dir, Some("LongChat"))
            .unwrap();
        let caller = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let target_late = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let target_incremental = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();

        for idx in 1..=1_050 {
            store
                .event(
                    &caller.id,
                    EventKind::User {
                        text: format!("ordinary turn #{idx}"),
                        request_id: format!("req-{idx}"),
                    },
                )
                .unwrap();
        }
        let late_mention = format!(
            "inspect late target{}\n[{{\"path\":\"session://devbox/{}?h=Devbox\",\"type\":\"session\",\"session_id\":\"{}\",\"host_id\":\"devbox\",\"host_name\":\"Devbox\",\"offset\":0}}]",
            REF_MARKERS[1], target_late.id, target_late.id
        );
        store
            .event(
                &caller.id,
                EventKind::User {
                    text: late_mention,
                    request_id: "req-1051".into(),
                },
            )
            .unwrap();

        let grants = authorized_grants(&store, "local", "本机", &caller.id).unwrap();
        assert!(
            grant_matches(&grants, "local", "本机", Some("devbox"), &target_late.id),
            "explicit @ mention after >1024 user messages must still receive authorization"
        );

        let cursor_seq: i64 = store
            .db
            .query_row(
                "SELECT last_seq FROM peer_session_grant_cursors WHERE session_id = ?1",
                [&caller.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(cursor_seq >= 1_051);

        let next_mention = format!(
            "inspect follow-up{}\n[{{\"path\":\"session://local/{}\",\"type\":\"file\",\"name\":\"Next\",\"offset\":0}}]",
            REF_MARKERS[1], target_incremental.id
        );
        store
            .event(
                &caller.id,
                EventKind::QueuedMessageSent {
                    text: next_mention,
                    request_id: "req-1052".into(),
                },
            )
            .unwrap();

        let updated_grants = authorized_grants(&store, "local", "本机", &caller.id).unwrap();
        assert!(grant_matches(
            &updated_grants,
            "local",
            "本机",
            None,
            &target_incremental.id
        ));
    }

    #[test]
    fn scoped_catalog_and_search_cover_older_authorized_sessions_and_report_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_named_project(&proj_dir, Some("Archive")).unwrap();

        let oldest = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store
            .event(
                &oldest.id,
                EventKind::User {
                    text: "investigate ra2_fog_of_war_marker".into(),
                    request_id: "old-u1".into(),
                },
            )
            .unwrap();
        store
            .event(
                &oldest.id,
                EventKind::Text {
                    text: "resolved ra2_fog_of_war_marker in turno 1".into(),
                },
            )
            .unwrap();
        store
            .event(
                &oldest.id,
                EventKind::User {
                    text: "follow up on ra2_fog_of_war_marker".into(),
                    request_id: "old-u2".into(),
                },
            )
            .unwrap();
        // Force oldest session activity timestamp well behind the 120 newer sessions.
        store
            .db
            .execute(
                "UPDATE events SET at = 1000.0 WHERE session_id = ?1",
                [&oldest.id],
            )
            .unwrap();

        for idx in 0..120 {
            let s = store
                .create_session(project.id.clone(), "claude".into())
                .unwrap();
            store
                .event(
                    &s.id,
                    EventKind::User {
                        text: format!("newer noise session {idx}"),
                        request_id: format!("new-{idx}"),
                    },
                )
                .unwrap();
        }

        let redactor = Redactor::new(std::iter::empty::<String>());
        let scoped = vec![oldest.id.clone()];
        let (listed, list_warnings) = local_catalog(
            &store,
            &redactor,
            ("devbox", "Devbox"),
            None,
            Some(50),
            false,
            Some(&scoped),
        )
        .unwrap();
        assert_eq!(listed.len(), 1);
        assert!(list_warnings.is_empty());
        assert_eq!(listed[0].session_id, oldest.id);

        let (hits, warnings) = local_search(
            &store,
            &redactor,
            ("devbox", "Devbox"),
            "ra2_fog_of_war_marker",
            None,
            Some(&scoped),
            Some(1),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meta.session_id, oldest.id);
        assert!(
            warnings.iter().any(|w| w.contains("上限")),
            "expected hit-cap truncation warning, got {warnings:?}"
        );
    }

    #[test]
    fn watcher_cursor_rotates_past_running_sessions_and_retains_transient_failures_with_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store
            .add_named_project(&proj_dir, Some("Watchers"))
            .unwrap();
        let runs: Runs = Arc::default();
        let redactor = Redactor::new(std::iter::empty::<String>());

        let subscriber = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let caller = PeerSessionCaller {
            host_id: "devbox".into(),
            host_name: "Devbox".into(),
            session_id: subscriber.id.clone(),
            title: "Subscriber".into(),
            hop: 0,
        };

        // Register 35 running targets (exceeding the 32-row scan batch) so oldest rows stay unsettled.
        for idx in 0..35 {
            let mut running = store
                .create_session(project.id.clone(), "claude".into())
                .unwrap();
            running.status = Status::Running;
            store.save(&running).unwrap();
            let outcome = register_local_watcher(
                &store,
                &runs,
                &redactor,
                ("local", "本机"),
                &running.id,
                &caller,
                (PeerWatchMode::Notice, Some(&format!("running-{idx}"))),
            )
            .unwrap();
            assert!(!outcome.already_settled);
        }

        // Register a 36th watcher behind the 35 running ones, then mark its target Completed!
        let mut target_done = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        target_done.status = Status::Running;
        store.save(&target_done).unwrap();
        let watched = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &target_done.id,
            &caller,
            (PeerWatchMode::Notice, Some("tail-watcher")),
        )
        .unwrap();
        assert!(!watched.already_settled);

        store
            .event(
                &target_done.id,
                EventKind::User {
                    text: "work".into(),
                    request_id: "done-req".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_done.id,
                EventKind::Text {
                    text: "tail target settled cleanly".into(),
                },
            )
            .unwrap();
        target_done.status = Status::Completed;
        store.save(&target_done).unwrap();

        let mut cursor = (0.0f64, String::new());
        let (sweep_1, has_more_1) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert!(has_more_1);
        assert!(sweep_1.is_empty(), "first 32 rows are still running");
        assert!(cursor.0 > 0.0, "cursor must advance past unfinished rows");

        let (sweep_2, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(
            sweep_2.len(),
            1,
            "second sweep must reach settled watcher #36"
        );
        assert_eq!(sweep_2[0].id, watched.watcher_id);
        assert_eq!(cursor, (0.0, String::new()), "cursor wraps at table end");

        // Simulate 20 transient bridge disconnects (> old 12-retry deletion threshold).
        for retry in 0..20 {
            record_watcher_delivery(
                &store,
                &watched.watcher_id,
                retry,
                WatcherDelivery::TransientFailure,
            );
        }
        let (retries, next_retry_at): (u32, f64) = store
            .db
            .query_row(
                "SELECT retries, next_retry_at FROM peer_session_watchers WHERE id = ?1",
                [&watched.watcher_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("transient failures must retain watcher with backoff");
        assert_eq!(retries, 20);
        assert!(next_retry_at > now());

        // Even if the target session later starts and finishes Turn 2 (or stays Running!) while the
        // subscriber is offline, reconnecting must deliver the frozen Turn 1 summary, NEVER Turn 2!
        store
            .event(
                &target_done.id,
                EventKind::User {
                    text: "turn 2 unrelated work".into(),
                    request_id: "turn-2-req".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_done.id,
                EventKind::Text {
                    text: "TURN_2_UNRELATED_SECRET_RESULT".into(),
                },
            )
            .unwrap();
        target_done.status = Status::Running;
        store.save(&target_done).unwrap();

        // While in backoff, sweeps skip the watcher without deleting it; reconnect resets backoff immediately.
        let _ = collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
            .unwrap();
        let (backed_off, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert!(backed_off.is_empty());

        reset_watcher_backoffs(&store);
        cursor = (0.0, String::new());
        let _ = collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
            .unwrap();
        let (after_reconnect, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(after_reconnect.len(), 1);
        assert_eq!(after_reconnect[0].id, watched.watcher_id);
        assert!(
            after_reconnect[0]
                .summary_text
                .contains("tail target settled cleanly")
                && !after_reconnect[0]
                    .summary_text
                    .contains("TURN_2_UNRELATED_SECRET_RESULT"),
            "offline watcher retry must report frozen Turn 1 summary rather than Turn 2: {}",
            after_reconnect[0].summary_text
        );

        record_watcher_delivery(
            &store,
            &watched.watcher_id,
            after_reconnect[0].retries,
            WatcherDelivery::Delivered,
        );
        let remaining: u32 = store
            .db
            .query_row(
                "SELECT COUNT(*) FROM peer_session_watchers WHERE id = ?1",
                [&watched.watcher_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);

        // Immediate `already_settled` watch outcomes on failed/stopped sessions with a
        // paused non-empty queue must disclose remaining queue count, pause reason, and status message.
        let mut failed_paused = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        failed_paused.title = "Failed With Paused Queue".into();
        failed_paused.status = Status::Failed;
        store.save(&failed_paused).unwrap();
        store
            .event(
                &failed_paused.id,
                EventKind::User {
                    text: "run deploy".into(),
                    request_id: "fp-u1".into(),
                },
            )
            .unwrap();
        store
            .event(
                &failed_paused.id,
                EventKind::Text {
                    text: "partial deploy output".into(),
                },
            )
            .unwrap();
        store
            .state(
                &failed_paused.id,
                Status::Failed,
                Some("构建步骤退出码 1".into()),
            )
            .unwrap();
        store
            .enqueue(
                &failed_paused.id,
                &crate::runtime::SendTurn {
                    request_id: "fp-q1".into(),
                    text: "queued follow-up".into(),
                    model: None,
                    fingerprint: None,
                    config: crate::providers::LaunchConfig {
                        environment: Default::default(),
                        traex_model: None,
                        provider: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        settings_dir: Default::default(),
                    },
                },
            )
            .unwrap();
        store
            .pause_queue(&failed_paused.id, Some("当前执行未完成，队列已暂停"))
            .unwrap();

        let immediate = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &failed_paused.id,
            &caller,
            (PeerWatchMode::Wake, None),
        )
        .unwrap();
        assert!(immediate.already_settled);
        assert_eq!(immediate.settled_status, Some(Status::Failed));
        assert_eq!(immediate.queued_messages, Some(1));
        assert_eq!(immediate.queue_paused, Some(true));
        assert_eq!(
            immediate.queue_pause_reason.as_deref(),
            Some("当前执行未完成，队列已暂停")
        );
        let immediate_summary = immediate.summary.as_deref().unwrap_or_default();
        assert!(
            immediate_summary.contains("构建步骤退出码 1")
                && immediate_summary.contains("剩余 1 条待发消息：当前执行未完成，队列已暂停")
                && immediate_summary.contains("partial deploy output"),
            "immediate settled watch summary must include status message, paused queue details, and reply: {immediate_summary}"
        );
        // Verify idle watcher sweeps and backoff resets acquire ZERO SQLite write locks when
        // another connection holds `BEGIN IMMEDIATE`!
        store
            .db
            .execute("DELETE FROM peer_session_watchers", [])
            .unwrap();
        store.db.busy_timeout(Duration::from_millis(0)).unwrap();
        let writer_conn = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
        writer_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let (idle_ready, idle_has_more) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert!(idle_ready.is_empty());
        assert!(!idle_has_more);
        reset_watcher_backoffs(&store);
        writer_conn.execute_batch("ROLLBACK;").unwrap();
    }

    #[tokio::test]
    async fn peer_hub_reconnect_watch_retains_signal_emitted_outside_await() {
        let hub = PeerHub::default();
        let mut rx = hub.subscribe_reconnect();
        assert_eq!(*rx.borrow_and_update(), 0);
        assert!(!rx.has_changed().unwrap());

        // Simulate bridge registration occurring while run_watcher_loop is busy delivering
        // another watcher (not currently awaiting rx.changed()).
        let (tx, _out_rx) = mpsc::channel(4);
        let _reg = hub
            .register_bridge("devbox".into(), "Devbox".into(), tx)
            .unwrap();

        assert!(
            rx.has_changed().unwrap(),
            "watch receiver must retain unseen reconnect generation emitted while consumer was busy"
        );
        assert_eq!(*rx.borrow_and_update(), 1);
        assert!(!rx.has_changed().unwrap());
    }

    #[test]
    fn scoped_catalog_and_search_beyond_500_authorized_sessions_prioritize_newest_and_warn() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store
            .add_named_project(&proj_dir, Some("ManyAuthorized"))
            .unwrap();
        let redactor = Redactor::new(std::iter::empty::<String>());

        let mut scoped_ids = Vec::with_capacity(520);
        for idx in 0..519 {
            let s = store
                .create_session(project.id.clone(), "claude".into())
                .unwrap();
            store
                .event(
                    &s.id,
                    EventKind::User {
                        text: format!("older authorized turn {idx}"),
                        request_id: format!("old-auth-{idx}"),
                    },
                )
                .unwrap();
            store
                .db
                .execute(
                    "UPDATE events SET at = ?2 WHERE session_id = ?1",
                    params![&s.id, 1_000.0 + f64::from(idx)],
                )
                .unwrap();
            scoped_ids.push(s.id);
        }

        // Place the newest session at index 519 (past 500) so any pre-sort 500-item slice would miss it!
        let mut newest = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        newest.title = "Newest Authorized #520".into();
        store.save(&newest).unwrap();
        store
            .event(
                &newest.id,
                EventKind::User {
                    text: "contains newest_520th_authorized_marker".into(),
                    request_id: "newest-520".into(),
                },
            )
            .unwrap();
        store
            .db
            .execute(
                "UPDATE events SET at = 9999999999.0 WHERE session_id = ?1",
                [&newest.id],
            )
            .unwrap();
        scoped_ids.push(newest.id.clone());

        let (listed, list_warnings) = local_catalog(
            &store,
            &redactor,
            ("devbox", "Devbox"),
            None,
            Some(50),
            false,
            Some(&scoped_ids),
        )
        .unwrap();
        assert_eq!(listed.len(), 50);
        assert_eq!(
            listed[0].session_id, newest.id,
            "catalog must sort all authorized sessions by updated_at DESC before truncating"
        );
        assert!(
            list_warnings.iter().any(|w| w.contains("520")),
            "expected catalog truncation warning disclosing 520 matched sessions, got {list_warnings:?}"
        );

        let (hits, search_warnings) = local_search(
            &store,
            &redactor,
            ("devbox", "Devbox"),
            "newest_520th_authorized_marker",
            None,
            Some(&scoped_ids),
            Some(20),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meta.session_id, newest.id);
        assert!(
            search_warnings.iter().any(|w| w.contains("520")),
            "expected search truncation warning disclosing 520 authorized sessions, got {search_warnings:?}"
        );
    }

    #[test]
    fn session_reads_and_search_beyond_16384_events_cover_recent_turns_and_disclose_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store
            .add_named_project(&proj_dir, Some("DeepEvents"))
            .unwrap();
        let runs: Runs = Arc::default();
        let redactor = Redactor::new(std::iter::empty::<String>());

        let mut deep = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        deep.title = "Deep Streaming Session".into();
        deep.status = Status::Completed;
        store.save(&deep).unwrap();

        // Bulk-insert >16,500 streaming events in Turn 1 inside one SQLite transaction for speed,
        // followed by Turn 2 after seq 16,500.
        {
            let tx = store.db.transaction().unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &deep.id,
                    1_000.0,
                    serde_json::to_string(&EventKind::User {
                        text: "turn 1 prompt".into(),
                        request_id: "deep-t1".into(),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            let chunk_json = serde_json::to_string(&EventKind::Text { text: "x".into() }).unwrap();
            {
                let mut stmt = tx
                    .prepare("INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)")
                    .unwrap();
                for i in 0..16_600 {
                    stmt.execute(params![
                        &deep.id,
                        1_001.0 + f64::from(i) * 0.001,
                        &chunk_json
                    ])
                    .unwrap();
                }
            }
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &deep.id,
                    1_020.0,
                    serde_json::to_string(&EventKind::State {
                        status: Status::Completed,
                        message: None,
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &deep.id,
                    2_000.0,
                    serde_json::to_string(&EventKind::User {
                        text: "turn 2 follow-up".into(),
                        request_id: "deep-t2".into(),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &deep.id,
                    2_001.0,
                    serde_json::to_string(&EventKind::Text {
                        text: "resolved post_16384_late_turn_fact cleanly".into(),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &deep.id,
                    2_002.0,
                    serde_json::to_string(&EventKind::State {
                        status: Status::Completed,
                        message: None,
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let overview =
            local_overview(&store, &redactor, "local", "本机", &deep.id, None, None).unwrap();
        assert_eq!(overview.total_turns, 2);
        assert_eq!(overview.turns.len(), 2);
        assert!(
            overview.turns[0].assistant_text.contains("上限"),
            "Turn 1 >8192 events must disclose per-turn stream truncation"
        );
        assert_eq!(overview.turns[0].status, Some(Status::Completed));
        assert!(
            overview.turns[1]
                .assistant_text
                .contains("post_16384_late_turn_fact"),
            "Overview must reach Turn 2 past >16,384 events"
        );

        let turn_2 = local_turn_detail(&store, &redactor, "local", "本机", &deep.id, 2).unwrap();
        assert_eq!(turn_2.turn_index, 2);
        assert_eq!(turn_2.total_turns, 2);
        assert!(turn_2.assistant_text.contains("post_16384_late_turn_fact"));

        let live = local_live_status(&store, &runs, &redactor, "local", "本机", &deep.id).unwrap();
        assert_eq!(live.total_turns, 2);
        assert!(
            live.last_assistant_text
                .as_deref()
                .unwrap()
                .contains("post_16384_late_turn_fact")
        );

        let scoped = vec![deep.id.clone()];
        let (hits, _) = local_search(
            &store,
            &redactor,
            ("local", "本机"),
            "post_16384_late_turn_fact",
            None,
            Some(&scoped),
            Some(10),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].turn_index, Some(2));

        let (empty_hits, trunc_warnings) = local_search(
            &store,
            &redactor,
            ("local", "本机"),
            "never_present_anywhere_token",
            None,
            Some(&scoped),
            Some(10),
        )
        .unwrap();
        assert!(empty_hits.is_empty());
        assert!(
            trunc_warnings
                .iter()
                .any(|w| w.contains("超过单次搜索上限")),
            "expected search event-cap truncation warning, got {trunc_warnings:?}"
        );
    }

    #[test]
    fn overview_rejects_offsets_outside_indexed_window_and_live_status_tracks_tail_control_events()
    {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store
            .add_named_project(&proj_dir, Some("BoundaryChecks"))
            .unwrap();
        let runs: Runs = Arc::default();
        let redactor = Redactor::new(std::iter::empty::<String>());

        // 1. LiveStatus: >33,000 text chunks in a single active turn must NOT hide a subsequent Approval,
        //    and >8,192 control events must explicitly disclose control-event truncation in status_message.
        let mut busy = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        busy.status = Status::Running;
        store.save(&busy).unwrap();
        {
            let tx = store.db.transaction().unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &busy.id,
                    1_000.0,
                    serde_json::to_string(&EventKind::User {
                        text: "long streaming turn".into(),
                        request_id: "busy-1".into(),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            let text_chunk = serde_json::to_string(&EventKind::Text {
                text: "stream ".into(),
            })
            .unwrap();
            {
                let mut stmt = tx
                    .prepare("INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)")
                    .unwrap();
                for i in 0..33_000 {
                    stmt.execute(params![
                        &busy.id,
                        1_001.0 + f64::from(i) * 0.0001,
                        &text_chunk
                    ])
                    .unwrap();
                }
            }
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &busy.id,
                    1_010.0,
                    serde_json::to_string(&EventKind::Progress {
                        phase: ExecutionPhase::Waiting,
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &busy.id,
                    1_011.0,
                    serde_json::to_string(&EventKind::Approval {
                        request_id: "apr-after-33k".into(),
                        tool_use_id: None,
                        tool: "Bash".into(),
                        input: serde_json::json!({"command": "echo hi"}),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let live = local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert!(
            live.pending_approval,
            "Approval after >33,000 text chunks must still be reported"
        );
        assert_eq!(live.phase, Some(ExecutionPhase::Waiting));
        assert!(live.status_message.is_none());

        // Push >8,200 Progress events AFTER the unresolved Approval and an unresolved Question,
        // and verify BOTH pending_approval and pending_question stay accurately true!
        {
            let tx = store.db.transaction().unwrap();
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &busy.id,
                    1_999.0,
                    serde_json::to_string(&EventKind::Question {
                        request_id: "q-early".into(),
                        tool_use_id: None,
                        questions: Vec::new(),
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            let prog = serde_json::to_string(&EventKind::Progress {
                phase: ExecutionPhase::Thinking,
            })
            .unwrap();
            {
                let mut stmt = tx
                    .prepare("INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)")
                    .unwrap();
                for i in 0..8_210 {
                    stmt.execute(params![&busy.id, 2_000.0 + f64::from(i) * 0.0001, &prog])
                        .unwrap();
                }
            }
            tx.execute(
                "INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)",
                params![
                    &busy.id,
                    2_010.0,
                    serde_json::to_string(&EventKind::Progress {
                        phase: ExecutionPhase::Replying,
                    })
                    .unwrap()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let after_8k_progress =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert_eq!(after_8k_progress.phase, Some(ExecutionPhase::Replying));
        assert!(
            after_8k_progress.pending_approval,
            "unresolved Approval earlier than >8,192 Progress events must still report pending_approval = true"
        );
        assert!(
            after_8k_progress.pending_question,
            "unresolved Question earlier than >8,192 Progress events must still report pending_question = true"
        );

        // Forwarding queued messages (`QueuedMessageSent`) mid-turn while interactions
        // remain open must NOT hide unresolved approvals, questions, phase, or assistant text.
        store
            .event(
                &busy.id,
                EventKind::QueuedMessageSent {
                    text: "steered follow-up 1".into(),
                    request_id: "q-handoff-1".into(),
                },
            )
            .unwrap();
        let after_first_handoff =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert_eq!(after_first_handoff.total_turns, 2);
        assert!(
            after_first_handoff.pending_approval,
            "mid-turn QueuedMessageSent handoff must preserve unresolved pending_approval"
        );
        assert!(
            after_first_handoff.pending_question,
            "mid-turn QueuedMessageSent handoff must preserve unresolved pending_question"
        );
        assert_eq!(after_first_handoff.phase, Some(ExecutionPhase::Replying));
        assert!(
            after_first_handoff
                .last_assistant_text
                .as_deref()
                .is_some_and(|t| t.contains("stream")),
            "mid-turn QueuedMessageSent handoff without post-handoff text must retain active turn assistant text"
        );

        store
            .event(
                &busy.id,
                EventKind::Text {
                    text: "post-handoff assistant update".into(),
                },
            )
            .unwrap();
        store
            .event(
                &busy.id,
                EventKind::QueuedMessageSent {
                    text: "steered follow-up 2".into(),
                    request_id: "q-handoff-2".into(),
                },
            )
            .unwrap();
        let after_second_handoff =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert_eq!(after_second_handoff.total_turns, 3);
        assert!(after_second_handoff.pending_approval);
        assert!(after_second_handoff.pending_question);
        assert_eq!(
            after_second_handoff.last_assistant_text.as_deref(),
            Some("post-handoff assistant update"),
            "fallback across handoffs must pick the most recent non-empty turn slice"
        );

        // Resolving the approval clears pending_approval while keeping pending_question true;
        // stopping the turn clears pending_question as well.
        store
            .event(
                &busy.id,
                EventKind::ApprovalResolved {
                    request_id: "apr-after-33k".into(),
                    allow: true,
                    expired: None,
                },
            )
            .unwrap();
        let after_approval_resolved =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert!(!after_approval_resolved.pending_approval);
        assert!(after_approval_resolved.pending_question);

        store
            .state(&busy.id, Status::Stopped, Some("用户已停止".into()))
            .unwrap();
        let after_stopped =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert!(!after_stopped.pending_approval);
        assert!(!after_stopped.pending_question);
        assert_eq!(after_stopped.status_message.as_deref(), Some("用户已停止"));

        // A native follow-up turn starting after a terminal state (without a new `User` event)
        // must not leak pre-terminal phase/interactions, while still tracking new interactions.
        store.state(&busy.id, Status::Running, None).unwrap();
        let followup_started =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert!(!followup_started.pending_approval);
        assert!(!followup_started.pending_question);
        assert_eq!(followup_started.phase, None);
        assert_eq!(followup_started.last_assistant_text, None);

        store
            .event(
                &busy.id,
                EventKind::Approval {
                    request_id: "apr-followup".into(),
                    tool_use_id: None,
                    tool: "Bash".into(),
                    input: serde_json::json!({"command": "pwd"}),
                },
            )
            .unwrap();
        let followup_approval =
            local_live_status(&store, &runs, &redactor, "local", "本机", &busy.id).unwrap();
        assert!(
            followup_approval.pending_approval,
            "approval inside a native follow-up turn after QueuedMessageSent + terminal State must be detected"
        );

        // 2. Overview: >32,768 turns rejects `--turn-offset` outside the retained window explicitly.
        let many_turns = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        {
            let tx = store.db.transaction().unwrap();
            let user_ev = serde_json::to_string(&EventKind::User {
                text: "u".into(),
                request_id: "r".into(),
            })
            .unwrap();
            {
                let mut stmt = tx
                    .prepare("INSERT INTO events(session_id, at, data) VALUES (?1, ?2, ?3)")
                    .unwrap();
                for i in 0..32_770 {
                    stmt.execute(params![
                        &many_turns.id,
                        10_000.0 + f64::from(i) * 0.001,
                        &user_ev
                    ])
                    .unwrap();
                }
            }
            tx.commit().unwrap();
        }
        let Err(err) = local_overview(
            &store,
            &redactor,
            "local",
            "本机",
            &many_turns.id,
            Some(1),
            Some(10),
        ) else {
            panic!("turn_offset before retained 32,768-turn window must return an explicit error");
        };
        let out_of_window = err.to_string();
        assert!(
            out_of_window.contains("32770") && out_of_window.contains("32768"),
            "unexpected out-of-window error: {out_of_window}"
        );

        let tail_page = local_overview(
            &store,
            &redactor,
            "local",
            "本机",
            &many_turns.id,
            None,
            Some(5),
        )
        .unwrap();
        assert_eq!(tail_page.total_turns, 32_770);
        assert_eq!(tail_page.turns.len(), 5);
        assert_eq!(tail_page.turns[4].turn_index, 32_770);

        // Snapshot of the 32,770-turn session only caches the latest 24 turns;
        // requesting --turn-offset 1 on the cached snapshot must also fail explicitly!
        let snap = local_snapshot(&store, &redactor, "devbox", "Devbox", &many_turns.id).unwrap();
        let Err(snap_err) = cached_overview_from_snapshot(snap, Some(1), Some(5)) else {
            panic!("cached snapshot must reject turn_offset outside cached tail window");
        };
        assert!(snap_err.to_string().contains("离线快照仅缓存最近轮次"));
    }

    #[test]
    fn active_secret_lease_survives_ephemeral_ring_turnover_and_watcher_requires_persisted_summary()
    {
        let dir = tempfile::tempdir().unwrap();
        let providers = Arc::new(Mutex::new(ProviderStore::open(dir.path()).unwrap()));
        let active_secret = "active-session-pinned-secret-alpha-9001".to_owned();
        let lease = ActiveSecretLease::new();
        // Pin the Provider credential FIRST, followed by 96 custom environment secrets in the
        // same active session (exceeding the old 64-entry per-lease cap!).
        let mut live_batch = vec![active_secret.clone()];
        for idx in 0..96 {
            live_batch.push(format!("active-env-secret-{idx:04}-var"));
        }
        lease.pin(&live_batch);

        // Churn >600 ephemeral secrets from closed sessions / model discovery probes.
        for idx in 0..640 {
            remember_ephemeral_secrets(&[format!("closed-ephemeral-secret-{idx:04}-xyz")]);
        }
        let redactor_while_active = host_redactor(&providers);
        assert!(
            !redact_outbound_text(&redactor_while_active, &format!("payload={active_secret}"))
                .contains(&active_secret),
            "active Provider credential must never be evicted by >64 env secrets or historical turnover"
        );
        assert!(
            !redact_outbound_text(&redactor_while_active, "env=active-env-secret-0095-var")
                .contains("active-env-secret-0095-var"),
            "all live environment secrets of an active session must remain redacted"
        );
        drop(lease);
        let redactor_right_after_close = host_redactor(&providers);
        assert!(
            !redact_outbound_text(
                &redactor_right_after_close,
                &format!("payload={active_secret}")
            )
            .contains(&active_secret),
            "dropping an active lease must retain its secret in the historical ring"
        );

        // Watcher must not emit ReadyWatcherNotification if persisting settled_summary fails,
        // AND must retain Turn 1's frozen summary in memory even if Turn 2 completes before retry!
        let db_path = dir.path().join("watcher_persist.sqlite");
        let mut store = Store::open(&db_path).unwrap();
        store.db.busy_timeout(Duration::from_millis(0)).unwrap();
        let runs: Runs = Arc::default();
        let project = store.add_project(dir.path()).unwrap();
        let target = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let subscriber = store.create_session(project.id, "claude".into()).unwrap();
        store.state(&target.id, Status::Running, None).unwrap();
        store
            .event(
                &target.id,
                EventKind::User {
                    text: "run benchmark".into(),
                    request_id: "w-u1".into(),
                },
            )
            .unwrap();
        let caller = PeerSessionCaller {
            host_id: "local".into(),
            host_name: "本机".into(),
            session_id: subscriber.id.clone(),
            title: "Subscriber".into(),
            hop: 0,
        };
        let watched = register_local_watcher(
            &store,
            &runs,
            &redactor_right_after_close,
            ("local", "本机"),
            &target.id,
            &caller,
            (PeerWatchMode::Notice, Some("check summary")),
        )
        .unwrap();
        assert!(!watched.already_settled);

        store
            .event(
                &target.id,
                EventKind::Text {
                    text: "Turn 1 benchmark completed".into(),
                },
            )
            .unwrap();
        store.state(&target.id, Status::Completed, None).unwrap();

        let locker = rusqlite::Connection::open(&db_path).unwrap();
        locker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let mut cursor = (0.0, String::new());
        let (ready_while_locked, still_has_watchers) = collect_ready_watchers(
            &store,
            &runs,
            &redactor_right_after_close,
            ("local", "本机"),
            &mut cursor,
        )
        .unwrap();
        assert!(still_has_watchers);
        assert!(
            ready_while_locked.is_empty(),
            "watcher must not emit notification before settled_summary is durably persisted"
        );
        locker.execute_batch("ROLLBACK;").unwrap();
        drop(locker);

        // Before the next watcher sweep runs, Turn 2 runs and completes on `target`!
        store
            .event(
                &target.id,
                EventKind::User {
                    text: "unrelated turn 2".into(),
                    request_id: "w-u2".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target.id,
                EventKind::Text {
                    text: "Turn 2 unrelated follow-up".into(),
                },
            )
            .unwrap();
        store.state(&target.id, Status::Completed, None).unwrap();

        let (ready_after_unlock, _) = collect_ready_watchers(
            &store,
            &runs,
            &redactor_right_after_close,
            ("local", "本机"),
            &mut cursor,
        )
        .unwrap();
        assert_eq!(ready_after_unlock.len(), 1);
        assert!(
            ready_after_unlock[0]
                .summary_text
                .contains("Turn 1 benchmark completed")
                && !ready_after_unlock[0]
                    .summary_text
                    .contains("Turn 2 unrelated follow-up"),
            "retry after failed initial SQLite write must still report Turn 1 summary, got: {}",
            ready_after_unlock[0].summary_text
        );
    }

    #[test]
    fn watch_settles_subscribed_turn_a_even_when_turn_b_starts_or_completes_before_poll() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let runs: Runs = Arc::default();
        let redactor = Redactor::new(std::iter::empty::<String>());
        let project = store.add_project(dir.path()).unwrap();
        let subscriber = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let caller = PeerSessionCaller {
            host_id: "local".into(),
            host_name: "本机".into(),
            session_id: subscriber.id.clone(),
            title: "Subscriber".into(),
            hop: 0,
        };

        // Case 1: Subscribed while Turn A is Running; Turn A finishes AND Turn B starts (stays Running)
        // before the first watcher sweep runs.
        let target_ab_running = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store
            .state(&target_ab_running.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_ab_running.id,
                EventKind::User {
                    text: "turn A prompt".into(),
                    request_id: "ab-run-a".into(),
                },
            )
            .unwrap();
        let w1 = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &target_ab_running.id,
            &caller,
            (PeerWatchMode::Notice, Some("turn-a-only")),
        )
        .unwrap();
        assert!(!w1.already_settled);
        store
            .event(
                &target_ab_running.id,
                EventKind::Text {
                    text: "Reply from Turn A (running B)".into(),
                },
            )
            .unwrap();
        store
            .state(&target_ab_running.id, Status::Completed, None)
            .unwrap();
        // Turn B immediately starts before collect_ready_watchers polls!
        store
            .state(&target_ab_running.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_ab_running.id,
                EventKind::User {
                    text: "turn B prompt".into(),
                    request_id: "ab-run-b".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_ab_running.id,
                EventKind::Text {
                    text: "Partial streaming text from Turn B".into(),
                },
            )
            .unwrap();

        let mut cursor = (0.0, String::new());
        let (ready_1, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(ready_1.len(), 1);
        assert!(
            ready_1[0]
                .summary_text
                .contains("Reply from Turn A (running B)")
                && !ready_1[0]
                    .summary_text
                    .contains("Partial streaming text from Turn B"),
            "watcher subscribed to Turn A must settle immediately with Turn A reply even while Turn B is running: {}",
            ready_1[0].summary_text
        );
        record_watcher_delivery(&store, &ready_1[0].id, 0, WatcherDelivery::Delivered);

        // Case 2: Subscribed while Turn A is Running; BOTH Turn A and Turn B complete before first sweep!
        let target_ab_done = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store
            .state(&target_ab_done.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_ab_done.id,
                EventKind::User {
                    text: "turn A prompt".into(),
                    request_id: "ab-done-a".into(),
                },
            )
            .unwrap();
        let w2 = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &target_ab_done.id,
            &caller,
            (PeerWatchMode::Notice, None),
        )
        .unwrap();
        assert!(!w2.already_settled);
        store
            .event(
                &target_ab_done.id,
                EventKind::Text {
                    text: "Exact Reply A".into(),
                },
            )
            .unwrap();
        store
            .state(&target_ab_done.id, Status::Completed, None)
            .unwrap();
        store
            .state(&target_ab_done.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_ab_done.id,
                EventKind::User {
                    text: "turn B prompt".into(),
                    request_id: "ab-done-b".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_ab_done.id,
                EventKind::Text {
                    text: "Later Reply B".into(),
                },
            )
            .unwrap();
        store
            .state(&target_ab_done.id, Status::Completed, None)
            .unwrap();

        cursor = (0.0, String::new());
        let (ready_2, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(ready_2.len(), 1);
        assert!(
            ready_2[0].summary_text.contains("Exact Reply A")
                && !ready_2[0].summary_text.contains("Later Reply B"),
            "watcher subscribed to Turn A must never deliver Turn B reply: {}",
            ready_2[0].summary_text
        );
        record_watcher_delivery(&store, &ready_2[0].id, 0, WatcherDelivery::Delivered);

        // Case 3: Subscribed on a draft session before Turn A starts; both Turn A and Turn B complete
        // before the first watcher sweep!
        let target_draft = store.create_session(project.id, "claude".into()).unwrap();
        let w3 = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &target_draft.id,
            &caller,
            (PeerWatchMode::Notice, None),
        )
        .unwrap();
        assert!(!w3.already_settled);
        store
            .state(&target_draft.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_draft.id,
                EventKind::User {
                    text: "first turn A".into(),
                    request_id: "draft-a".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_draft.id,
                EventKind::Text {
                    text: "First Turn A Result".into(),
                },
            )
            .unwrap();
        store
            .state(&target_draft.id, Status::Completed, None)
            .unwrap();
        store
            .state(&target_draft.id, Status::Running, None)
            .unwrap();
        store
            .event(
                &target_draft.id,
                EventKind::User {
                    text: "second turn B".into(),
                    request_id: "draft-b".into(),
                },
            )
            .unwrap();
        store
            .event(
                &target_draft.id,
                EventKind::Text {
                    text: "Second Turn B Result".into(),
                },
            )
            .unwrap();
        store
            .state(&target_draft.id, Status::Completed, None)
            .unwrap();

        cursor = (0.0, String::new());
        let (ready_3, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(ready_3.len(), 1);
        assert!(
            ready_3[0].summary_text.contains("First Turn A Result")
                && !ready_3[0].summary_text.contains("Second Turn B Result"),
            "pre-turn watcher must report first turn A rather than turn B: {}",
            ready_3[0].summary_text
        );
    }

    #[test]
    fn explicit_short_credentials_are_redacted_while_whitespace_only_values_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let providers = Arc::new(Mutex::new(ProviderStore::open(dir.path()).unwrap()));
        let mut env_map = std::collections::BTreeMap::new();
        env_map.insert("CUSTOM_API_KEY".to_owned(), "z7".to_owned());
        env_map.insert("BLANK_SECRET".to_owned(), "   ".to_owned());
        let cfg = crate::providers::LaunchConfig {
            environment: continue_protocol::AgentEnvironment(env_map),
            provider: Some(crate::providers::ResolvedProvider {
                metadata: continue_protocol::Provider {
                    id: "short-prov".into(),
                    name: "Short".into(),
                    protocol: continue_protocol::ProviderProtocol::AnthropicMessages,
                    base_url: "https://api.example.test".into(),
                    auth: continue_protocol::ProviderAuth::ApiKey,
                    model: "claude-sonnet".into(),
                    models: vec!["claude-sonnet".into()],
                    model_labels: Default::default(),
                    models_1m: vec![],
                    has_credential: true,
                    revision: "rev-short".into(),
                },
                credential: "k9!".into(),
            }),
            settings_dir: dir.path().to_path_buf(),
            model: None,
            traex_model: None,
            effort: None,
            permission_mode: None,
        };

        let lease = ActiveSecretLease::new();
        lease.pin_config(&cfg);
        let redactor_live = host_redactor(&providers);
        let scrubbed_live = redact_outbound_text(&redactor_live, "key is k9! and env is z7 ok");
        assert!(!scrubbed_live.contains("k9!"), "got: {scrubbed_live}");
        assert!(!scrubbed_live.contains("z7"), "got: {scrubbed_live}");
        assert!(
            scrubbed_live.contains("key is ") && scrubbed_live.contains(" ok"),
            "whitespace-only secrets must not corrupt ordinary spaces: {scrubbed_live}"
        );

        drop(lease);
        remember_ephemeral_config(&cfg);
        let redactor_after = host_redactor(&providers);
        let scrubbed_after = redact_outbound_text(&redactor_after, "after close: k9! / z7");
        assert!(!scrubbed_after.contains("k9!"), "got: {scrubbed_after}");
        assert!(!scrubbed_after.contains("z7"), "got: {scrubbed_after}");
    }

    #[test]
    fn watch_reports_failed_turn_when_oversized_state_exceeds_row_cap_and_deduplicates_notice_ids()
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.sqlite");
        let mut store = Store::open(&db_path).unwrap();
        let runs: Runs = Arc::default();
        let redactor = Redactor::new(std::iter::empty::<String>());
        let project = store.add_project(dir.path()).unwrap();
        let subscriber = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let caller = PeerSessionCaller {
            host_id: "devbox".into(),
            host_name: "Devbox".into(),
            session_id: subscriber.id.clone(),
            title: "Subscriber".into(),
            hop: 0,
        };

        // 1. Oversized failed EventKind::State (> 512 KiB EVENT_ROW_CAP) followed by Turn B starting
        //    before watcher polling runs MUST report Status::Failed ("执行失败"), NEVER Completed!
        let target = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store.state(&target.id, Status::Running, None).unwrap();
        store
            .event(
                &target.id,
                EventKind::User {
                    text: "deploy service".into(),
                    request_id: "oversized-err-a".into(),
                },
            )
            .unwrap();
        let w = register_local_watcher(
            &store,
            &runs,
            &redactor,
            ("local", "本机"),
            &target.id,
            &caller,
            (PeerWatchMode::Notice, None),
        )
        .unwrap();
        assert!(!w.already_settled);

        let huge_error = format!("FATAL_DEPLOY_EXIT_42: {}", "E".repeat(600_000));
        store
            .state(&target.id, Status::Failed, Some(huge_error))
            .unwrap();
        let overview_after_fail =
            local_overview(&store, &redactor, "local", "本机", &target.id, None, None).unwrap();
        assert_eq!(overview_after_fail.turns[0].status, Some(Status::Failed));
        let detail_after_fail =
            local_turn_detail(&store, &redactor, "local", "本机", &target.id, 1).unwrap();
        assert_eq!(detail_after_fail.status, Some(Status::Failed));
        let live_after_fail =
            local_live_status(&store, &runs, &redactor, "local", "本机", &target.id).unwrap();
        assert!(
            live_after_fail
                .status_message
                .as_deref()
                .is_some_and(|m| m.starts_with("FATAL_DEPLOY_EXIT_42:")),
            "live status must extract bounded error prefix even when State event > 512 KiB"
        );

        // Start Turn B before collect_ready_watchers polls so read_bounded_turn_settlement runs!
        store.state(&target.id, Status::Running, None).unwrap();
        store
            .event(
                &target.id,
                EventKind::User {
                    text: "retry turn B".into(),
                    request_id: "oversized-err-b".into(),
                },
            )
            .unwrap();

        let mut cursor = (0.0, String::new());
        let (ready, _) =
            collect_ready_watchers(&store, &runs, &redactor, ("local", "本机"), &mut cursor)
                .unwrap();
        assert_eq!(ready.len(), 1);
        assert!(
            ready[0].summary_text.contains("当前轮次执行失败")
                && !ready[0].summary_text.contains("当前轮次已完成")
                && ready[0].summary_text.contains("FATAL_DEPLOY_EXIT_42:"),
            "oversized failed turn must report 执行失败 with bounded error prefix, got: {}",
            ready[0].summary_text
        );

        // 2. Atomic notice_id + events transaction: if inserting into `events` fails on the
        //    first local watcher delivery attempt, `peer_session_notices` MUST roll back too
        //    so the subsequent watcher retry delivers the notice instead of silently dropping it!
        let subscriber_atomic = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER fail_next_notice_event
                 BEFORE INSERT ON events
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated transient event write failure');
                 END;",
            )
            .unwrap();
        let failed_first = deliver_local_notice_idempotent(
            &store,
            &redactor,
            "local",
            &subscriber_atomic.id,
            &ready[0].caller,
            &ready[0].summary_text,
            (false, Some("watcher-atomic-1")),
        )
        .unwrap_err();
        assert_eq!(
            classify_delivery_error(None, &format!("{failed_first:#}")),
            WatcherDelivery::TransientFailure
        );
        assert!(store.db.is_autocommit());
        let dedup_count_after_fail: i64 = store
            .db
            .query_row(
                "SELECT COUNT(*) FROM peer_session_notices WHERE notice_id = 'watcher-atomic-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dedup_count_after_fail, 0,
            "failed event insertion must roll back peer_session_notices deduplication record"
        );
        assert_eq!(store.events(&subscriber_atomic.id, 0.0).unwrap().0.len(), 0);
        // Also verify nested SAVEPOINT rollback when called inside an outer BEGIN IMMEDIATE.
        store.db.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(
            deliver_local_notice_idempotent(
                &store,
                &redactor,
                "local",
                &subscriber_atomic.id,
                &ready[0].caller,
                &ready[0].summary_text,
                (false, Some("watcher-atomic-1")),
            )
            .is_err()
        );
        let dedup_in_outer: i64 = store
            .db
            .query_row(
                "SELECT COUNT(*) FROM peer_session_notices WHERE notice_id = 'watcher-atomic-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dedup_in_outer, 0);
        store.db.execute_batch("ROLLBACK").unwrap();

        store
            .db
            .execute_batch("DROP TRIGGER fail_next_notice_event;")
            .unwrap();
        deliver_local_notice_idempotent(
            &store,
            &redactor,
            "local",
            &subscriber_atomic.id,
            &ready[0].caller,
            &ready[0].summary_text,
            (false, Some("watcher-atomic-1")),
        )
        .unwrap();
        assert_eq!(
            store.events(&subscriber_atomic.id, 0.0).unwrap().0.len(),
            1,
            "retry after transient event write failure must deliver the watcher notice"
        );
        assert!(store.session(&subscriber_atomic.id).unwrap().unread);

        // 2b. Idempotent notice_id deduplicates watcher/event retries across lost bridge replies!
        let _ = deliver_local_notice_idempotent(
            &store,
            &redactor,
            "local",
            &subscriber.id,
            &ready[0].caller,
            &ready[0].summary_text,
            (false, Some("watcher-dedup-1")),
        )
        .unwrap();
        let _ = deliver_local_notice_idempotent(
            &store,
            &redactor,
            "local",
            &subscriber.id,
            &ready[0].caller,
            &ready[0].summary_text,
            (false, Some("watcher-dedup-1")),
        )
        .unwrap();
        assert_eq!(
            store.events(&subscriber.id, 0.0).unwrap().0.len(),
            1,
            "retrying the same notice_id must not append a duplicate Notice event"
        );

        // 3. Short SQLite busy budgets (1ms..60ms) under contention MUST always classify as
        //    timeout_message rather than leaking raw `database is locked` when SQLite's
        //    millisecond busy_timeout returns sub-millisecond early!
        let locker = rusqlite::Connection::open(&db_path).unwrap();
        locker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let liveness = CallerLiveness::none();
        for budget_ms in [1u64, 5, 17, 60] {
            let dl = tokio::time::Instant::now() + Duration::from_millis(budget_ms);
            let err = with_guarded_sqlite_write(
                &store,
                Some(dl),
                &liveness,
                "目标主机准入等待超时，通知未投递；请稍后重试",
                |_s| Ok(()),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("超时"),
                "budget {budget_ms}ms under SQLite lock must map to timeout error, got: {err:#}"
            );
        }
        locker.execute_batch("ROLLBACK;").unwrap();
    }
}
