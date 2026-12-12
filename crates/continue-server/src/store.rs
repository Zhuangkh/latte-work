//! SQLite is the source of truth for sessions and replayable presentation events.
use anyhow::{Context, Result, bail};
use continue_protocol::{
    BackgroundTask, BackgroundTaskUpdate, ContentEncoding, Effort, Event, EventKind, Project,
    ProviderSelection, RecentCursor, RecentSession, Session, Status, Subagent, SubagentStatus,
    SubagentUpdate,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

// Presentation reads keep every stored byte on disk and bound only what goes
// over the wire, measured as serialized JSON — control characters can inflate
// a payload sixfold through escaping. Polls always emit at least one event, so
// an oversized legacy row can never block the cursor; larger payloads stream
// on demand instead.
/// Serialized events up to this size ride whole in poll and history batches.
const WHOLE_EVENT_WIRE: usize = 512 * 1024;
/// Oversized tool payloads preview their leading bytes; the rest loads on click.
const PREVIEW_BYTES: usize = 64 * 1024;
/// Previews themselves stay under this serialized size, escape inflation included.
const PREVIEW_WIRE: usize = 192 * 1024;
/// Reply prose rides whole up to this serialized bound instead of previewing:
/// merged reply text cannot be re-associated with one sequence number.
const TEXT_WHOLE_WIRE: usize = continue_protocol::MAX_FRAME - 512 * 1024;
/// Full payloads stream in chunks whose serialized form stays frame-safe.
const CHUNK_RAW: usize = 512 * 1024;
const CHUNK_WIRE: usize = continue_protocol::MAX_FRAME - 768 * 1024;
/// Poll and history never read stored rows larger than this; bigger rows
/// preview through their byte length alone and stream on explicit request.
const ROW_READ_BYTES: i64 = 2 * 1024 * 1024;
const PRESENTATION_MARKER: &str = "…（内容过大，已截断）";

/// Exact proof that an admitted request never started a native Agent process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmedNotStarted {
    Enoent,
    E2big,
    CancelledBeforeLaunch,
}
impl ConfirmedNotStarted {
    fn as_str(self) -> &'static str {
        match self {
            Self::Enoent => "enoent",
            Self::E2big => "e2big",
            Self::CancelledBeforeLaunch => "cancelled_before_launch",
        }
    }
}

fn initial_prompt_title(text: &str, is_side_chat: bool) -> String {
    let visible = crate::predictions::visible_prompt(text);
    if is_side_chat {
        visible
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('>'))
            .or_else(|| {
                visible
                    .lines()
                    .map(|line| line.trim_start_matches('>').trim())
                    .find(|line| !line.is_empty())
            })
            .unwrap_or("侧边聊天")
            .chars()
            .take(48)
            .collect()
    } else if visible.trim().is_empty() {
        "新任务".into()
    } else {
        visible.chars().take(48).collect()
    }
}

fn legacy_initial_prompt_title(text: &str, is_side_chat: bool) -> String {
    if is_side_chat {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('>'))
            .unwrap_or(text.trim())
            .chars()
            .take(48)
            .collect()
    } else {
        text.chars().take(48).collect()
    }
}

/// The streamable payload of an event plus how a client should reassemble it:
/// `Text` chunks concatenate into displayable prose, `Json` must be parsed
/// once fully received.
fn presentation_payload(event: &EventKind) -> Result<(String, ContentEncoding)> {
    Ok(match event {
        EventKind::Text { text } | EventKind::Notice { text } => {
            (text.clone(), ContentEncoding::Text)
        }
        EventKind::ToolResult { content, .. } => match content {
            serde_json::Value::String(text) => (text.clone(), ContentEncoding::Text),
            other => (serde_json::to_string(other)?, ContentEncoding::Json),
        },
        other => (serde_json::to_string(other)?, ContentEncoding::Json),
    })
}

/// Keeps the leading `limit` payload bytes and marks the cut.
fn clip_head(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut head = text[..end].to_owned();
    head.push_str(PRESENTATION_MARKER);
    head
}

/// Builds the preview variant for an oversized payload; `size` discloses the
/// full payload length for kinds that degrade to a notice.
fn preview_event(event: &EventKind, head: String, size: usize) -> EventKind {
    match event {
        // Keep the leading bytes of oversized prose visible; the marker in
        // the clipped head already discloses the omission.
        EventKind::Text { .. } => EventKind::Text { text: head },
        EventKind::Notice { .. } => EventKind::Notice { text: head },
        EventKind::ToolResult {
            id: tool_id,
            is_error,
            ..
        } => EventKind::ToolResult {
            id: tool_id.clone(),
            content: serde_json::Value::String(head),
            is_error: *is_error,
        },
        _ => EventKind::Notice {
            text: format!("内容 {size} 字节超过展示上限，已省略；原始记录保留。"),
        },
    }
}

/// One parsed stream payload, shared by every chunk request for that event so
/// repeated chunks never re-read and re-parse the stored row.
struct CachedPayload {
    session: String,
    seq: i64,
    encoding: ContentEncoding,
    text: String,
}
#[derive(Default)]
struct PayloadCache {
    bytes: usize,
    entries: std::collections::VecDeque<std::sync::Arc<CachedPayload>>,
}
/// Cached stream payloads are bounded in total, so slicing stays cheap without
/// pinning unbounded memory.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const SUBAGENT_CURSOR_POS_BITS: u32 = 20;
const SUBAGENT_CURSOR_POS_MASK: usize = (1usize << SUBAGENT_CURSOR_POS_BITS) - 1;
const SUBAGENT_CURSOR_ID_MASK: u32 = 0x7FF;
const MAX_SUBAGENT_SNAPSHOTS: usize = 128;
const MAX_UNCLAIMED_SUBAGENT_SNAPSHOTS_PER_SESSION: usize = 4;

struct SubagentPageSnapshot {
    id: u32,
    session_id: String,
    claimed: bool,
    rowids: std::sync::Arc<[i64]>,
}

#[derive(Default)]
struct SubagentPageCache {
    next_id: u32,
    entries: std::collections::VecDeque<SubagentPageSnapshot>,
}

impl SubagentPageCache {
    fn insert(
        &mut self,
        session_id: &str,
        rowids: std::sync::Arc<[i64]>,
        min_id_after: u32,
        claimed: bool,
    ) -> u32 {
        if !claimed {
            let unclaimed = self
                .entries
                .iter()
                .filter(|entry| !entry.claimed && entry.session_id == session_id)
                .count();
            if unclaimed >= MAX_UNCLAIMED_SUBAGENT_SNAPSHOTS_PER_SESSION
                && let Some(idx) = self
                    .entries
                    .iter()
                    .position(|entry| !entry.claimed && entry.session_id == session_id)
            {
                self.entries.remove(idx);
            }
        }
        while self.entries.len() >= MAX_SUBAGENT_SNAPSHOTS {
            if let Some(idx) = self.entries.iter().position(|entry| !entry.claimed) {
                self.entries.remove(idx);
            } else {
                self.entries.pop_front();
            }
        }
        let base = if min_id_after > self.next_id && min_id_after < SUBAGENT_CURSOR_ID_MASK {
            min_id_after
        } else {
            self.next_id
        };
        let mut candidate = (base & SUBAGENT_CURSOR_ID_MASK) + 1;
        for _ in 0..=SUBAGENT_CURSOR_ID_MASK {
            if candidate == 0 || candidate > SUBAGENT_CURSOR_ID_MASK {
                candidate = 1;
            }
            if !self.entries.iter().any(|entry| entry.id == candidate) {
                break;
            }
            candidate = (candidate & SUBAGENT_CURSOR_ID_MASK) + 1;
        }
        self.next_id = candidate;
        self.entries.push_back(SubagentPageSnapshot {
            id: candidate,
            session_id: session_id.to_owned(),
            claimed,
            rowids,
        });
        candidate
    }

    fn claim(&mut self, id: u32, session_id: &str) -> Option<std::sync::Arc<[i64]>> {
        let idx = self
            .entries
            .iter()
            .position(|entry| entry.id == id && entry.session_id == session_id)?;
        let mut entry = self.entries.remove(idx)?;
        entry.claimed = true;
        let rowids = std::sync::Arc::clone(&entry.rowids);
        self.entries.push_back(entry);
        Some(rowids)
    }

    fn remove(&mut self, id: u32, session_id: &str) {
        if let Some(idx) = self
            .entries
            .iter()
            .position(|entry| entry.id == id && entry.session_id == session_id)
        {
            self.entries.remove(idx);
        }
    }
}

#[derive(Default)]
struct RuntimeDirtyLog {
    seq: u64,
    evicted_through: u64,
    entries: std::collections::VecDeque<(u64, String)>,
}

#[derive(Default)]
pub struct StateHub {
    latest_db_seq: std::sync::atomic::AtomicU64,
    runtime_seq: std::sync::atomic::AtomicU64,
    runtime_dirty: std::sync::Mutex<RuntimeDirtyLog>,
    pub notify: tokio::sync::Notify,
}

impl StateHub {
    pub fn current_watermarks(&self) -> (u64, u64) {
        (
            self.latest_db_seq.load(std::sync::atomic::Ordering::SeqCst),
            self.runtime_seq.load(std::sync::atomic::Ordering::Acquire),
        )
    }

    pub fn update_db_seq(&self, seq: u64) {
        let prev = self
            .latest_db_seq
            .fetch_max(seq, std::sync::atomic::Ordering::SeqCst);
        if seq > prev {
            self.notify.notify_waiters();
        }
    }

    pub fn bump_runtime(&self, session_id: &str) {
        {
            let mut guard = match self.runtime_dirty.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let next = guard.seq.saturating_add(1);
            guard.seq = next;
            guard.entries.push_back((next, session_id.to_owned()));
            while guard.entries.len() > 256 {
                if let Some((evicted_seq, _)) = guard.entries.pop_front() {
                    guard.evicted_through = guard.evicted_through.max(evicted_seq);
                }
            }
            // Publish the atomic watermark only after the dirty entry is committed
            // under the same mutex so readers never acknowledge an unpublished seq.
            self.runtime_seq
                .store(next, std::sync::atomic::Ordering::Release);
        }
        self.notify.notify_waiters();
    }

    pub fn runtime_changed_since(&self, after_rt_seq: u64) -> Option<(u64, Vec<String>)> {
        let guard = match self.runtime_dirty.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let current_rt = guard.seq;
        if after_rt_seq > current_rt || after_rt_seq < guard.evicted_through {
            return None;
        }
        if after_rt_seq == current_rt {
            return Some((current_rt, Vec::new()));
        }
        let mut ids = Vec::new();
        for (seq, sid) in &guard.entries {
            if *seq > after_rt_seq && !ids.contains(sid) {
                ids.push(sid.clone());
            }
        }
        Some((current_rt, ids))
    }
}

pub struct Store {
    pub(crate) db: Connection,
    pub(crate) db_path: std::path::PathBuf,
    pub(crate) snapshot_dir: std::path::PathBuf,
    content_cache: std::sync::Arc<std::sync::Mutex<PayloadCache>>,
    subagent_pages: std::sync::Arc<std::sync::Mutex<SubagentPageCache>>,
    state_hub: std::sync::Arc<StateHub>,
    shared_read_pool: std::sync::Mutex<std::sync::Weak<ReadPool>>,
}

/// Concurrent read-only WAL connection pool isolated from the writer mutex and Tokio workers.
pub struct ReadPool {
    path: std::path::PathBuf,
    snapshot_dir: std::path::PathBuf,
    content_cache: std::sync::Arc<std::sync::Mutex<PayloadCache>>,
    subagent_pages: std::sync::Arc<std::sync::Mutex<SubagentPageCache>>,
    state_hub: std::sync::Arc<StateHub>,
    connections: std::sync::Mutex<Vec<Store>>,
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    capacity: usize,
}

impl ReadPool {
    /// Execute a read-only query closure on an independent WAL connection inside `spawn_blocking`.
    pub async fn read<T, F>(self: &std::sync::Arc<Self>, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T> + Send + 'static,
    {
        let wait_started = std::time::Instant::now();
        // Hold an owned permit inside `spawn_blocking` so cancelling the awaiting task
        // never releases the slot before the blocking SQLite query finishes and returns
        // its connection to the pool.
        let permit = std::sync::Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("只读数据库池已关闭"))?;
        let pool = std::sync::Arc::clone(self);
        let result = tokio::task::spawn_blocking(move || {
            struct ReaderLease {
                pool: std::sync::Arc<ReadPool>,
                store: Option<Store>,
                _permit: tokio::sync::OwnedSemaphorePermit,
            }
            impl Drop for ReaderLease {
                fn drop(&mut self) {
                    if let Some(store) = self.store.take() {
                        if !store.db.is_autocommit() {
                            let _ = store.db.execute_batch("ROLLBACK;");
                        }
                        let mut list = match self.pool.connections.lock() {
                            Ok(list) => list,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        if list.len() < self.pool.capacity {
                            list.push(store);
                        }
                    }
                    // `_permit` drops after `Drop::drop` returns, strictly after
                    // `store` is returned to `pool.connections`.
                }
            }

            let reader = match pool.connections.lock() {
                Ok(mut list) => list.pop(),
                Err(poisoned) => poisoned.into_inner().pop(),
            };
            let store = match reader {
                Some(store) => store,
                None => Store::open_reader(
                    &pool.path,
                    &pool.snapshot_dir,
                    std::sync::Arc::clone(&pool.content_cache),
                    std::sync::Arc::clone(&pool.subagent_pages),
                    std::sync::Arc::clone(&pool.state_hub),
                )?,
            };
            let lease = ReaderLease {
                pool,
                store: Some(store),
                _permit: permit,
            };
            let store = lease.store.as_ref().expect("leased reader");
            let exec_started = std::time::Instant::now();
            let out = store
                .db
                .execute_batch("BEGIN DEFERRED;")
                .map_err(Into::into)
                .and_then(|()| {
                    let res = f(store);
                    if res.is_ok() && !store.db.is_autocommit() {
                        let _ = store.db.execute_batch("COMMIT;");
                    }
                    res
                });
            let exec_ms = exec_started.elapsed().as_millis() as u64;
            if exec_ms >= 500 {
                tracing::warn!(
                    target: "continue_server::db_read",
                    exec_ms = exec_ms,
                    ok = out.is_ok(),
                    "slow read-pool SQLite query observed"
                );
            }
            drop(lease);
            out
        })
        .await
        .context("只读数据库工作线程异常")?;
        let wait_ms = wait_started.elapsed().as_millis() as u64;
        if wait_ms >= 1_000 {
            tracing::warn!(
                target: "continue_server::db_read",
                total_ms = wait_ms,
                "slow read-pool round-trip observed"
            );
        }
        result
    }
}
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}
pub struct PreparedProjectUpdate {
    pub project: Project,
    pub path_changed: bool,
    pub session_ids: Vec<String>,
    pub reclaim_hidden_project_id: Option<String>,
}

impl Store {
    #[cfg(windows)]
    pub fn windows_undo_stores(&self) -> Result<Vec<crate::managed_recovery::Registration>> {
        let mut statement = self.db.prepare("SELECT substr(store_id,1,257),substr(project_path,1,32769),substr(data,1,65537) FROM windows_undo_stores LIMIT 1001")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() > 1000 {
            bail!("Undo store registry exceeds the capture limit");
        }
        rows.into_iter()
            .map(|(store_id, project_path, data)| {
                if store_id.len() > 256 || project_path.len() > 32768 || data.len() > 64 * 1024 {
                    bail!("Undo registration exceeds the limit");
                }
                let record: crate::managed_recovery::Registration = serde_json::from_str(&data)?;
                if store_id != record.store_uuid || Path::new(&project_path) != record.project_path
                {
                    bail!("Undo registry keys do not match the registered identities");
                }
                Ok(record)
            })
            .collect()
    }
    #[cfg(windows)]
    pub fn register_windows_undo_store(
        &mut self,
        record: &crate::managed_recovery::Registration,
    ) -> Result<()> {
        let transaction = self.db.transaction()?;
        transaction.execute(
            "INSERT INTO windows_undo_stores(store_id,project_path,data) VALUES(?1,?2,?3)",
            params![
                record.store_uuid,
                record
                    .project_path
                    .to_str()
                    .context("project path is not UTF-8")?,
                serde_json::to_string(record)?
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }
    #[cfg(test)]
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_options(path, false)
    }

    pub fn open_with_options(path: &Path, defer_gc: bool) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=1000; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=134217728; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;
        CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE);
        CREATE TABLE IF NOT EXISTS project_former_paths(project_id TEXT NOT NULL REFERENCES projects(id), path TEXT NOT NULL, updated_at REAL NOT NULL, PRIMARY KEY(project_id, path));
        CREATE TABLE IF NOT EXISTS hidden_projects(project_id TEXT PRIMARY KEY REFERENCES projects(id));
        CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id), data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS unconfirmed_agent_closes(session_id TEXT PRIMARY KEY REFERENCES sessions(id), reason TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS unconfirmed_background_writes(session_id TEXT PRIMARY KEY REFERENCES sessions(id), reason TEXT NOT NULL, close_id TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS side_chats(parent_id TEXT NOT NULL REFERENCES sessions(id), session_id TEXT PRIMARY KEY REFERENCES sessions(id), parent_native_id TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS side_launch_writes(id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), start_seq INTEGER NOT NULL, verified_end INTEGER);
        CREATE INDEX IF NOT EXISTS side_launch_writes_session ON side_launch_writes(session_id);
        CREATE TABLE IF NOT EXISTS native_title_secrets(session_id TEXT NOT NULL REFERENCES sessions(id), native_id TEXT NOT NULL, secret_hash BLOB NOT NULL, secret_bytes INTEGER NOT NULL, PRIMARY KEY(session_id,native_id,secret_hash));
        CREATE TABLE IF NOT EXISTS native_session_contexts(session_id TEXT NOT NULL REFERENCES sessions(id), native_id TEXT NOT NULL, fingerprint TEXT, environment_proof TEXT, PRIMARY KEY(session_id,native_id));
        CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id), at REAL NOT NULL, data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS subagents(session_id TEXT NOT NULL REFERENCES sessions(id), id TEXT NOT NULL, native_id TEXT NOT NULL, tool_use_id TEXT, active INTEGER NOT NULL, at REAL NOT NULL, data TEXT NOT NULL, PRIMARY KEY(session_id,id));
        CREATE INDEX IF NOT EXISTS subagents_session ON subagents(session_id,active,at);
        CREATE INDEX IF NOT EXISTS subagents_native ON subagents(session_id,native_id);
        CREATE INDEX IF NOT EXISTS subagents_tool ON subagents(session_id,tool_use_id);
        CREATE TABLE IF NOT EXISTS subagent_events(seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, task_id TEXT NOT NULL, at REAL NOT NULL, data TEXT NOT NULL, truncated INTEGER NOT NULL DEFAULT 0, FOREIGN KEY(session_id,task_id) REFERENCES subagents(session_id,id));
        CREATE INDEX IF NOT EXISTS subagent_events_task ON subagent_events(session_id,task_id,seq);
        CREATE TABLE IF NOT EXISTS subagent_history(session_id TEXT NOT NULL,task_id TEXT NOT NULL,source TEXT NOT NULL,seq REAL NOT NULL,at REAL NOT NULL,data TEXT NOT NULL,PRIMARY KEY(session_id,task_id,source,seq),FOREIGN KEY(session_id,task_id) REFERENCES subagents(session_id,id));
        CREATE TABLE IF NOT EXISTS subagent_history_sources(session_id TEXT NOT NULL,task_id TEXT NOT NULL,cursor TEXT NOT NULL,PRIMARY KEY(session_id,task_id),FOREIGN KEY(session_id,task_id) REFERENCES subagents(session_id,id));
        CREATE TABLE IF NOT EXISTS subagent_native_transcripts(session_id TEXT NOT NULL,task_id TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(session_id,task_id),FOREIGN KEY(session_id,task_id) REFERENCES subagents(session_id,id));
        CREATE TABLE IF NOT EXISTS background_tasks(session_id TEXT NOT NULL REFERENCES sessions(id), id TEXT NOT NULL, native_id TEXT NOT NULL, tool_use_id TEXT, active INTEGER NOT NULL, at REAL NOT NULL, data TEXT NOT NULL, PRIMARY KEY(session_id,id));
        CREATE INDEX IF NOT EXISTS background_tasks_session ON background_tasks(session_id,active,at);
        CREATE INDEX IF NOT EXISTS background_tasks_tool ON background_tasks(session_id,tool_use_id);
        CREATE INDEX IF NOT EXISTS events_session ON events(session_id,seq);
        CREATE TABLE IF NOT EXISTS turn_changes(session_id TEXT NOT NULL REFERENCES sessions(id), request_id TEXT NOT NULL REFERENCES requests(id), baseline TEXT, data TEXT, PRIMARY KEY(session_id,request_id));
        CREATE TABLE IF NOT EXISTS windows_undo_stores(store_id TEXT PRIMARY KEY, project_path TEXT NOT NULL UNIQUE, data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS task_baselines(session_id TEXT PRIMARY KEY REFERENCES sessions(id), data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS task_sources(session_id TEXT NOT NULL REFERENCES sessions(id), id TEXT NOT NULL, data TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(session_id,id));
        CREATE TABLE IF NOT EXISTS observed_tools(session_id TEXT NOT NULL REFERENCES sessions(id), id TEXT NOT NULL, PRIMARY KEY(session_id,id));
        CREATE TABLE IF NOT EXISTS reference_access(project_id TEXT NOT NULL REFERENCES projects(id), path TEXT NOT NULL, directory INTEGER NOT NULL, PRIMARY KEY(project_id,path));
        CREATE TABLE IF NOT EXISTS peer_session_snapshots(host_id TEXT NOT NULL, session_id TEXT NOT NULL, host_name TEXT NOT NULL, updated_at REAL NOT NULL, captured_at REAL NOT NULL, data TEXT NOT NULL, PRIMARY KEY(host_id,session_id));
        CREATE INDEX IF NOT EXISTS peer_session_snapshots_captured ON peer_session_snapshots(captured_at DESC);
        CREATE TABLE IF NOT EXISTS inter_session_turns(request_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, from_host_id TEXT NOT NULL, from_session_id TEXT NOT NULL, from_title TEXT NOT NULL, hop INTEGER NOT NULL, created_at REAL NOT NULL);
        CREATE INDEX IF NOT EXISTS inter_session_turns_session ON inter_session_turns(session_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS peer_session_grants(local_session_id TEXT NOT NULL, peer_host_id TEXT NOT NULL, peer_session_id TEXT NOT NULL, updated_at REAL NOT NULL, confirmed INTEGER NOT NULL DEFAULT 1, provisional_count INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(local_session_id, peer_host_id, peer_session_id));
        CREATE TABLE IF NOT EXISTS peer_session_grant_cursors(session_id TEXT PRIMARY KEY, last_seq INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS peer_session_notices(notice_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, created_at REAL NOT NULL);
        CREATE INDEX IF NOT EXISTS peer_session_notices_created ON peer_session_notices(created_at ASC);
        CREATE TABLE IF NOT EXISTS peer_session_watchers(id TEXT PRIMARY KEY, target_session_id TEXT NOT NULL, subscriber_host_id TEXT NOT NULL, subscriber_host_name TEXT NOT NULL, subscriber_session_id TEXT NOT NULL, subscriber_title TEXT NOT NULL, mode TEXT NOT NULL, note TEXT, hop INTEGER NOT NULL, baseline_turns INTEGER NOT NULL, target_user_seq INTEGER, after_event_seq INTEGER, retries INTEGER NOT NULL DEFAULT 0, next_retry_at REAL NOT NULL DEFAULT 0, settled_at REAL, settled_summary TEXT, settled_title TEXT, created_at REAL NOT NULL, UNIQUE(target_session_id, subscriber_host_id, subscriber_session_id));
        CREATE INDEX IF NOT EXISTS peer_session_watchers_scan ON peer_session_watchers(created_at ASC, id ASC);
        CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY,session_id TEXT NOT NULL,text TEXT NOT NULL);")?;
        let migration =
            rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate)?;
        migration.execute_batch(
            "DROP TRIGGER IF EXISTS trg_sessions_after_insert;
             DROP TRIGGER IF EXISTS trg_sessions_after_update;
             DROP TRIGGER IF EXISTS trg_sessions_after_delete;
             DROP TRIGGER IF EXISTS trg_events_after_insert;
             DROP TRIGGER IF EXISTS trg_events_after_update;
             DROP TRIGGER IF EXISTS trg_events_after_delete;
             DROP TRIGGER IF EXISTS trg_unconfirmed_closes_insert;
             DROP TRIGGER IF EXISTS trg_unconfirmed_closes_delete;
             DROP TRIGGER IF EXISTS trg_unconfirmed_bg_insert;
             DROP TRIGGER IF EXISTS trg_unconfirmed_bg_delete;
             DROP TRIGGER IF EXISTS trg_side_launch_writes_change;
             DROP TRIGGER IF EXISTS trg_side_launch_writes_update;",
        )?;
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('native_session_contexts') WHERE name='environment_proof')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE native_session_contexts ADD COLUMN environment_proof TEXT",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_grants') WHERE name='confirmed')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_grants ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_grants') WHERE name='provisional_count')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_grants ADD COLUMN provisional_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='next_retry_at')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN next_retry_at REAL NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='settled_at')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN settled_at REAL",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='settled_summary')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN settled_summary TEXT",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='settled_title')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN settled_title TEXT",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='target_user_seq')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN target_user_seq INTEGER",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_session_watchers') WHERE name='after_event_seq')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE peer_session_watchers ADD COLUMN after_event_seq INTEGER",
                [],
            )?;
        }
        let legacy_side_chat = migration.query_row(
            "SELECT pk FROM pragma_table_info('side_chats') WHERE name='parent_id'",
            [],
            |row| row.get::<_, u32>(0),
        )? != 0;
        if legacy_side_chat {
            migration.execute_batch("ALTER TABLE side_chats RENAME TO side_chats_legacy;
                CREATE TABLE side_chats(parent_id TEXT NOT NULL REFERENCES sessions(id), session_id TEXT PRIMARY KEY REFERENCES sessions(id), parent_native_id TEXT NOT NULL);
                INSERT INTO side_chats SELECT parent_id,session_id,parent_native_id FROM side_chats_legacy;
                DROP TABLE side_chats_legacy;")?;
        }
        migration.execute_batch("CREATE INDEX IF NOT EXISTS side_chats_parent ON side_chats(parent_id);
        CREATE INDEX IF NOT EXISTS events_turn_starts ON events(session_id,seq ASC) WHERE json_extract(data,'$.kind') IN ('user','queued_message_sent');
        CREATE INDEX IF NOT EXISTS events_session_control ON events(session_id,json_extract(data,'$.kind'),seq DESC) WHERE json_extract(data,'$.kind') IN ('progress','approval','approval_resolved','question','question_resolved','state');
        CREATE INDEX IF NOT EXISTS events_recent_activity_v2 ON events(session_id,seq DESC) WHERE json_extract(data,'$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent');
        CREATE INDEX IF NOT EXISTS events_workdir_tool_calls ON events(session_id,seq DESC) WHERE json_extract(data,'$.kind')='tool' AND lower(COALESCE(json_extract(data,'$.name'),'')) NOT IN ('read','glob','grep','ls','webfetch','websearch','todowrite','todoread','skill','askuserquestion','taskoutput','taskstop');
        CREATE INDEX IF NOT EXISTS events_workdir_tool_results ON events(session_id,json_extract(data,'$.id'),seq ASC,COALESCE(json_extract(data,'$.is_error'),0)) WHERE json_extract(data,'$.kind')='tool_result';
        DROP INDEX IF EXISTS events_workdir_tools;
        DROP INDEX IF EXISTS events_recent_activity;")?;
        let columns = migration
            .prepare("PRAGMA table_info(requests)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|name| name == "model") {
            migration.execute("ALTER TABLE requests ADD COLUMN model TEXT", [])?;
        }
        if !columns.iter().any(|name| name == "effort") {
            migration.execute("ALTER TABLE requests ADD COLUMN effort TEXT", [])?;
        }
        if !columns.iter().any(|name| name == "provider_fingerprint") {
            migration.execute(
                "ALTER TABLE requests ADD COLUMN provider_fingerprint TEXT",
                [],
            )?;
        }
        if !columns.iter().any(|name| name == "permission_mode") {
            migration.execute("ALTER TABLE requests ADD COLUMN permission_mode TEXT", [])?;
        }
        if !columns.iter().any(|name| name == "confirmed_not_started") {
            migration.execute(
                "ALTER TABLE requests ADD COLUMN confirmed_not_started TEXT",
                [],
            )?;
        }
        if !columns.iter().any(|name| name == "side_write_start") {
            migration.execute(
                "ALTER TABLE requests ADD COLUMN side_write_start INTEGER",
                [],
            )?;
        }
        if !columns.iter().any(|name| name == "side_write_end") {
            migration.execute("ALTER TABLE requests ADD COLUMN side_write_end INTEGER", [])?;
        }
        if !columns.iter().any(|name| name == "side_write_verified_end") {
            migration.execute(
                "ALTER TABLE requests ADD COLUMN side_write_verified_end INTEGER",
                [],
            )?;
        }
        // Older versions can still write inferred side_write_end values after a
        // downgrade. Only zero (never started) and verified ends carry evidence.
        migration.execute_batch(
            "DROP INDEX IF EXISTS unverified_side_writes_v2;
             CREATE INDEX IF NOT EXISTS unverified_side_writes ON requests(session_id)
             WHERE permission_mode IS NOT NULL AND side_write_end IS NOT 0 AND side_write_verified_end IS NULL;",
        )?;
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('unconfirmed_agent_closes') WHERE name='close_id')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute("ALTER TABLE unconfirmed_agent_closes ADD COLUMN close_id TEXT", [])?;
        }
        // Also assign IDs to records created after rolling back to an old Server.
        migration.execute("UPDATE unconfirmed_agent_closes SET close_id=lower(hex(randomblob(16))) WHERE close_id IS NULL", [])?;
        migration.execute_batch(
            "CREATE TABLE IF NOT EXISTS unconfirmed_background_writes(
                session_id TEXT PRIMARY KEY REFERENCES sessions(id),
                reason TEXT NOT NULL,
                close_id TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS unconfirmed_write_windows(
                close_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                start_seq INTEGER NOT NULL,
                verified_end INTEGER
            );
            CREATE INDEX IF NOT EXISTS unconfirmed_write_windows_session
                ON unconfirmed_write_windows(session_id, verified_end);
            INSERT OR IGNORE INTO unconfirmed_write_windows(close_id, session_id, start_seq, verified_end)
                SELECT close_id, session_id, 0, NULL FROM unconfirmed_agent_closes WHERE close_id IS NOT NULL;
            INSERT OR IGNORE INTO unconfirmed_write_windows(close_id, session_id, start_seq, verified_end)
                SELECT close_id, session_id, 0, NULL FROM unconfirmed_background_writes;
            CREATE INDEX IF NOT EXISTS requests_session_provider ON requests(session_id,provider_fingerprint);
            CREATE INDEX IF NOT EXISTS sessions_project_idx ON sessions(project_id);
            CREATE INDEX IF NOT EXISTS sessions_status_expr ON sessions(json_extract(data, '$.status'));
            CREATE INDEX IF NOT EXISTS sessions_pinned_expr ON sessions(json_extract(data, '$.pinned_at') DESC)
                WHERE json_extract(data, '$.pinned_at') IS NOT NULL
                  AND COALESCE(json_extract(data, '$.archived'), 0) = 0;
            CREATE TABLE IF NOT EXISTS state_seq_counter(
                id INTEGER PRIMARY KEY CHECK (id = 1),
                seq INTEGER NOT NULL
            );
            INSERT OR IGNORE INTO state_seq_counter(id, seq) VALUES (1, 1);
            UPDATE state_seq_counter SET seq = MAX(seq, 1) WHERE id = 1;
            CREATE TABLE IF NOT EXISTS session_activity(
                session_id TEXT PRIMARY KEY REFERENCES sessions(id),
                updated_at REAL NOT NULL,
                has_activity INTEGER NOT NULL DEFAULT 0,
                last_event_seq INTEGER NOT NULL DEFAULT 0,
                state_seq INTEGER NOT NULL DEFAULT 0,
                meta_seq INTEGER NOT NULL DEFAULT 0,
                unread_seq INTEGER NOT NULL DEFAULT 0,
                background_unread_seq INTEGER NOT NULL DEFAULT 0
            );",
        )?;
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session_activity') WHERE name='has_activity')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE session_activity ADD COLUMN has_activity INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session_activity') WHERE name='meta_seq')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE session_activity ADD COLUMN meta_seq INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session_activity') WHERE name='unread_seq')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE session_activity ADD COLUMN unread_seq INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session_activity') WHERE name='background_unread_seq')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            migration.execute(
                "ALTER TABLE session_activity ADD COLUMN background_unread_seq INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        migration.execute_batch(
            "CREATE INDEX IF NOT EXISTS session_activity_recent
                ON session_activity(updated_at DESC, session_id DESC);
            CREATE INDEX IF NOT EXISTS session_activity_state_seq
                ON session_activity(state_seq);
            DELETE FROM session_activity WHERE session_id NOT IN (SELECT id FROM sessions);
            INSERT INTO session_activity(session_id, updated_at, has_activity, last_event_seq, state_seq, meta_seq, unread_seq)
                SELECT
                    s.id,
                    COALESCE(
                        (SELECT e.at FROM events e WHERE e.session_id = s.id
                         AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                         ORDER BY e.seq DESC LIMIT 1),
                        CAST(json_extract(s.data, '$.created_at') AS REAL),
                        0.0
                    ),
                    CASE WHEN EXISTS(
                        SELECT 1 FROM events e WHERE e.session_id = s.id
                        AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                    ) THEN 1 ELSE 0 END,
                    COALESCE((SELECT MAX(e2.seq) FROM events e2 WHERE e2.session_id = s.id), 0),
                    0,
                    0,
                    CASE WHEN COALESCE(json_extract(s.data, '$.unread'), 0) = 1
                         THEN (SELECT seq FROM state_seq_counter WHERE id = 1)
                         ELSE 0 END
                FROM sessions s
                WHERE true
                ON CONFLICT(session_id) DO UPDATE SET
                    updated_at = excluded.updated_at,
                    has_activity = excluded.has_activity,
                    last_event_seq = excluded.last_event_seq;
            UPDATE session_activity
            SET unread_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
            WHERE unread_seq = 0
              AND session_id IN (
                  SELECT id FROM sessions
                  WHERE COALESCE(json_extract(data, '$.unread'), 0) = 1
              );
            DROP TRIGGER IF EXISTS trg_sessions_after_insert;
            DROP TRIGGER IF EXISTS trg_sessions_after_update;
            DROP TRIGGER IF EXISTS trg_sessions_after_delete;
            DROP TRIGGER IF EXISTS trg_events_after_insert;
            DROP TRIGGER IF EXISTS trg_events_after_update;
            DROP TRIGGER IF EXISTS trg_events_after_delete;
            DROP TRIGGER IF EXISTS trg_unconfirmed_closes_insert;
            DROP TRIGGER IF EXISTS trg_unconfirmed_closes_delete;
            DROP TRIGGER IF EXISTS trg_unconfirmed_bg_insert;
            DROP TRIGGER IF EXISTS trg_unconfirmed_bg_delete;
            DROP TRIGGER IF EXISTS trg_side_launch_writes_change;
            DROP TRIGGER IF EXISTS trg_side_launch_writes_update;
            CREATE TRIGGER trg_sessions_after_insert AFTER INSERT ON sessions
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                INSERT INTO session_activity(session_id, updated_at, has_activity, last_event_seq, state_seq, meta_seq, unread_seq)
                VALUES (
                    NEW.id,
                    COALESCE(CAST(json_extract(NEW.data, '$.created_at') AS REAL), 0.0),
                    0,
                    0,
                    (SELECT seq FROM state_seq_counter WHERE id = 1),
                    (SELECT seq FROM state_seq_counter WHERE id = 1),
                    CASE WHEN COALESCE(json_extract(NEW.data, '$.unread'), 0) = 1
                         THEN (SELECT seq FROM state_seq_counter WHERE id = 1)
                         ELSE 0 END
                )
                ON CONFLICT(session_id) DO UPDATE SET
                    updated_at = CASE WHEN session_activity.has_activity = 0 THEN excluded.updated_at ELSE session_activity.updated_at END,
                    state_seq = excluded.state_seq,
                    meta_seq = excluded.meta_seq,
                    unread_seq = excluded.unread_seq;
            END;
            CREATE TRIGGER trg_sessions_after_update AFTER UPDATE ON sessions
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                INSERT INTO session_activity(session_id, updated_at, has_activity, last_event_seq, state_seq, meta_seq)
                VALUES (
                    NEW.id,
                    COALESCE(CAST(json_extract(NEW.data, '$.created_at') AS REAL), 0.0),
                    0,
                    0,
                    (SELECT seq FROM state_seq_counter WHERE id = 1),
                    (SELECT seq FROM state_seq_counter WHERE id = 1)
                )
                ON CONFLICT(session_id) DO UPDATE SET
                    updated_at = CASE WHEN session_activity.has_activity = 0 THEN excluded.updated_at ELSE session_activity.updated_at END,
                    state_seq = excluded.state_seq,
                    meta_seq = CASE
                        WHEN OLD.project_id IS NOT NEW.project_id
                          OR json_extract(OLD.data, '$.title') IS NOT json_extract(NEW.data, '$.title')
                          OR json_extract(OLD.data, '$.custom_title') IS NOT json_extract(NEW.data, '$.custom_title')
                          OR json_extract(OLD.data, '$.model') IS NOT json_extract(NEW.data, '$.model')
                          OR json_extract(OLD.data, '$.effort') IS NOT json_extract(NEW.data, '$.effort')
                          OR json_extract(OLD.data, '$.permission_mode') IS NOT json_extract(NEW.data, '$.permission_mode')
                          OR json_extract(OLD.data, '$.pinned_at') IS NOT json_extract(NEW.data, '$.pinned_at')
                          OR json_extract(OLD.data, '$.archived') IS NOT json_extract(NEW.data, '$.archived')
                          OR json_extract(OLD.data, '$.parent_session_id') IS NOT json_extract(NEW.data, '$.parent_session_id')
                          OR (
                              json_extract(OLD.data, '$.status') IS NOT json_extract(NEW.data, '$.status')
                              AND json_extract(NEW.data, '$.status') IN ('running', 'waiting', 'completed', 'failed')
                          )
                        THEN excluded.state_seq
                        ELSE session_activity.meta_seq
                    END,
                    unread_seq = CASE
                        WHEN COALESCE(json_extract(NEW.data, '$.unread'), 0) = 1
                         AND (
                             COALESCE(json_extract(OLD.data, '$.unread'), 0) = 0
                             OR (
                                 json_extract(OLD.data, '$.status') IN ('running', 'waiting')
                                 AND json_extract(NEW.data, '$.status') IN ('completed', 'failed', 'stopped')
                             )
                         )
                        THEN excluded.state_seq
                        ELSE session_activity.unread_seq
                    END;
                UPDATE session_activity
                SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id IN (SELECT parent_id FROM side_chats WHERE session_id = NEW.id);
            END;
            CREATE TRIGGER trg_sessions_after_delete AFTER DELETE ON sessions
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                DELETE FROM session_activity WHERE session_id = OLD.id;
            END;
            CREATE TRIGGER trg_events_after_insert AFTER INSERT ON events
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity
                SET updated_at = CASE
                        WHEN json_extract(NEW.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                        THEN NEW.at
                        ELSE updated_at
                    END,
                    has_activity = CASE
                        WHEN json_extract(NEW.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                        THEN 1
                        ELSE has_activity
                    END,
                    last_event_seq = NEW.seq,
                    state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;
            CREATE TRIGGER trg_events_after_update AFTER UPDATE ON events
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity
                SET updated_at = COALESCE(
                        (SELECT e.at FROM events e WHERE e.session_id = NEW.session_id
                         AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                         ORDER BY e.seq DESC LIMIT 1),
                        (SELECT CAST(json_extract(s.data, '$.created_at') AS REAL) FROM sessions s WHERE s.id = NEW.session_id),
                        0.0
                    ),
                    has_activity = CASE WHEN EXISTS(
                        SELECT 1 FROM events e WHERE e.session_id = NEW.session_id
                        AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                    ) THEN 1 ELSE 0 END,
                    last_event_seq = COALESCE((SELECT MAX(e2.seq) FROM events e2 WHERE e2.session_id = NEW.session_id), 0),
                    state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;
            CREATE TRIGGER trg_events_after_delete AFTER DELETE ON events
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity
                SET updated_at = COALESCE(
                        (SELECT e.at FROM events e WHERE e.session_id = OLD.session_id
                         AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                         ORDER BY e.seq DESC LIMIT 1),
                        (SELECT CAST(json_extract(s.data, '$.created_at') AS REAL) FROM sessions s WHERE s.id = OLD.session_id),
                        0.0
                    ),
                    has_activity = CASE WHEN EXISTS(
                        SELECT 1 FROM events e WHERE e.session_id = OLD.session_id
                        AND json_extract(e.data, '$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                    ) THEN 1 ELSE 0 END,
                    last_event_seq = COALESCE((SELECT MAX(e2.seq) FROM events e2 WHERE e2.session_id = OLD.session_id), 0),
                    state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = OLD.session_id;
            END;
            CREATE TRIGGER trg_unconfirmed_closes_insert AFTER INSERT ON unconfirmed_agent_closes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;
            CREATE TRIGGER trg_unconfirmed_closes_delete AFTER DELETE ON unconfirmed_agent_closes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = OLD.session_id;
            END;
            CREATE TRIGGER trg_unconfirmed_bg_insert AFTER INSERT ON unconfirmed_background_writes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;
            CREATE TRIGGER trg_unconfirmed_bg_delete AFTER DELETE ON unconfirmed_background_writes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = OLD.session_id;
            END;
            CREATE TRIGGER trg_side_launch_writes_change AFTER INSERT ON side_launch_writes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;
            CREATE TRIGGER trg_side_launch_writes_update AFTER UPDATE ON side_launch_writes
            BEGIN
                UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1;
                UPDATE session_activity SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                WHERE session_id = NEW.session_id;
            END;",
        )?;
        migration.commit()?;
        crate::message_queue::initialize(&db)?;
        let snapshot_dir = crate::snapshot_storage::prepare(&path.with_extension("snapshots"))?;
        crate::snapshot_migration::migrate(&db, &snapshot_dir)?;
        let store = Self {
            db,
            db_path: path.to_path_buf(),
            snapshot_dir,
            content_cache: std::sync::Arc::default(),
            subagent_pages: std::sync::Arc::default(),
            state_hub: std::sync::Arc::default(),
            shared_read_pool: std::sync::Mutex::new(std::sync::Weak::new()),
        };
        let forwarded = store
            .db
            .prepare("SELECT DISTINCT session_id FROM message_queue WHERE status='forwarded'")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in forwarded {
            store.uncertain_forwarded(&id)?;
            store.pause_queue(&id, Some("后台已重启，请核对已发送的消息"))?;
        }
        // Native child processes cannot survive a daemon restart, even if the main
        // turn had already completed while background work continued.
        let child_sessions = store
            .db
            .prepare(
                "SELECT DISTINCT session_id FROM subagents WHERE active=1
                 UNION
                 SELECT DISTINCT session_id FROM background_tasks WHERE active=1",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in child_sessions {
            store.end_subagents(&id, SubagentStatus::Unknown)?;
        }
        let pending = store
            .db
            .prepare("SELECT session_id,request_id FROM turn_changes WHERE baseline IS NOT NULL")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, request_id) in pending {
            let summary = continue_protocol::ChangeSummary {
                total_files: None,
                next_offset: None,
                offset: None,
                entries: vec![],
                added: 0,
                removed: 0,
                binary_files: 0,
                truncated: false,
                baseline_at: None,
                unavailable: Some("Server 已重启，此轮结束时的文件快照未知；请核对工作区。".into()),
                rev: None,
                unchanged: None,
            };
            store.event(
                &id,
                EventKind::TurnChanges {
                    changes: continue_protocol::TurnChanges {
                        request_id: request_id.clone(),
                        summary,
                        interrupted: true,
                        background_pending: false,
                        undo: continue_protocol::TurnUndoStatus::Unknown,
                        undo_unavailable: None,
                    },
                },
            )?;
            store.db.execute(
                "UPDATE turn_changes SET baseline=NULL WHERE session_id=?1 AND request_id=?2",
                params![id, request_id],
            )?;
        }
        let interrupted = store.all_sessions()?;
        for mut session in interrupted.into_iter().filter(|s| s.status.active()) {
            tracing::warn!(
                target: "continue_server::store",
                session_id = %session.id,
                previous_status = ?session.status,
                "active session marked Unknown after server restart"
            );
            session.status = Status::Unknown;
            store.save(&session)?;
            store.event(
                &session.id,
                EventKind::State {
                    status: Status::Unknown,
                    message: Some("Server 已重启，先前执行结果未知；请核对文件后继续。".into()),
                },
            )?;
        }
        if !defer_gc && let Err(error) = store.collect_snapshot_garbage(None) {
            tracing::warn!(
                target: "continue_server::store",
                "snapshot garbage collection skipped: {error:#}"
            );
        }
        if let Err(error) = store.backfill_title_requested() {
            tracing::warn!(
                target: "continue_server::store",
                "title-request backfill skipped: {error:#}"
            );
        }
        store.publish_state_seq();
        Ok(store)
    }

    pub fn state_hub(&self) -> std::sync::Arc<StateHub> {
        std::sync::Arc::clone(&self.state_hub)
    }

    pub fn publish_state_seq(&self) {
        if let Ok(seq) = self
            .db
            .prepare_cached("SELECT seq FROM state_seq_counter WHERE id = 1")
            .and_then(|mut s| s.query_row([], |r| r.get::<_, i64>(0)))
        {
            self.state_hub
                .update_db_seq(u64::try_from(seq.max(1)).unwrap_or(1));
        }
    }

    pub fn sync_session_states(
        &self,
        server_id: &str,
        after_state_seq: u64,
        after_runtime_seq: u64,
    ) -> Result<continue_protocol::Response> {
        use continue_protocol::{Response, SessionStatePatch, SessionStateUpsert};
        let raw_seq: i64 = self
            .db
            .prepare_cached("SELECT seq FROM state_seq_counter WHERE id = 1")?
            .query_row([], |r| r.get(0))?;
        let db_seq = u64::try_from(raw_seq.max(1)).unwrap_or(1);
        self.state_hub.update_db_seq(db_seq);

        let rt_delta = if after_state_seq > 0 && after_state_seq <= db_seq {
            self.state_hub.runtime_changed_since(after_runtime_seq)
        } else {
            None
        };

        if let Some((rt_seq, rt_ids)) = rt_delta {
            if after_state_seq == db_seq && rt_ids.is_empty() {
                return Ok(Response::SessionStates {
                    server_id: server_id.to_owned(),
                    state_seq: db_seq,
                    runtime_seq: rt_seq,
                    reset: false,
                    patches: Vec::new(),
                    upserts: Vec::new(),
                });
            }
            let after_i64 = i64::try_from(after_state_seq).unwrap_or(i64::MAX);
            let mut stmt = self.db.prepare_cached(
                "SELECT s.data, a.updated_at, a.last_event_seq, a.meta_seq, a.unread_seq, a.background_unread_seq
                 FROM session_activity a
                 JOIN sessions s ON s.id = a.session_id
                 WHERE a.state_seq > ?1
                   AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)
                 ORDER BY a.state_seq ASC
                 LIMIT 257",
            )?;
            let mut rows = stmt
                .query_map([after_i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            if rows.len() <= 256 {
                let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                let mut parsed: Vec<(Session, f64, i64, u64, i64, i64)> =
                    Vec::with_capacity(rows.len() + rt_ids.len());
                for (
                    data,
                    updated_at,
                    last_event_seq,
                    meta_seq,
                    unread_seq,
                    background_unread_seq,
                ) in rows.drain(..)
                {
                    let session: Session = serde_json::from_str(&data)?;
                    seen.insert(session.id.clone());
                    parsed.push((
                        session,
                        updated_at,
                        last_event_seq,
                        u64::try_from(meta_seq.max(0)).unwrap_or(0),
                        unread_seq,
                        background_unread_seq,
                    ));
                }
                if !rt_ids.is_empty() {
                    let mut single_stmt = self.db.prepare_cached(
                        "SELECT s.data, a.updated_at, a.last_event_seq, a.meta_seq, a.unread_seq, a.background_unread_seq
                         FROM session_activity a
                         JOIN sessions s ON s.id = a.session_id
                         WHERE a.session_id = ?1
                           AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)",
                    )?;
                    for sid in rt_ids {
                        if seen.contains(&sid) {
                            continue;
                        }
                        if let Some((
                            data,
                            updated_at,
                            last_event_seq,
                            meta_seq,
                            unread_seq,
                            background_unread_seq,
                        )) = single_stmt
                            .query_row([&sid], |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, f64>(1)?,
                                    r.get::<_, i64>(2)?,
                                    r.get::<_, i64>(3)?,
                                    r.get::<_, i64>(4)?,
                                    r.get::<_, i64>(5)?,
                                ))
                            })
                            .optional()?
                        {
                            let session: Session = serde_json::from_str(&data)?;
                            seen.insert(sid);
                            parsed.push((
                                session,
                                updated_at,
                                last_event_seq,
                                u64::try_from(meta_seq.max(0)).unwrap_or(0),
                                unread_seq,
                                background_unread_seq,
                            ));
                        }
                    }
                }
                let mut sessions_only: Vec<Session> =
                    parsed.iter().map(|(s, ..)| s.clone()).collect();
                self.project_session_recovery_batch(&mut sessions_only)?;
                let mut patches = Vec::new();
                let mut upserts = Vec::new();
                for (
                    session,
                    (_, updated_at, last_event_seq, meta_seq, unread_seq, background_unread_seq),
                ) in sessions_only.into_iter().zip(parsed)
                {
                    if meta_seq > after_state_seq {
                        upserts.push(SessionStateUpsert {
                            session,
                            updated_at,
                            last_event_seq,
                            unread_seq: Some(unread_seq as f64),
                            background_unread_seq: Some(background_unread_seq as f64),
                        });
                    } else {
                        patches.push(SessionStatePatch {
                            id: session.id,
                            project_id: session.project_id,
                            status: session.status,
                            unread: session.unread,
                            archived: session.archived,
                            pinned_at: session.pinned_at,
                            updated_at,
                            last_event_seq,
                            unread_seq: Some(unread_seq as f64),
                            background_unread_seq: Some(background_unread_seq as f64),
                            native_id: session.native_id,
                            parent_session_id: session.parent_session_id,
                            side_chat_status: session.side_chat_status,
                            agent_session_open: session.agent_session_open,
                            agent_session_busy: session.agent_session_busy,
                            side_write_pending: session.side_write_pending,
                            agent_close_pending: session.agent_close_pending,
                            idle_ms: session.idle_ms,
                        });
                    }
                }
                return Ok(Response::SessionStates {
                    server_id: server_id.to_owned(),
                    state_seq: db_seq,
                    runtime_seq: rt_seq,
                    reset: false,
                    patches,
                    upserts,
                });
            }
        }

        // Initial connect, server restart, or burst > 256 rows: return bounded baseline.
        let (_, rt_seq) = self.state_hub.current_watermarks();
        let mut baseline_stmt = self.db.prepare_cached(
            "SELECT s.data, a.updated_at, a.last_event_seq, a.unread_seq, a.background_unread_seq
             FROM session_activity a
             JOIN sessions s ON s.id = a.session_id
             WHERE a.session_id NOT IN (SELECT session_id FROM side_chats)
               AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)
               AND COALESCE(json_extract(s.data, '$.archived'), 0) = 0
             ORDER BY
               CASE WHEN json_extract(s.data, '$.pinned_at') IS NOT NULL THEN 0
                    WHEN json_extract(s.data, '$.status') IN ('running', 'waiting') THEN 1
                    WHEN COALESCE(json_extract(s.data, '$.unread'), 0) = 1 THEN 2
                    ELSE 3 END ASC,
               a.updated_at DESC,
               a.session_id DESC
             LIMIT 200",
        )?;
        let rows = baseline_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut sessions_only = Vec::with_capacity(rows.len());
        let mut watermarks = Vec::with_capacity(rows.len());
        for (data, updated_at, last_event_seq, unread_seq, background_unread_seq) in rows {
            sessions_only.push(serde_json::from_str::<Session>(&data)?);
            watermarks.push((
                updated_at,
                last_event_seq,
                unread_seq,
                background_unread_seq,
            ));
        }
        self.project_session_recovery_batch(&mut sessions_only)?;
        let upserts = sessions_only
            .into_iter()
            .zip(watermarks)
            .map(
                |(session, (updated_at, last_event_seq, unread_seq, background_unread_seq))| {
                    SessionStateUpsert {
                        session,
                        updated_at,
                        last_event_seq,
                        unread_seq: Some(unread_seq as f64),
                        background_unread_seq: Some(background_unread_seq as f64),
                    }
                },
            )
            .collect();
        Ok(Response::SessionStates {
            server_id: server_id.to_owned(),
            state_seq: db_seq,
            runtime_seq: rt_seq,
            reset: true,
            patches: Vec::new(),
            upserts,
        })
    }

    fn open_reader(
        path: &Path,
        snapshot_dir: &Path,
        content_cache: std::sync::Arc<std::sync::Mutex<PayloadCache>>,
        subagent_pages: std::sync::Arc<std::sync::Mutex<SubagentPageCache>>,
        state_hub: std::sync::Arc<StateHub>,
    ) -> Result<Self> {
        use rusqlite::OpenFlags;
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=134217728; PRAGMA query_only=ON;",
        )?;
        Ok(Self {
            db,
            db_path: path.to_path_buf(),
            snapshot_dir: snapshot_dir.to_path_buf(),
            content_cache,
            subagent_pages,
            state_hub,
            shared_read_pool: std::sync::Mutex::new(std::sync::Weak::new()),
        })
    }

    pub fn open_read_pool(&self, count: usize) -> Result<std::sync::Arc<ReadPool>> {
        let concurrency = count.max(1);
        let mut connections = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            connections.push(Self::open_reader(
                &self.db_path,
                &self.snapshot_dir,
                std::sync::Arc::clone(&self.content_cache),
                std::sync::Arc::clone(&self.subagent_pages),
                std::sync::Arc::clone(&self.state_hub),
            )?);
        }
        let pool = std::sync::Arc::new(ReadPool {
            path: self.db_path.clone(),
            snapshot_dir: self.snapshot_dir.clone(),
            content_cache: std::sync::Arc::clone(&self.content_cache),
            subagent_pages: std::sync::Arc::clone(&self.subagent_pages),
            state_hub: std::sync::Arc::clone(&self.state_hub),
            connections: std::sync::Mutex::new(connections),
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(concurrency)),
            capacity: concurrency,
        });
        if let Ok(mut slot) = self.shared_read_pool.lock() {
            *slot = std::sync::Arc::downgrade(&pool);
        }
        Ok(pool)
    }

    pub fn shared_read_pool(&self) -> Option<std::sync::Arc<ReadPool>> {
        self.shared_read_pool
            .lock()
            .ok()
            .and_then(|slot| slot.upgrade())
    }

    pub fn run_deferred_snapshot_gc(&self, cutoff: std::time::SystemTime) -> Result<()> {
        struct FinishGuard;
        impl Drop for FinishGuard {
            fn drop(&mut self) {
                crate::snapshot_storage::finish_startup_gc_window();
            }
        }
        let _finish = FinishGuard;
        self.collect_snapshot_garbage(Some(cutoff))
    }
    /// One-time upgrade for rows written before `title_requested` existed. A
    /// saved title that already differs from the stored first-prompt prefix
    /// without being a manual rename was produced by an earlier AI title, so
    /// its generation chance is consumed; rows still showing the prompt
    /// prefix — including sessions that were only opened and never messaged —
    /// keep the chance and self-heal on their next completed turn. The field
    /// is written explicitly so this scan touches each row at most once.
    fn backfill_title_requested(&self) -> Result<()> {
        let rows = self
            .db
            .prepare(
                "SELECT id,data FROM sessions WHERE json_extract(data,'$.title_requested') IS NULL",
            )?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut first_prompt = self
            .db
            .prepare("SELECT text FROM requests WHERE session_id=?1 ORDER BY rowid LIMIT 1")?;
        for (id, data) in rows {
            let Ok(mut session) = serde_json::from_str::<Session>(&data) else {
                continue;
            };
            let is_side_chat = self.side_parent(&id)?.is_some();
            session.title_requested = if session.native_id.is_some() {
                match first_prompt
                    .query_row(params![id], |row| row.get::<_, String>(0))
                    .optional()?
                {
                    // Opening a native session alone already records its id, so
                    // only a title that moved past the placeholder proves a
                    // chance was consumed; rows that were merely opened keep
                    // theirs. Native history without a locally admitted turn
                    // and a moved-away title is still never regenerated over.
                    None => session.title != "新任务" && session.title != "侧边聊天",
                    // A manual rename is not a generated title; only an
                    // un-customized title that left both legacy and current
                    // prompt prefixes behind is that proof.
                    Some(text) => {
                        let prefix = initial_prompt_title(&text, is_side_chat);
                        let legacy_prefix = legacy_initial_prompt_title(&text, is_side_chat);
                        !session.custom_title
                            && session.title != prefix
                            && session.title != legacy_prefix
                    }
                }
            } else {
                false
            };
            self.save(&session)?;
        }
        Ok(())
    }
    pub fn projects(&self) -> Result<Vec<Project>> {
        let hidden = self
            .db
            .prepare("SELECT project_id FROM hidden_projects")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(self
            .all_projects()?
            .into_iter()
            .filter(|p| !hidden.contains(&p.id))
            .collect())
    }
    fn all_projects(&self) -> Result<Vec<Project>> {
        Ok(self
            .db
            .prepare("SELECT id,name,path FROM projects ORDER BY name")?
            .query_map([], |r| {
                Ok(Project {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn project(&self, id: &str) -> Result<Project> {
        self.all_projects()?
            .into_iter()
            .find(|p| p.id == id)
            .context("项目不存在")
    }
    #[cfg(test)]
    pub fn add_project(&self, path: &Path) -> Result<Project> {
        self.add_named_project(path, None)
    }
    pub fn add_named_project(&self, path: &Path, name: Option<&str>) -> Result<Project> {
        let name = name
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::validate_project_name)
            .transpose()?;
        let (canonical, path) = Self::canonical_project_path(path)?;
        if let Some(existing) = self.all_projects()?.into_iter().find(|p| p.path == path) {
            self.db.execute(
                "DELETE FROM hidden_projects WHERE project_id=?1",
                [&existing.id],
            )?;
            return Ok(existing);
        }
        let project = Project {
            id: Uuid::new_v4().to_string(),
            name: name
                .unwrap_or_else(|| {
                    canonical
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(path.trim())
                })
                .to_owned(),
            path,
        };
        self.db.execute(
            "INSERT INTO projects VALUES (?1,?2,?3)",
            params![project.id, project.name, project.path],
        )?;
        Ok(project)
    }
    fn validate_project_name(name: &str) -> Result<&str> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
            bail!("项目名称不能为空、超过 100 个字符或包含控制字符");
        }
        Ok(name)
    }
    fn canonical_project_path(path: &Path) -> Result<(std::path::PathBuf, String)> {
        if !path.is_absolute() {
            bail!("项目路径必须是绝对路径");
        }
        let canonical = path.canonicalize().context("项目目录不存在或无法访问")?;
        if !canonical.is_dir() {
            bail!("请选择目录");
        }
        let text = canonical.to_str().context("项目路径不是 UTF-8")?.to_owned();
        Ok((canonical, text))
    }
    pub fn rename_project(&self, id: &str, name: &str) -> Result<Project> {
        let name = Self::validate_project_name(name)?;
        let mut project = self.project(id)?;
        self.db
            .execute("UPDATE projects SET name=?1 WHERE id=?2", params![name, id])?;
        project.name = name.into();
        Ok(project)
    }
    pub fn prepare_project_update(
        &self,
        id: &str,
        name: &str,
        path: &Path,
    ) -> Result<PreparedProjectUpdate> {
        let name = Self::validate_project_name(name)?.to_owned();
        let (_, canonical_path) = Self::canonical_project_path(path)?;
        let current = self.project(id)?;
        let path_changed = canonical_path != current.path;
        let mut session_ids = Vec::new();
        let mut reclaim_hidden_project_id = None;
        if path_changed {
            if let Some(other) = self
                .all_projects()?
                .into_iter()
                .find(|p| p.id != id && p.path == canonical_path)
            {
                let is_hidden: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hidden_projects WHERE project_id=?1)",
                    [&other.id],
                    |row| row.get(0),
                )?;
                if !is_hidden {
                    bail!("该目录已关联其他项目");
                }
                let has_sessions: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE project_id=?1)",
                    [&other.id],
                    |row| row.get(0),
                )?;
                if has_sessions {
                    bail!(
                        "该目录曾关联已移除的项目「{}」（含历史会话），请先重新添加该项目并调整其目录",
                        other.name
                    );
                }
                reclaim_hidden_project_id = Some(other.id);
            }
            let rows = self
                .db
                .prepare("SELECT data FROM sessions WHERE project_id=?1 ORDER BY rowid DESC")?
                .query_map([id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for raw in rows {
                let session: Session = serde_json::from_str(&raw)?;
                if session.status.active() {
                    bail!("项目中还有运行中的任务，请等待完成或停止后再修改目录");
                }
                if let Some(reason) = self.unconfirmed_agent_close(&session.id)? {
                    bail!("{reason}");
                }
                if let Some(reason) = self.unconfirmed_background_write(&session.id)? {
                    bail!("{reason}");
                }
                if self.pending_side_write(&session.id)?.is_some() {
                    bail!("项目中还有待确认的侧边聊天写入，请确认后再修改目录");
                }
                session_ids.push(session.id);
            }
        }
        Ok(PreparedProjectUpdate {
            project: Project {
                id: current.id,
                name,
                path: canonical_path,
            },
            path_changed,
            session_ids,
            reclaim_hidden_project_id,
        })
    }
    pub fn commit_project_update(&self, prepared: &PreparedProjectUpdate) -> Result<Project> {
        let project = &prepared.project;
        self.db.execute_batch("SAVEPOINT commit_project_update")?;
        let outcome = (|| -> Result<Project> {
            let current = self.project(&project.id)?;
            if current.path != project.path
                && let Some(reclaim_id) = prepared.reclaim_hidden_project_id.as_deref()
            {
                let still_hidden: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM hidden_projects WHERE project_id=?1)",
                    [reclaim_id],
                    |row| row.get(0),
                )?;
                let has_sessions: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE project_id=?1)",
                    [reclaim_id],
                    |row| row.get(0),
                )?;
                if !still_hidden || has_sessions {
                    bail!("该目录已关联其他项目");
                }
                self.db.execute(
                    "DELETE FROM hidden_projects WHERE project_id=?1",
                    [reclaim_id],
                )?;
                self.db.execute(
                    "DELETE FROM project_former_paths WHERE project_id=?1",
                    [reclaim_id],
                )?;
                self.db.execute(
                    "DELETE FROM reference_access WHERE project_id=?1",
                    [reclaim_id],
                )?;
                self.db
                    .execute("DELETE FROM projects WHERE id=?1", [reclaim_id])?;
            }
            let updated = self.db.execute(
                "UPDATE projects SET name=?1, path=?2 WHERE id=?3",
                params![project.name, project.path, project.id],
            )?;
            anyhow::ensure!(updated == 1, "项目不存在");
            if current.path != project.path {
                self.db.execute(
                    "DELETE FROM project_former_paths WHERE project_id=?1 AND path=?2",
                    params![project.id, project.path],
                )?;
                self.db.execute(
                    "INSERT INTO project_former_paths(project_id, path, updated_at) VALUES(?1, ?2, ?3)
                     ON CONFLICT(project_id, path) DO UPDATE SET updated_at=excluded.updated_at",
                    params![project.id, current.path, now()],
                )?;
                self.db.execute(
                    "DELETE FROM project_former_paths WHERE project_id=?1 AND path NOT IN (
                        SELECT path FROM project_former_paths WHERE project_id=?1 ORDER BY updated_at DESC, rowid DESC LIMIT 32
                    )",
                    [&project.id],
                )?;
            }
            Ok(project.clone())
        })();
        match outcome {
            Ok(updated) => {
                self.db
                    .execute_batch("RELEASE SAVEPOINT commit_project_update")?;
                Ok(updated)
            }
            Err(error) => {
                let _ = self.db.execute_batch(
                    "ROLLBACK TO SAVEPOINT commit_project_update; RELEASE SAVEPOINT commit_project_update",
                );
                Err(error)
            }
        }
    }
    pub fn project_former_paths(&self, project_id: &str) -> Result<Vec<String>> {
        Ok(self
            .db
            .prepare(
                "SELECT path FROM project_former_paths WHERE project_id=?1 ORDER BY updated_at DESC, rowid DESC LIMIT 32",
            )?
            .query_map([project_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn project_with_former_paths(&self, project_id: &str) -> Result<(Project, Vec<String>)> {
        Ok((
            self.project(project_id)?,
            self.project_former_paths(project_id)?,
        ))
    }
    pub fn remove_project(&self, id: &str) -> Result<()> {
        self.project(id)?;
        if self
            .all_sessions()?
            .iter()
            .any(|s| s.project_id == id && s.status.active())
        {
            bail!("项目中还有运行中的任务，请等待完成或停止后再移除");
        }
        self.db.execute(
            "INSERT OR IGNORE INTO hidden_projects(project_id) VALUES(?1)",
            [id],
        )?;
        Ok(())
    }
    pub fn has_active_sessions(&self) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE json_extract(data, '$.status') IN ('running', 'waiting'))",
            )?
            .query_row([], |row| row.get(0))?)
    }
    fn all_sessions(&self) -> Result<Vec<Session>> {
        let rows = self
            .db
            .prepare_cached("SELECT data FROM sessions ORDER BY rowid DESC")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect()
    }
    pub fn sessions(&self, project: &str) -> Result<Vec<Session>> {
        self.project(project)?;
        let mut query = self.db.prepare_cached(
            "SELECT data FROM sessions WHERE project_id=?1 AND id NOT IN (SELECT session_id FROM side_chats) ORDER BY rowid DESC LIMIT 500",
        )?;
        query
            .query_map([project], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }
    pub(crate) fn workdir_tool_event_page(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        page_limit: usize,
    ) -> Result<Vec<crate::agent_workdir::RawWorkdirEventRow>> {
        let clamped = i64::try_from(page_limit.min(512)).unwrap_or(512);
        let mut query = self.db.prepare_cached(
            "SELECT
                 t.seq,
                 (SELECT r.seq
                  FROM events r
                  WHERE r.session_id=t.session_id
                    AND json_extract(r.data,'$.kind')='tool_result'
                    AND json_extract(r.data,'$.id')=json_extract(t.data,'$.id')
                    AND r.seq>t.seq
                  ORDER BY r.seq ASC
                  LIMIT 1),
                 (SELECT COALESCE(json_extract(r.data,'$.is_error'),0)
                  FROM events r
                  WHERE r.session_id=t.session_id
                    AND json_extract(r.data,'$.kind')='tool_result'
                    AND json_extract(r.data,'$.id')=json_extract(t.data,'$.id')
                    AND r.seq>t.seq
                  ORDER BY r.seq ASC
                  LIMIT 1),
                 CASE WHEN length(t.data) <= 262144 THEN t.data END
             FROM events t
             WHERE t.session_id=?1
               AND (?2 IS NULL OR t.seq<?2)
               AND json_extract(t.data,'$.kind')='tool'
               AND lower(COALESCE(json_extract(t.data,'$.name'),'')) NOT IN (
                   'read','glob','grep','ls','webfetch','websearch',
                   'todowrite','todoread','skill','askuserquestion',
                   'taskoutput','taskstop'
               )
             ORDER BY t.seq DESC
             LIMIT ?3",
        )?;
        let rows = query.query_map(params![session_id, before_seq, clamped], |row| {
            Ok(crate::agent_workdir::RawWorkdirEventRow {
                seq: row.get(0)?,
                result_seq: row.get(1)?,
                result_is_error: row.get::<_, Option<i64>>(2)?.map(|v| v != 0),
                raw_tool: row.get(3)?,
            })
        })?;
        rows.map(|r| Ok(r?)).collect()
    }
    pub fn recent_sessions(
        &self,
        before: Option<&RecentCursor>,
    ) -> Result<(Vec<RecentSession>, Option<RecentCursor>)> {
        if before.is_some_and(|cursor| {
            !cursor.updated_at.is_finite()
                || cursor.updated_at < 0.0
                || cursor.id.is_empty()
                || cursor.id.len() > 128
        }) {
            bail!("最近记录游标无效");
        }
        // Indexed walk over `session_activity(updated_at DESC, session_id DESC)`
        // avoids correlated `events` subqueries and full-table sorts.
        let mut stmt = self.db.prepare_cached(
            "SELECT s.data, a.updated_at
             FROM session_activity a
             JOIN sessions s ON s.id = a.session_id
             WHERE (?1 IS NULL OR a.updated_at < ?1 OR (a.updated_at = ?1 AND a.session_id < ?2))
               AND COALESCE(json_extract(s.data, '$.archived'), 0) = 0
               AND a.session_id NOT IN (SELECT session_id FROM side_chats)
               AND s.project_id NOT IN (SELECT project_id FROM hidden_projects)
             ORDER BY a.updated_at DESC, a.session_id DESC
             LIMIT 101",
        )?;
        let rows = stmt
            .query_map(
                params![
                    before.map(|cursor| cursor.updated_at),
                    before.map(|cursor| cursor.id.as_str())
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut sessions = rows
            .into_iter()
            .map(|(data, updated_at)| {
                Ok(RecentSession {
                    session: serde_json::from_str(&data)?,
                    updated_at,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let has_more = sessions.len() > 100;
        sessions.truncate(100);
        let next = has_more.then(|| {
            let last = sessions.last().expect("full recent page");
            RecentCursor {
                updated_at: last.updated_at,
                id: last.session.id.clone(),
            }
        });
        Ok((sessions, next))
    }
    pub fn session(&self, id: &str) -> Result<Session> {
        let data: String = self
            .db
            .prepare_cached("SELECT data FROM sessions WHERE id=?1")?
            .query_row([id], |r| r.get(0))
            .context("会话不存在")?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn session_updated_at(&self, id: &str, created_at: f64) -> Result<f64> {
        let fast: Option<f64> = self
            .db
            .prepare_cached("SELECT updated_at FROM session_activity WHERE session_id=?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        if let Some(updated) = fast {
            return Ok(updated);
        }
        let updated: Option<f64> = self
            .db
            .query_row(
                "SELECT e.at FROM events e WHERE e.session_id=?1
                 AND json_extract(e.data,'$.kind') IN ('user','queued_message_sent','text','tool','tool_result','approval','approval_resolved','subagent')
                 ORDER BY e.seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(updated.unwrap_or(created_at))
    }
    #[cfg(test)]
    pub fn create_session(&self, project_id: String, agent: String) -> Result<Session> {
        self.create_session_with_provider(project_id, agent, None, None)
    }
    pub fn create_session_with_provider(
        &self,
        project_id: String,
        agent: String,
        provider_selection: Option<ProviderSelection>,
        provider_name: Option<String>,
    ) -> Result<Session> {
        self.create_session_with_id(
            project_id,
            agent,
            provider_selection,
            provider_name,
            Uuid::new_v4(),
        )
    }
    fn create_session_with_id(
        &self,
        project_id: String,
        agent: String,
        provider_selection: Option<ProviderSelection>,
        provider_name: Option<String>,
        id: Uuid,
    ) -> Result<Session> {
        if let Some(ProviderSelection::Provider { provider_id }) = &provider_selection
            && (provider_id.trim().is_empty()
                || provider_id.len() > 255
                || provider_id.chars().any(char::is_control))
        {
            bail!("会话锁定的 Provider ID 无效");
        }
        let cleaned_provider_name = match (&provider_selection, provider_name) {
            (Some(ProviderSelection::Provider { .. }), Some(name)) => {
                let trimmed = name.trim();
                if trimmed.chars().any(char::is_control) {
                    bail!("会话锁定的 Provider 名称包含无效字符");
                }
                (!trimmed.is_empty()).then(|| trimmed.chars().take(128).collect())
            }
            _ => None,
        };
        self.project(&project_id)?;
        let session = Session {
            id: id.to_string(),
            project_id,
            title: "新任务".into(),
            agent,
            native_id: None,
            model: None,
            effort: None,
            permission_mode: None,
            provider_selection,
            provider_name: cleaned_provider_name,
            status: Status::Ready,
            created_at: now(),
            custom_title: false,
            title_requested: false,
            pinned_at: None,
            unread: false,
            archived: false,
            parent_session_id: None,
            side_chat_status: None,
            agent_session_open: None,
            agent_session_busy: None,
            side_write_pending: None,
            agent_close_pending: None,
            agent_closed_by_confirmation: None,
            idle_ms: None,
        };
        self.db.execute(
            "INSERT INTO sessions VALUES (?1,?2,?3)",
            params![
                session.id,
                session.project_id,
                serde_json::to_string(&session)?
            ],
        )?;
        Ok(session)
    }
    pub fn side_parent(&self, child: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT parent_id,parent_native_id FROM side_chats WHERE session_id=?1",
                [child],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
    pub fn side_chat_history(
        &self,
        parent_id: &str,
        before: Option<&str>,
    ) -> Result<(Vec<Session>, Option<String>)> {
        let before = before
            .map(|id| {
                self.db
                    .query_row(
                        "SELECT rowid FROM side_chats WHERE parent_id=?1 AND session_id=?2",
                        params![parent_id, id],
                        |row| row.get::<_, i64>(0),
                    )
                    .context("侧边聊天历史游标无效")
            })
            .transpose()?;
        let mut query = self.db.prepare(
            "SELECT s.data FROM side_chats c JOIN sessions s ON s.id=c.session_id
             WHERE c.parent_id=?1 AND c.rowid<?2 ORDER BY c.rowid DESC LIMIT 101",
        )?;
        let mut sessions = query
            .query_map(params![parent_id, before.unwrap_or(i64::MAX)], |row| {
                row.get::<_, String>(0)
            })?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect::<Result<Vec<Session>>>()?;
        let has_more = sessions.len() > 100;
        sessions.truncate(100);
        let next = has_more.then(|| sessions[99].id.clone());
        Ok((sessions, next))
    }
    pub fn side_chat_ids(&self, parent_id: &str) -> Result<Vec<String>> {
        let mut query = self
            .db
            .prepare("SELECT session_id FROM side_chats WHERE parent_id=?1")?;
        Ok(query
            .query_map([parent_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn open_side_chat(&self, parent_id: &str, side_id: Option<&str>) -> Result<Session> {
        let parent = self.session(parent_id)?;
        if !matches!(parent.agent.as_str(), "claude" | "codex" | "traex")
            || self.side_parent(parent_id)?.is_some()
        {
            bail!("仅 Claude Code、Codex 和 Traex 主会话支持侧边聊天");
        }
        let id = if let Some(id) = side_id {
            let id = Uuid::parse_str(id).context("侧边聊天 ID 无效")?;
            if let Some((owner, _)) = self.side_parent(&id.to_string())? {
                if owner != parent_id {
                    bail!("侧边聊天不属于此主会话");
                }
                return self.session(&id.to_string());
            }
            id
        } else {
            if let Some(id) = self.db.query_row(
                "SELECT session_id FROM side_chats WHERE parent_id=?1 ORDER BY rowid DESC LIMIT 1",
                [parent_id], |row| row.get::<_, String>(0),
            ).optional()? {
                return self.session(&id);
            }
            Uuid::new_v4()
        };
        if parent.archived {
            bail!("请先取消主会话归档");
        }
        let native = parent
            .native_id
            .context("主会话尚未开始，请先发送一条消息")?;
        let tx = self.db.unchecked_transaction()?;
        let mut side = self.create_session_with_id(
            parent.project_id,
            parent.agent,
            parent.provider_selection,
            parent.provider_name,
            id,
        )?;
        side.title = "侧边聊天".into();
        side.model = parent.model;
        side.effort = parent.effort;
        side.permission_mode = Some(parent.permission_mode.unwrap_or_else(|| "inherit".into()));
        self.save(&side)?;
        tx.execute(
            "INSERT INTO side_chats(parent_id,session_id,parent_native_id) VALUES (?1,?2,?3)",
            params![parent_id, side.id, native],
        )?;
        tx.commit()?;
        Ok(side)
    }
    pub fn pinned_sessions(&self) -> Result<Vec<Session>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT data FROM sessions WHERE id NOT IN (SELECT session_id FROM side_chats) AND json_extract(data, '$.pinned_at') IS NOT NULL AND COALESCE(json_extract(data, '$.archived'),0)=0 AND project_id NOT IN (SELECT project_id FROM hidden_projects) ORDER BY json_extract(data, '$.pinned_at') DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect()
    }
    pub fn sync_live_native_title(&self, id: &str, title: &str) -> Result<Session> {
        // Explicit native names remain authoritative after a previous manual
        // rename. AI-generated titles use sync_native_title(..., false).
        self.sync_native_title(id, title, true)
    }
    /// Bind a one-way credential fingerprint before native output can be imported.
    /// A title contains at most 200 Unicode characters, hence at most 800 bytes.
    pub fn remember_title_credential(
        &self,
        id: &str,
        native: &str,
        credential: &str,
    ) -> Result<()> {
        if !credential.is_empty() && credential.len() <= 800 {
            use sha2::{Digest, Sha256};
            self.db.execute(
                "INSERT OR IGNORE INTO native_title_secrets(session_id,native_id,secret_hash,secret_bytes) VALUES (?1,?2,?3,?4)",
                params![id, native, Sha256::digest(credential.as_bytes()).to_vec(), credential.len() as i64],
            )?;
        }
        Ok(())
    }
    pub fn inherit_side_chat_title_credentials(
        &self,
        session_id: &str,
        source: &str,
        target: &str,
    ) -> Result<()> {
        if source == target
            || self.side_parent(session_id)?.is_none()
            || self.session(session_id)?.native_id.as_deref() != Some(source)
        {
            bail!("侧边聊天的原生续接来源已变化");
        }
        self.db.execute(
            "INSERT OR IGNORE INTO native_title_secrets(session_id,native_id,secret_hash,secret_bytes)
             SELECT session_id,?3,secret_hash,secret_bytes FROM native_title_secrets
             WHERE session_id=?1 AND native_id=?2",
            params![session_id, source, target],
        )?;
        Ok(())
    }
    fn redact_native_title(&self, session: &Session, title: &str) -> Result<Option<String>> {
        use sha2::{Digest, Sha256};
        // Bound both reads and hashing. If an unusually long-lived session has
        // more matching credential fingerprints, decline the optional import.
        let secrets = self.db.prepare(
            "SELECT secret_hash,secret_bytes FROM native_title_secrets WHERE session_id=?1 AND native_id=?2 AND secret_bytes>0 AND secret_bytes<=?3 LIMIT 65",
        )?.query_map(params![session.id, session.native_id, title.len() as i64], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, u32>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if secrets.len() > 64 {
            return Ok(None);
        }
        let mut hidden = vec![false; title.len()];
        for (hash, length) in secrets {
            let length = length as usize;
            for (start, _) in title.char_indices() {
                let end = start + length;
                if end <= title.len()
                    && title.is_char_boundary(end)
                    && Sha256::digest(&title.as_bytes()[start..end])[..] == hash
                {
                    hidden[start..end].fill(true);
                }
            }
        }
        let mut redacted = String::new();
        let mut masking = false;
        for (at, ch) in title.char_indices() {
            if hidden[at] {
                if !masking {
                    redacted.push_str("[redacted]");
                }
            } else {
                redacted.push(ch);
            }
            masking = hidden[at];
        }
        Ok(Some(redacted))
    }
    pub fn sync_native_title(&self, id: &str, title: &str, custom: bool) -> Result<Session> {
        let mut session = self.session(id)?;
        if title.trim().is_empty()
            || title.chars().count() > 200
            || title.chars().any(char::is_control)
        {
            return Ok(session);
        }
        let Some(title) = self.redact_native_title(&session, title)? else {
            return Ok(session);
        };
        if title.chars().count() > 200 || title.chars().any(char::is_control) {
            return Ok(session);
        }
        if session.custom_title && !custom {
            return Ok(session);
        }
        if session.title != title || (custom && !session.custom_title) {
            session.title = title;
            session.custom_title |= custom;
            // An imported or generated AI title consumes the session's one
            // generation chance, so a later turn never regenerates over it.
            if !custom {
                session.title_requested = true;
            }
            self.save(&session)?;
        }
        Ok(session)
    }
    pub fn validate_session_title(title: &str) -> Result<&str> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
            bail!("会话名称不能为空、超过 100 个字符或包含控制字符");
        }
        Ok(title)
    }
    pub fn rename_session(&self, id: &str, title: &str) -> Result<Session> {
        let title = Self::validate_session_title(title)?;
        let mut session = self.session(id)?;
        session.title = title.into();
        session.custom_title = true;
        self.save(&session)?;
        Ok(session)
    }
    pub fn pin_session(&self, id: &str, pinned: bool) -> Result<Session> {
        let mut session = self.session(id)?;
        if pinned && session.archived {
            bail!("请先取消归档再置顶");
        }
        if pinned && session.pinned_at.is_none() && self.pinned_sessions()?.len() >= 100 {
            bail!("每台主机最多置顶 100 个会话");
        }
        session.pinned_at = if pinned {
            Some(session.pinned_at.unwrap_or_else(now))
        } else {
            None
        };
        self.save(&session)?;
        Ok(session)
    }
    pub fn mark_session_unread(&self, id: &str, unread: bool) -> Result<Session> {
        self.mark_session_unread_inner(id, unread, None, None)
    }

    /// Apply a read receipt, optionally fenced by the event and session-state
    /// frontiers the client had observed when it created the request. A receipt
    /// superseded by newer main content or side-chat unread activity must not
    /// erase the newer reminder.
    pub fn mark_session_unread_observed(
        &self,
        id: &str,
        unread: bool,
        expected_last_event_seq: Option<f64>,
        expected_state_seq: Option<f64>,
    ) -> Result<Session> {
        self.mark_session_unread_inner(id, unread, expected_last_event_seq, expected_state_seq)
    }

    fn mark_session_unread_inner(
        &self,
        id: &str,
        unread: bool,
        expected_last_event_seq: Option<f64>,
        expected_state_seq: Option<f64>,
    ) -> Result<Session> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let raw: Option<String> = tx
            .query_row("SELECT data FROM sessions WHERE id=?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        let Some(raw) = raw else {
            bail!("会话不存在");
        };
        let mut session: Session = serde_json::from_str(&raw)?;
        if !unread && session.unread {
            let (current_event_seq, current_unread_seq): (i64, i64) = tx
                .query_row(
                    "SELECT last_event_seq, unread_seq FROM session_activity WHERE session_id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .unwrap_or((0, 0));
            let superseded_by_main =
                expected_last_event_seq.is_some_and(|expected| current_event_seq as f64 > expected);
            let superseded_by_unread = match expected_state_seq {
                Some(expected) => {
                    current_unread_seq as f64 > expected
                        || Self::max_side_unread_seq_in_tx(&tx, id)? as f64 > expected
                }
                None => Self::has_newer_side_unread_in_tx(&tx, id)?,
            };
            if superseded_by_main || superseded_by_unread {
                tx.commit()?;
                return Ok(session);
            }
        }
        if session.unread != unread {
            session.unread = unread;
            tx.execute(
                "UPDATE sessions SET data=?2 WHERE id=?1",
                params![id, serde_json::to_string(&session)?],
            )?;
        }
        tx.commit()?;
        Ok(session)
    }

    /// Compatibility guard for callers that do not send a state frontier.
    /// Observed receipts use `unread_seq` instead, so viewing a side chat
    /// does not require clearing the child's durable unread flag first.
    fn has_newer_side_unread_in_tx(tx: &Connection, parent_id: &str) -> Result<bool> {
        let parent_unread_seq: i64 = tx
            .query_row(
                "SELECT unread_seq FROM session_activity WHERE session_id=?1",
                [parent_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(Self::max_side_unread_seq_in_tx(tx, parent_id)? > parent_unread_seq)
    }

    fn max_side_unread_seq_in_tx(tx: &Connection, parent_id: &str) -> Result<i64> {
        let max_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(a.unread_seq), 0)
                 FROM side_chats sc
                 JOIN sessions s ON s.id = sc.session_id
                 JOIN session_activity a ON a.session_id = sc.session_id
                 WHERE sc.parent_id = ?1
                   AND COALESCE(json_extract(s.data, '$.unread'), 0) = 1",
                [parent_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(max_seq)
    }

    /// Persist that the native title-generation request was sent, so a respawn
    /// never re-requests it for this session's lifetime.
    pub fn mark_title_requested(&self, id: &str) -> Result<Session> {
        let mut session = self.session(id)?;
        if session.title_requested {
            return Ok(session);
        }
        session.title_requested = true;
        self.save(&session)?;
        Ok(session)
    }
    pub fn archive_session(&self, id: &str, archived: bool) -> Result<Session> {
        let mut session = self.session(id)?;
        if archived && session.status.active() {
            bail!("请先停止任务，再归档会话");
        }
        session.archived = archived;
        if archived {
            session.pinned_at = None;
        }
        self.save(&session)?;
        Ok(session)
    }
    pub fn save(&self, session: &Session) -> Result<()> {
        self.db
            .prepare_cached("UPDATE sessions SET data=?2 WHERE id=?1")?
            .execute(params![session.id, serde_json::to_string(session)?])?;
        Ok(())
    }
    fn mark_idle_owner_unread_in_tx(
        tx: &Connection,
        session_id: &str,
        only_parent: bool,
        require_started: bool,
    ) -> Result<bool> {
        let parent_id: Option<String> = tx
            .query_row(
                "SELECT parent_id FROM side_chats WHERE session_id=?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?;
        let target_id = match (only_parent, parent_id) {
            (true, Some(pid)) | (false, Some(pid)) => pid,
            (true, None) => return Ok(false),
            (false, None) => session_id.to_owned(),
        };
        let Some(raw) = tx
            .query_row(
                "SELECT data FROM sessions WHERE id=?1",
                [&target_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let mut owner: Session = serde_json::from_str(&raw)?;
        if owner.status.active()
            || owner.archived
            || (require_started && owner.status == Status::Ready && target_id == session_id)
        {
            return Ok(false);
        }
        if owner.unread {
            // A new background task or subagent on this session is a new
            // reminder generation even though `unread` stays true. For a side
            // chat, the child's own unread generation protects the parent;
            // advancing the parent here would defeat legacy side fencing.
            if target_id == session_id {
                tx.execute(
                    "UPDATE state_seq_counter SET seq = seq + 1 WHERE id = 1",
                    [],
                )?;
                tx.execute(
                    "UPDATE session_activity
                     SET state_seq = (SELECT seq FROM state_seq_counter WHERE id = 1),
                         unread_seq = (SELECT seq FROM state_seq_counter WHERE id = 1),
                         background_unread_seq = (SELECT seq FROM state_seq_counter WHERE id = 1)
                     WHERE session_id = ?1",
                    [&target_id],
                )?;
            }
            return Ok(false);
        }
        owner.unread = true;
        tx.execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            params![target_id, serde_json::to_string(&owner)?],
        )?;
        Ok(true)
    }
    pub fn mark_idle_session_unread(&mut self, id: &str) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = Self::mark_idle_owner_unread_in_tx(&tx, id, false, false)?;
        tx.commit()?;
        Ok(updated)
    }
    #[cfg(test)]
    pub fn subagents(&self, id: &str) -> Result<(Vec<Subagent>, bool)> {
        let mut all = Vec::new();
        let mut offset = 0usize;
        let mut resets = 0usize;
        loop {
            let (page, next, reset) = self.subagents_page(id, offset)?;
            if offset > 0 && reset {
                resets += 1;
                if resets > 4 {
                    return Ok((all, true));
                }
                all.clear();
            }
            all.extend(page);
            match next {
                Some(next_offset) if reset || next_offset > offset => offset = next_offset,
                _ => break,
            }
        }
        Ok((all, false))
    }
    pub fn subagents_page(
        &self,
        id: &str,
        offset: usize,
    ) -> Result<(Vec<Subagent>, Option<usize>, bool)> {
        const PAGE_LIMIT: usize = 512;
        const PAGE_WIRE_BUDGET: usize = continue_protocol::MAX_FRAME / 2;
        const SNAPSHOT_CAP: i64 = SUBAGENT_CURSOR_POS_MASK as i64;

        let req_snapshot_id = u32::try_from(offset >> SUBAGENT_CURSOR_POS_BITS).unwrap_or(0);
        let requested_snapshot = offset > 0 && req_snapshot_id > 0;
        let cached_snapshot = if requested_snapshot {
            self.subagent_pages
                .lock()
                .map_err(|_| anyhow::anyhow!("子智能体分页缓存锁异常"))?
                .claim(req_snapshot_id, id)
                .map(|rowids| (req_snapshot_id, rowids))
        } else {
            None
        };
        let reset = requested_snapshot && cached_snapshot.is_none();
        let start_pos = if reset {
            0
        } else if req_snapshot_id > 0 {
            offset & SUBAGENT_CURSOR_POS_MASK
        } else {
            offset
        };

        let (existing_id, rowids): (Option<u32>, std::sync::Arc<[i64]>) = if let Some((
            snap_id,
            rowids,
        )) = cached_snapshot
        {
            (Some(snap_id), rowids)
        } else {
            let mut order_stmt = self.db.prepare_cached(
                    "SELECT rowid FROM subagents WHERE session_id=?1 ORDER BY active DESC, at DESC, rowid DESC LIMIT ?2",
                )?;
            let fetched = order_stmt
                .query_map(params![id, SNAPSHOT_CAP], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            (None, std::sync::Arc::from(fetched))
        };

        let mut row_stmt = self
            .db
            .prepare_cached("SELECT data FROM subagents WHERE session_id=?1 AND rowid=?2")?;
        let mut tasks = Vec::new();
        let mut wire_bytes = 0usize;
        let slice = rowids.get(start_pos..).unwrap_or(&[]);
        let mut next_pos = rowids.len();
        let mut has_more = false;

        for (idx, &rowid) in slice.iter().enumerate() {
            let Some(raw) = row_stmt
                .query_row(params![id, rowid], |row| row.get::<_, String>(0))
                .optional()?
            else {
                continue;
            };
            let item_bytes = raw.len().saturating_add(2);
            if tasks.len() >= PAGE_LIMIT
                || (!tasks.is_empty() && wire_bytes.saturating_add(item_bytes) > PAGE_WIRE_BUDGET)
            {
                has_more = true;
                next_pos = start_pos.saturating_add(idx);
                break;
            }
            wire_bytes = wire_bytes.saturating_add(item_bytes);
            tasks.push(serde_json::from_str::<Subagent>(&raw)?);
        }

        let next_offset = if has_more && next_pos <= SUBAGENT_CURSOR_POS_MASK {
            let snap_id = match existing_id {
                Some(snap_id) => snap_id,
                None => self
                    .subagent_pages
                    .lock()
                    .map_err(|_| anyhow::anyhow!("子智能体分页缓存锁异常"))?
                    .insert(id, rowids, req_snapshot_id, reset),
            };
            let encoded = ((snap_id as usize) << SUBAGENT_CURSOR_POS_BITS) | next_pos;
            if reset || encoded > offset {
                Some(encoded)
            } else {
                None
            }
        } else {
            if let Some(snap_id) = existing_id
                && let Ok(mut pages) = self.subagent_pages.lock()
            {
                pages.remove(snap_id, id);
            }
            None
        };
        Ok((tasks, next_offset, reset))
    }
    pub fn active_background_tasks(&self, id: &str) -> Result<Vec<BackgroundTask>> {
        self.read_background_tasks_by_activity(id, true)
    }
    pub fn settled_background_tasks(&self, id: &str) -> Result<Vec<BackgroundTask>> {
        self.read_background_tasks_by_activity(id, false)
    }
    fn read_background_tasks_by_activity(
        &self,
        id: &str,
        active: bool,
    ) -> Result<Vec<BackgroundTask>> {
        const BG_LIMIT: i64 = 128;
        const BG_WIRE_BUDGET: usize = continue_protocol::MAX_FRAME / 16;
        let mut stmt = self.db.prepare_cached(if active {
            "SELECT data FROM background_tasks WHERE session_id=?1 AND active=1 ORDER BY at DESC, rowid DESC LIMIT ?2"
        } else {
            "SELECT data FROM background_tasks WHERE session_id=?1 AND active=0 ORDER BY at DESC, rowid DESC LIMIT ?2"
        })?;
        let rows = stmt.query_map(params![id, BG_LIMIT], |row| row.get::<_, String>(0))?;
        let mut tasks = Vec::new();
        let mut wire_bytes = 0usize;
        for row in rows {
            let raw = row?;
            let item_bytes = raw.len().saturating_add(2);
            if wire_bytes.saturating_add(item_bytes) > BG_WIRE_BUDGET {
                break;
            }
            wire_bytes = wire_bytes.saturating_add(item_bytes);
            tasks.push(serde_json::from_str::<BackgroundTask>(&raw)?);
        }
        Ok(tasks)
    }
    pub fn update_background_task(&self, id: &str, update: BackgroundTaskUpdate) -> Result<()> {
        self.update_background_task_inner(id, update, true)
    }
    fn update_background_task_inner(
        &self,
        id: &str,
        update: BackgroundTaskUpdate,
        mark_unread_on_settle: bool,
    ) -> Result<()> {
        fn bound_text(text: String, max_chars: usize) -> String {
            text.chars().take(max_chars).collect()
        }
        let at = now();
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let data = tx
            .query_row(
                "SELECT data FROM background_tasks WHERE session_id=?1 AND (id=?2 OR native_id=?2 OR (tool_use_id IS NOT NULL AND tool_use_id=?3)) ORDER BY at DESC LIMIT 1",
                params![id, update.id, update.tool_use_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let existing = data
            .as_deref()
            .map(serde_json::from_str::<BackgroundTask>)
            .transpose()?;
        let existed = existing.is_some();
        let was_active = existing.as_ref().is_some_and(|t| t.status.active());
        let mut task = if let Some(existing) = existing {
            existing
        } else {
            BackgroundTask {
                id: bound_text(update.id.clone(), 512),
                native_id: bound_text(update.id.clone(), 512),
                tool_use_id: update.tool_use_id.clone().map(|s| bound_text(s, 512)),
                title: "后台任务".into(),
                command: None,
                status: SubagentStatus::Running,
                summary: None,
                started_at: None,
                updated_at: at,
            }
        };
        task.native_id = bound_text(update.id, 512);
        if let Some(tool) = update.tool_use_id {
            task.tool_use_id = Some(bound_text(tool, 512));
        }
        if let Some(title) = update.title.filter(|s| !s.trim().is_empty()) {
            task.title = bound_text(title, 512);
        }
        if let Some(command) = update.command.filter(|s| !s.trim().is_empty()) {
            task.command = Some(bound_text(command, 1024));
        }
        if let Some(status) = update.status {
            if task.status.active() || task.status == SubagentStatus::Unknown || !status.active() {
                task.status = status;
            }
            if status.active() && task.started_at.is_none() {
                task.started_at = Some(at);
            }
        }
        if let Some(summary) = update.summary {
            task.summary = Some(bound_text(summary, 1024));
        }
        task.updated_at = at;
        tx.execute(
            "INSERT INTO background_tasks(session_id,id,native_id,tool_use_id,active,at,data) VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(session_id,id) DO UPDATE SET native_id=excluded.native_id,tool_use_id=excluded.tool_use_id,active=excluded.active,at=excluded.at,data=excluded.data",
            params![
                id,
                task.id,
                task.native_id,
                task.tool_use_id,
                task.status.active(),
                at,
                serde_json::to_string(&task)?,
            ],
        )?;
        if mark_unread_on_settle
            && (was_active || !existed)
            && matches!(
                task.status,
                SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Stopped
            )
        {
            Self::mark_idle_owner_unread_in_tx(&tx, id, false, !was_active)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn end_background_tasks(&self, id: &str, status: SubagentStatus) -> Result<()> {
        let tasks = self
            .db
            .prepare("SELECT data FROM background_tasks WHERE session_id=?1 AND active=1")?
            .query_map([id], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect::<Result<Vec<BackgroundTask>>>()?;
        for task in tasks {
            self.update_background_task_inner(
                id,
                BackgroundTaskUpdate {
                    id: task.native_id,
                    tool_use_id: task.tool_use_id,
                    title: None,
                    command: None,
                    status: Some(status),
                    summary: None,
                },
                false,
            )?;
        }
        Ok(())
    }
    pub fn end_subagents(&self, id: &str, status: SubagentStatus) -> Result<()> {
        self.end_background_tasks(id, status)?;
        let tasks = self
            .db
            .prepare("SELECT data FROM subagents WHERE session_id=?1 AND active=1")?
            .query_map([id], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect::<Result<Vec<Subagent>>>()?;
        for task in tasks {
            self.event_inner(
                id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        agent_type: None,
                        id: task.native_id,
                        tool_use_id: task.tool_use_id,
                        title: None,
                        status: Some(status),
                        summary: None,
                        last_tool: None,
                    },
                },
                false,
            )?;
        }
        Ok(())
    }
    pub fn subagent_event(
        &self,
        session_id: &str,
        tool_use_id: &str,
        event: EventKind,
    ) -> Result<()> {
        self.store_subagent_event(session_id, tool_use_id, event, |event| event)
    }
    pub fn redacted_subagent_event(
        &self,
        session_id: &str,
        tool_use_id: &str,
        event: EventKind,
        redactor: &crate::redaction::Redactor,
    ) -> Result<()> {
        self.store_subagent_event(session_id, tool_use_id, event, |event| {
            redactor.event(event)
        })
    }
    fn store_subagent_event(
        &self,
        session_id: &str,
        tool_use_id: &str,
        event: EventKind,
        redact: impl FnOnce(EventKind) -> EventKind,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let task_id: String = tx.query_row("SELECT id FROM subagents WHERE session_id=?1 AND tool_use_id=?2 ORDER BY at DESC LIMIT 1", params![session_id, tool_use_id], |row| row.get(0)).optional()?.context("子智能体输出无法关联到原生任务")?;
        // Interpret native delivery receipts before redacting their prose. The
        // saved tool input already belongs to the redacted public history.
        let report = if let EventKind::ToolResult { id, .. } = &event {
            let tool:Option<String>=tx.query_row("SELECT data FROM subagent_history WHERE session_id=?1 AND task_id=?2 AND source='stream' AND json_extract(data,'$.kind')='tool' AND json_extract(data,'$.id')=?3 ORDER BY seq DESC LIMIT 1",params![session_id,task_id,id],|r|r.get(0)).optional()?;
            tool.map(|tool| -> Result<_> {
                Ok(crate::agents::confirmed_child_report(
                    &serde_json::from_str(&tool)?,
                    &event,
                ))
            })
            .transpose()?
            .flatten()
        } else {
            None
        };
        let event = redact(event);
        // Keep the full redacted stream separately from the legacy bounded snapshot.
        let seq: f64 = tx.query_row("SELECT COALESCE(MAX(seq),0)+1 FROM subagent_history WHERE session_id=?1 AND task_id=?2 AND source='stream'",params![session_id,task_id],|row| row.get(0))?;
        tx.execute("INSERT INTO subagent_history(session_id,task_id,source,seq,at,data) VALUES (?1,?2,'stream',?3,?4,?5)",params![session_id,task_id,seq,now(),serde_json::to_string(&event)?])?;
        if let Some(text) = &report {
            tx.execute("INSERT INTO subagent_history(session_id,task_id,source,seq,at,data) VALUES (?1,?2,'stream',?3,?4,?5)",params![session_id,task_id,seq+1.0,now(),serde_json::to_string(&EventKind::Text{text:text.clone()})?])?;
        }
        let (mut event, mut truncated) = bounded_subagent_event(event)?;
        if let EventKind::Text { text } = &event {
            let previous: Option<(i64, String, bool)> = tx.query_row("SELECT seq,data,truncated FROM subagent_events WHERE session_id=?1 AND task_id=?2 ORDER BY seq DESC LIMIT 1", params![session_id, task_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
            if let Some((seq, data, partial)) = previous
                && let EventKind::Text { text: mut joined } = serde_json::from_str(&data)?
            {
                if !partial {
                    joined.push_str(text);
                }
                let bounded = bounded_subagent_event(EventKind::Text { text: joined })?;
                event = bounded.0;
                truncated |= partial || bounded.1;
                tx.execute(
                    "UPDATE subagent_events SET at=?2,data=?3,truncated=?4 WHERE seq=?1",
                    params![seq, now(), serde_json::to_string(&event)?, truncated],
                )?;
                tx.commit()?;
                return Ok(());
            }
        }
        tx.execute("INSERT INTO subagent_events(session_id,task_id,at,data,truncated) VALUES (?1,?2,?3,?4,?5)", params![session_id, task_id, now(), serde_json::to_string(&event)?, truncated])?;
        if let Some(text) = report {
            let (event, truncated) = bounded_subagent_event(EventKind::Text { text })?;
            tx.execute("INSERT INTO subagent_events(session_id,task_id,at,data,truncated) VALUES (?1,?2,?3,?4,?5)", params![session_id,task_id,now(),serde_json::to_string(&event)?,truncated])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn subagent(&self, session_id: &str, task_id: &str) -> Result<Subagent> {
        self.session(session_id)?;
        let data: String = self
            .db
            .query_row(
                "SELECT data FROM subagents WHERE session_id=?1 AND id=?2",
                params![session_id, task_id],
                |row| row.get(0),
            )
            .optional()?
            .context("此对话没有对应的子智能体")?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn native_subagent(&self, session_id: &str, native_id: &str) -> Result<Subagent> {
        let data: String = self.db.query_row("SELECT data FROM subagents WHERE session_id=?1 AND (native_id=?2 OR id=?2) ORDER BY at DESC LIMIT 1", params![session_id,native_id], |row| row.get(0)).optional()?.context("子智能体原生记录不存在")?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn child_native_ids(&self, session_id: &str) -> Result<std::collections::HashSet<String>> {
        let mut query = self
            .db
            .prepare("SELECT native_id FROM subagents WHERE session_id=?1 ORDER BY at DESC")?;
        Ok(query
            .query_map([session_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Bind historical native reads to the accepted request before this child
    /// started. Only its digest is stored; credential snapshots stay ephemeral.
    pub fn child_provider_fingerprint(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> Result<Option<Option<String>>> {
        let task = self.subagent(session_id, task_id)?;
        let Some(started) = task.started_at else {
            return Ok(None);
        };
        self.db.query_row("SELECT r.provider_fingerprint FROM requests r JOIN events e ON e.session_id=r.session_id AND json_extract(e.data,'$.request_id')=r.id WHERE r.session_id=?1 AND json_extract(e.data,'$.kind')='user' AND e.at<=?2 ORDER BY e.seq DESC LIMIT 1",params![session_id,started],|row|row.get(0)).optional().map_err(Into::into)
    }
    /// Native title records have no per-turn owner. Only read them when every
    /// accepted turn belongs to the available context; otherwise retain cache.
    pub fn native_title_context_matches(
        &self,
        session_id: &str,
        fingerprint: Option<&str>,
        allow_legacy_cli: bool,
    ) -> Result<bool> {
        self.db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM requests WHERE session_id=?1 AND provider_fingerprint IS NOT ?2 AND NOT (?3 AND provider_fingerprint IS NULL))",
            params![session_id, fingerprint, allow_legacy_cli],
            |row| row.get(0),
        ).map_err(Into::into)
    }
    /// Preserve only digests of the last verified native launch.
    pub fn remember_native_context(
        &self,
        session_id: &str,
        native_id: &str,
        fingerprint: Option<&str>,
        environment_fingerprint: &str,
    ) -> Result<()> {
        // Bind the environment proof to this launch. An older Server can update
        // the full fingerprint without updating the environment proof.
        let proof = fingerprint.map(|full| format!("{full}:{environment_fingerprint}"));
        self.db.execute(
            "INSERT INTO native_session_contexts(session_id,native_id,fingerprint,environment_proof) VALUES (?1,?2,?3,?4)
             ON CONFLICT(session_id,native_id) DO UPDATE SET fingerprint=excluded.fingerprint,environment_proof=excluded.environment_proof",
            params![session_id, native_id, fingerprint, proof],
        )?;
        Ok(())
    }

    pub fn verify_side_native_environment(
        &self,
        session_id: &str,
        native_id: &str,
        config: &crate::providers::LaunchConfig,
    ) -> Result<()> {
        let saved: Option<(Option<String>, Option<String>)> = self.db.query_row(
            "SELECT fingerprint,environment_proof FROM native_session_contexts WHERE session_id=?1 AND native_id=?2",
            params![session_id, native_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let environment_fingerprint = config.environment_fingerprint()?;
        let (full, proof) = match saved {
            Some((Some(full), proof)) => (full, proof),
            // Side chats did not exist before native launch records. Their
            // older main-thread sources can still prove an exact launch
            // context using a nonempty, matching request ledger.
            None if self.side_parent(session_id)?.is_none()
                && self.session(session_id)?.native_id.as_deref() == Some(native_id) =>
            {
                let full = config.fingerprint()?.context("侧边聊天缺少启动配置摘要")?;
                if !self.native_request_context_matches(session_id, Some(&full), false)? {
                    // NULL entries remain compatible only with the original
                    // CLI/default environment. They cannot attest a launch.
                    if config.provider.is_none()
                        && config.environment.is_empty()
                        && self.native_request_context_matches(session_id, Some(&full), true)?
                    {
                        return Ok(());
                    }
                    bail!(
                        "侧边聊天的历史配置无法确认 Agent 环境，请用原 Provider 和 Agent 环境续接一次"
                    );
                }
                return self.remember_native_context(
                    session_id,
                    native_id,
                    Some(&full),
                    &environment_fingerprint,
                );
            }
            _ => bail!("侧边聊天缺少原配置记录，请先用原配置在来源会话完成一轮"),
        };
        if let Some(proof) = &proof
            && let Some((source, environment)) = proof.split_once(':')
            && source == full
        {
            if environment != environment_fingerprint {
                bail!("侧边聊天的 Agent 环境无法与原会话匹配，请恢复原环境后重试");
            }
            return Ok(());
        }
        // A matching combined digest proves the original environment once.
        // Save that proof for later Provider changes, including further forks
        // from this same source. Native IDs alone do not identify the environment.
        if config.fingerprint()?.as_deref() != Some(full.as_str()) {
            bail!("侧边聊天的历史配置无法确认 Agent 环境，请用原 Provider 和 Agent 环境续接一次");
        }
        self.remember_native_context(session_id, native_id, Some(&full), &environment_fingerprint)?;
        Ok(())
    }
    pub fn native_rename_context_matches(
        &self,
        session_id: &str,
        native_id: &str,
        fingerprint: Option<&str>,
    ) -> Result<bool> {
        let saved: Option<Option<String>> = self.db.query_row("SELECT fingerprint FROM native_session_contexts WHERE session_id=?1 AND native_id=?2", params![session_id, native_id], |row| row.get(0)).optional()?;
        if let Some(saved) = saved {
            return Ok(saved.as_deref() == fingerprint);
        }
        let cli = crate::providers::turn_fingerprint(Some(&continue_protocol::TurnProvider::Cli))?;
        self.native_request_context_matches(session_id, fingerprint, fingerprint == cli.as_deref())
    }

    fn native_request_context_matches(
        &self,
        session_id: &str,
        fingerprint: Option<&str>,
        allow_legacy_cli: bool,
    ) -> Result<bool> {
        // Older databases can prove the context only through accepted turns.
        // An empty ledger cannot establish where an open-only session lived.
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests WHERE session_id=?1)",
            [session_id],
            |row| row.get(0),
        )?;
        Ok(exists
            && self.native_title_context_matches(session_id, fingerprint, allow_legacy_cli)?)
    }
    pub fn child_history_cursor(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> Result<crate::agents::ChildHistoryCursor> {
        self.subagent(session_id, task_id)?;
        let data: Option<String> = self
            .db
            .query_row(
                "SELECT cursor FROM subagent_history_sources WHERE session_id=?1 AND task_id=?2",
                params![session_id, task_id],
                |row| row.get(0),
            )
            .optional()?;
        data.map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
            .map(|c| c.unwrap_or_default())
    }
    pub fn cache_child_history(
        &self,
        session_id: &str,
        task_id: &str,
        page: &crate::agents::ChildHistoryPage,
    ) -> Result<()> {
        self.subagent(session_id, task_id)?;
        let tx = self.db.unchecked_transaction()?;
        for e in &page.events {
            if e.session_id != session_id {
                bail!("子智能体过程会话身份不匹配");
            }
            tx.execute("INSERT INTO subagent_history(session_id,task_id,source,seq,at,data) VALUES (?1,?2,'native',?3,?4,?5) ON CONFLICT(session_id,task_id,source,seq) DO NOTHING",params![session_id,task_id,e.seq,e.at,serde_json::to_string(&e.event)?])?;
        }
        tx.execute("INSERT INTO subagent_history_sources(session_id,task_id,cursor) VALUES (?1,?2,?3) ON CONFLICT(session_id,task_id) DO UPDATE SET cursor=excluded.cursor WHERE json_extract(subagent_history_sources.cursor,'$.offset')<=json_extract(excluded.cursor,'$.offset')",params![session_id,task_id,serde_json::to_string(&page.cursor)?])?;
        tx.commit()?;
        Ok(())
    }
    pub fn subagent_history(
        &self,
        session_id: &str,
        task_id: &str,
        after: Option<f64>,
        requested_source: Option<&str>,
        source_has_more: bool,
    ) -> Result<continue_protocol::Response> {
        let task = self.subagent(session_id, task_id)?;
        // Read the original, already-redacted parent tool input independently of UI history pages.
        let mut prompt: Option<String> = if let Some(tool) = task.tool_use_id {
            self.db.query_row(
                "SELECT json_extract(data,'$.input.prompt') FROM events WHERE session_id=?1 AND json_extract(data,'$.kind')='tool' AND json_extract(data,'$.name') IN ('Agent','Task') AND json_extract(data,'$.id')=?2 AND json_type(data,'$.input.prompt')='text' ORDER BY seq DESC LIMIT 1",
                params![session_id, tool], |row| row.get(0),
            ).optional()?.flatten()
        } else {
            None
        };
        if prompt.is_none() && self.session(session_id)?.agent == "opencode" {
            prompt = self
                .db
                .query_row(
                    "SELECT json_extract(data,'$.text') FROM subagent_history
                 WHERE session_id=?1 AND task_id=?2 AND source='native'
                 AND json_extract(data,'$.kind')='user'
                 ORDER BY seq LIMIT 1",
                    params![session_id, task_id],
                    |row| row.get(0),
                )
                .optional()?;
        }
        if prompt
            .as_ref()
            .is_some_and(|text| text.len() > continue_protocol::MAX_FRAME / 2)
        {
            bail!("子智能体任务指令超出传输范围，内容未截断");
        }
        if after.is_some_and(|v| !v.is_finite() || v < 0.0) {
            bail!("子智能体事件游标无效");
        }
        let native:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM subagent_history_sources WHERE session_id=?1 AND task_id=?2) AND EXISTS(SELECT 1 FROM subagent_history WHERE session_id=?1 AND task_id=?2 AND source='native')",params![session_id,task_id],|r|r.get(0))?;
        let stream:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM subagent_history WHERE session_id=?1 AND task_id=?2 AND source='stream')",params![session_id,task_id],|r|r.get(0))?;
        if !native && !stream {
            // Pre-upgrade snapshots are already redacted, but discarded fields
            // cannot be recovered if the owning native context is unavailable.
            let snapshot = self.subagent_transcript(session_id, task_id)?;
            let (events, incomplete) = crate::agents::normalize_child_transcript(
                &self.session(session_id)?.agent,
                snapshot,
            )?;
            let after = if requested_source == Some("legacy") {
                after
            } else {
                None
            };
            let mut page: Vec<Event> = events
                .into_iter()
                .filter(|e| e.seq > after.unwrap_or(-1.0))
                .take(129)
                .collect();
            let has_more = page.len() > 128;
            page.truncate(128);
            let after = page.last().map(|e| e.seq).or(after);
            return Ok(continue_protocol::Response::SubagentHistory {
                prompt,
                events: page,
                has_more,
                after,
                source_has_more: false,
                incomplete,
                source: "legacy".into(),
            });
        }
        let source = if native { "native" } else { "stream" };
        let after = if requested_source == Some(source) {
            after
        } else {
            None
        };
        let mut statement=self.db.prepare("SELECT seq,at,data FROM subagent_history WHERE session_id=?1 AND task_id=?2 AND source=?3 AND seq>?4 ORDER BY seq ASC LIMIT 129")?;
        let mut rows =
            statement.query(params![session_id, task_id, source, after.unwrap_or(-1.0)])?;
        let (mut events, mut bytes, mut has_more) = (Vec::new(), 0, false);
        while let Some(row) = rows.next()? {
            let data: String = row.get(2)?;
            let size = data.len() + session_id.len() + 128;
            if events.len() == 128 || (bytes + size > 256 * 1024 && !events.is_empty()) {
                has_more = true;
                break;
            }
            if size + prompt.as_ref().map_or(0, String::len) > continue_protocol::MAX_FRAME - 8192 {
                bail!("单条子智能体事件超出传输范围，内容未截断");
            }
            bytes += size;
            events.push(Event {
                seq: row.get(0)?,
                session_id: session_id.into(),
                at: row.get(1)?,
                event: self.presentation_event(session_id, &data)?,
                content_size: None,
            });
        }
        let after = events.last().map(|e| e.seq).or(after);
        let cursor = self.child_history_cursor(session_id, task_id)?;
        let incomplete = native
            && ((cursor.has_more && !source_has_more)
                || (cursor.pending_tail && !self.subagent(session_id, task_id)?.status.active()));
        Ok(continue_protocol::Response::SubagentHistory {
            prompt,
            events,
            has_more,
            after,
            source_has_more,
            incomplete,
            source: source.into(),
        })
    }
    pub fn cache_subagent_transcript(
        &self,
        session_id: &str,
        task_id: &str,
        transcript: &crate::agents::ChildTranscript,
    ) -> Result<()> {
        self.subagent(session_id, task_id)?;
        if transcript.0.iter().any(|e| e.session_id != session_id) {
            bail!("子智能体过程会话身份不匹配");
        }
        let data = serde_json::to_string(transcript)?;
        if data.len() > 512 * 1024 || transcript.0.len() > 500 {
            bail!("子智能体过程超出缓存范围");
        }
        self.db.execute("INSERT INTO subagent_native_transcripts(session_id,task_id,data) VALUES (?1,?2,?3) ON CONFLICT(session_id,task_id) DO UPDATE SET data=excluded.data", params![session_id,task_id,data])?;
        Ok(())
    }
    /// Bounded child snapshot; streaming fragments are coalesced on write.
    pub fn subagent_transcript(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> Result<(Vec<Event>, bool)> {
        self.session(session_id)?;
        let cached: Option<String> = self
            .db
            .query_row(
                "SELECT data FROM subagent_native_transcripts WHERE session_id=?1 AND task_id=?2",
                params![session_id, task_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(cached) = cached {
            return Ok(serde_json::from_str(&cached)?);
        }
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM subagents WHERE session_id=?1 AND id=?2)",
            params![session_id, task_id],
            |row| row.get(0),
        )?;
        if !exists {
            bail!("此对话没有对应的子智能体");
        }
        let mut statement = self.db.prepare("SELECT seq,at,data,truncated FROM subagent_events WHERE session_id=?1 AND task_id=?2 ORDER BY seq DESC LIMIT 501")?;
        let mut rows = statement.query(params![session_id, task_id])?;
        let (mut events, mut bytes, mut truncated) = (Vec::new(), 0, false);
        while let Some(row) = rows.next()? {
            let data: String = row.get(2)?;
            if events.len() == 500 || bytes + data.len() + 128 > 256 * 1024 {
                truncated = true;
                break;
            }
            bytes += data.len() + 128;
            truncated |= row.get::<_, bool>(3)?;
            events.push(Event {
                seq: row.get::<_, i64>(0)? as f64,
                session_id: session_id.into(),
                at: row.get(1)?,
                event: self.presentation_event(session_id, &data)?,
                content_size: None,
            });
        }
        events.reverse();
        Ok((events, truncated))
    }
    pub fn event(&self, id: &str, event: EventKind) -> Result<()> {
        self.event_inner(id, event, true)
    }
    fn event_inner(
        &self,
        id: &str,
        mut event: EventKind,
        mark_unread_on_settle: bool,
    ) -> Result<()> {
        if matches!(&event, EventKind::TurnChanges { .. }) {
            crate::snapshot_storage::small_json(&event)?;
        }

        let at = now();
        let tx = self.db.unchecked_transaction()?;
        let mut settled_subagent_was_active = None;
        if let EventKind::Subagent { update } = &mut event {
            let data = tx.query_row("SELECT data FROM subagents WHERE session_id=?1 AND (id=?2 OR native_id=?2 OR (tool_use_id IS NOT NULL AND tool_use_id=?3)) ORDER BY at DESC LIMIT 1", params![id, update.id, update.tool_use_id], |row| row.get::<_, String>(0)).optional()?;
            let existing = data
                .as_deref()
                .map(serde_json::from_str::<Subagent>)
                .transpose()?;
            let existed = existing.is_some();
            let was_active = existing.as_ref().is_some_and(|t| t.status.active());
            let mut task = if let Some(existing) = existing {
                existing
            } else {
                Subagent {
                    id: update.id.clone(),
                    native_id: update.id.clone(),
                    tool_use_id: update.tool_use_id.clone(),
                    title: "子智能体".into(),
                    agent_type: None,
                    status: SubagentStatus::Unknown,
                    summary: None,
                    last_tool: None,
                    started_at: None,
                    updated_at: at,
                }
            };
            task.native_id = update.id.clone();
            if let Some(tool) = &update.tool_use_id {
                task.tool_use_id = Some(tool.clone());
            }
            if let Some(title) = &update.title {
                task.title = title.clone();
            }
            if let Some(agent_type) = &update.agent_type {
                task.agent_type = Some(agent_type.clone());
            }
            if let Some(status) = update.status {
                // Out-of-order progress cannot resurrect a confirmed terminal task.
                if task.status.active()
                    || task.status == SubagentStatus::Unknown
                    || !status.active()
                {
                    task.status = status;
                }
                if status.active() && task.started_at.is_none() {
                    task.started_at = Some(at);
                }
            }
            if let Some(summary) = &update.summary {
                task.summary = Some(summary.clone());
            }
            if let Some(tool) = &update.last_tool {
                task.last_tool = Some(tool.clone());
            }
            task.updated_at = at;
            tx.execute("INSERT INTO subagents(session_id,id,native_id,tool_use_id,active,at,data) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(session_id,id) DO UPDATE SET native_id=excluded.native_id,tool_use_id=excluded.tool_use_id,active=excluded.active,at=excluded.at,data=excluded.data", params![id, task.id, task.native_id, task.tool_use_id, task.status.active(), at, serde_json::to_string(&task)?])?;
            update.id = task.id;
            if mark_unread_on_settle
                && (was_active || !existed)
                && matches!(
                    task.status,
                    SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Stopped
                )
            {
                settled_subagent_was_active = Some(was_active);
            }
        }
        tx.execute(
            "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
            params![id, at, serde_json::to_string(&event)?],
        )?;
        index_event(&tx, id, &event)?;
        if let Some(was_active) = settled_subagent_was_active {
            Self::mark_idle_owner_unread_in_tx(&tx, id, false, !was_active)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn events_batch(&self, id: &str, mut batch: Vec<EventKind>) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        if batch.len() == 1 {
            return self.event(id, batch.pop().unwrap());
        }
        for event in &batch {
            if matches!(event, EventKind::TurnChanges { .. }) {
                crate::snapshot_storage::small_json(event)?;
            }
        }
        let at = now();
        let tx = self.db.unchecked_transaction()?;
        let mut any_settled_subagent = false;
        let mut settled_subagent_was_active = false;
        for mut event in batch {
            if let EventKind::Subagent { update } = &mut event {
                let data = tx
                    .query_row(
                        "SELECT data FROM subagents WHERE session_id=?1 AND (id=?2 OR native_id=?2 OR (tool_use_id IS NOT NULL AND tool_use_id=?3)) ORDER BY at DESC LIMIT 1",
                        params![id, update.id, update.tool_use_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?;
                let existing = data
                    .as_deref()
                    .map(serde_json::from_str::<Subagent>)
                    .transpose()?;
                let existed = existing.is_some();
                let was_active = existing.as_ref().is_some_and(|t| t.status.active());
                let mut task = if let Some(existing) = existing {
                    existing
                } else {
                    Subagent {
                        id: update.id.clone(),
                        native_id: update.id.clone(),
                        tool_use_id: update.tool_use_id.clone(),
                        title: "子智能体".into(),
                        agent_type: None,
                        status: SubagentStatus::Unknown,
                        summary: None,
                        last_tool: None,
                        started_at: None,
                        updated_at: at,
                    }
                };
                task.native_id = update.id.clone();
                if let Some(tool) = &update.tool_use_id {
                    task.tool_use_id = Some(tool.clone());
                }
                if let Some(title) = &update.title {
                    task.title = title.clone();
                }
                if let Some(agent_type) = &update.agent_type {
                    task.agent_type = Some(agent_type.clone());
                }
                if let Some(status) = update.status {
                    if task.status.active()
                        || task.status == SubagentStatus::Unknown
                        || !status.active()
                    {
                        task.status = status;
                    }
                    if status.active() && task.started_at.is_none() {
                        task.started_at = Some(at);
                    }
                }
                if let Some(summary) = &update.summary {
                    task.summary = Some(summary.clone());
                }
                if let Some(tool) = &update.last_tool {
                    task.last_tool = Some(tool.clone());
                }
                task.updated_at = at;
                tx.execute(
                    "INSERT INTO subagents(session_id,id,native_id,tool_use_id,active,at,data) VALUES (?1,?2,?3,?4,?5,?6,?7)
                     ON CONFLICT(session_id,id) DO UPDATE SET native_id=excluded.native_id,tool_use_id=excluded.tool_use_id,active=excluded.active,at=excluded.at,data=excluded.data",
                    params![
                        id,
                        task.id,
                        task.native_id,
                        task.tool_use_id,
                        task.status.active(),
                        at,
                        serde_json::to_string(&task)?
                    ],
                )?;
                update.id = task.id;
                if (was_active || !existed)
                    && matches!(
                        task.status,
                        SubagentStatus::Completed
                            | SubagentStatus::Failed
                            | SubagentStatus::Stopped
                    )
                {
                    any_settled_subagent = true;
                    settled_subagent_was_active |= was_active;
                }
            }
            tx.execute(
                "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
                params![id, at, serde_json::to_string(&event)?],
            )?;
            index_event(&tx, id, &event)?;
        }
        if any_settled_subagent {
            Self::mark_idle_owner_unread_in_tx(&tx, id, false, !settled_subagent_was_active)?;
        }
        tx.commit()?;
        Ok(())
    }
    fn collect_snapshot_garbage(
        &self,
        only_older_than: Option<std::time::SystemTime>,
    ) -> Result<()> {
        let mut keys = std::collections::HashSet::new();
        for query in [
            "SELECT data FROM task_baselines",
            "SELECT baseline FROM turn_changes WHERE baseline IS NOT NULL",
        ] {
            let mut statement = self.db.prepare(query)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let data: String = row.get(0)?;
                let mut snapshot: crate::task_changes::Snapshot = serde_json::from_str(&data)?;
                snapshot.attach(&self.snapshot_dir);
                snapshot.referenced_objects(&mut keys)?;
            }
        }
        let mut statement = self
            .db
            .prepare("SELECT data FROM turn_changes WHERE data IS NOT NULL")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let data: String = row.get(0)?;
            let mut turn: crate::task_changes::FrozenTurn = serde_json::from_str(&data)?;
            turn.attach(&self.snapshot_dir);
            turn.referenced_objects(&mut keys)?;
        }
        // Unknown files and the append-only legacy archive are never touched.
        // Deferred background GC additionally ignores any object written at or after
        // `only_older_than` so concurrent in-flight captures are never collected.
        for entry in std::fs::read_dir(&self.snapshot_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(key) = name.to_str() else {
                continue;
            };
            if key.len() == 64
                && key.bytes().all(|b| b.is_ascii_hexdigit())
                && entry.file_type()?.is_file()
                && !keys.contains(key)
            {
                if let Some(cutoff) = only_older_than {
                    let is_older = entry
                        .metadata()
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .is_some_and(|mtime| mtime < cutoff);
                    if !is_older {
                        continue;
                    }
                    let _ =
                        crate::snapshot_storage::remove_unreferenced_if_unused(&entry.path(), key);
                } else {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }
    pub fn baseline(&self, id: &str) -> Result<Option<crate::task_changes::Snapshot>> {
        self.session(id)?;
        self.db
            .query_row(
                "SELECT data FROM task_baselines WHERE session_id=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| {
                let mut snapshot: crate::task_changes::Snapshot = serde_json::from_str(&s)?;
                snapshot.attach(&self.snapshot_dir);
                Ok::<_, anyhow::Error>(snapshot)
            })
            .transpose()
    }
    pub fn save_baseline(&self, id: &str, snapshot: &crate::task_changes::Snapshot) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO task_baselines(session_id,data) VALUES (?1,?2)",
            params![id, crate::snapshot_storage::small_json(snapshot)?],
        )?;
        Ok(())
    }
    pub fn save_turn_baseline(
        &self,
        id: &str,
        request_id: &str,
        baseline: &crate::task_changes::Snapshot,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO turn_changes(session_id,request_id,baseline) VALUES (?1,?2,?3)",
            params![
                id,
                request_id,
                crate::snapshot_storage::small_json(baseline)?
            ],
        )?;
        Ok(())
    }
    pub fn pending_turn(
        &self,
        id: &str,
    ) -> Result<Option<(String, crate::task_changes::Snapshot)>> {
        self.db.query_row("SELECT request_id,baseline FROM turn_changes WHERE session_id=?1 AND baseline IS NOT NULL ORDER BY rowid DESC LIMIT 1",[id],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?
            .map(|(id,data)| {let mut snapshot:crate::task_changes::Snapshot=serde_json::from_str(&data)?;snapshot.attach(&self.snapshot_dir);Ok((id,snapshot))}).transpose()
    }
    pub fn finish_turn(&self, id: &str, turn: &crate::task_changes::FrozenTurn) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let updated = tx.execute("UPDATE turn_changes SET baseline=NULL,data=?3 WHERE session_id=?1 AND request_id=?2 AND baseline IS NOT NULL",
            params![id,turn.changes.request_id,crate::snapshot_storage::small_json(turn)?])?;
        if updated == 1 {
            tx.execute(
                "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
                params![
                    id,
                    now(),
                    crate::snapshot_storage::small_json(&EventKind::TurnChanges {
                        changes: turn.changes.clone()
                    })?
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn turn_changes(
        &self,
        id: &str,
        request_id: &str,
    ) -> Result<crate::task_changes::FrozenTurn> {
        self.session(id)?;
        let data: Option<String> = self
            .db
            .query_row(
                "SELECT data FROM turn_changes WHERE session_id=?1 AND request_id=?2",
                params![id, request_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let mut turn: crate::task_changes::FrozenTurn =
            serde_json::from_str(&data.context("此轮尚未结束或没有保存变更快照")?)?;
        turn.attach(&self.snapshot_dir);
        turn.refresh_undo_availability();
        Ok(turn)
    }
    pub fn last_turn_changes(&self, id: &str) -> Result<Option<crate::task_changes::FrozenTurn>> {
        self.session(id)?;
        let request_id: Option<String> = self.db.query_row(
            "SELECT request_id FROM turn_changes WHERE session_id=?1 AND data IS NOT NULL ORDER BY rowid DESC LIMIT 1",
            [id], |row| row.get(0),
        ).optional()?;
        request_id
            .map(|request_id| self.turn_changes(id, &request_id))
            .transpose()
    }
    /// Called before any native operation that may write. Zero is reserved for
    /// an admitted side request that has not reached this point.
    pub fn start_side_write(&self, request_id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE requests SET side_write_start=COALESCE((SELECT MAX(seq) FROM events),0),
                 side_write_end=NULL WHERE id=?1 AND side_write_end=0",
            [request_id],
        )?;
        Ok(())
    }
    /// Open/recovery has no user request, but native startup hooks can still write.
    /// Keep a separate identity instead of reopening an already verified interval.
    pub fn start_side_launch_write(&self, session_id: &str) -> Result<Option<String>> {
        if self.side_parent(session_id)?.is_none() {
            return Ok(None);
        }
        let id = Uuid::new_v4().to_string();
        self.db.execute(
            "INSERT INTO side_launch_writes(id,session_id,start_seq)
             VALUES (?1,?2,COALESCE((SELECT MAX(seq) FROM events),0))",
            params![id, session_id],
        )?;
        Ok(Some(id))
    }
    pub fn pending_side_write(&self, session_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT id FROM (
                 SELECT r.id,COALESCE(r.side_write_start,
                    (SELECT MIN(seq) FROM events WHERE session_id=r.session_id
                     AND json_extract(data,'$.kind')='user'
                     AND json_extract(data,'$.request_id')=r.id),0) AS start_seq,
                    0 AS launch_order
                 FROM side_chats c JOIN requests r ON r.session_id=c.session_id
                 WHERE c.session_id=?1 AND r.permission_mode IS NOT NULL
                 AND r.side_write_end IS NOT 0 AND r.side_write_verified_end IS NULL
                 UNION ALL
                 SELECT id,start_seq,rowid AS launch_order FROM side_launch_writes
                 WHERE session_id=?1 AND verified_end IS NULL)
                 ORDER BY start_seq DESC,launch_order DESC LIMIT 1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn check_side_write_confirmation(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<bool> {
        if self.side_parent(session_id)?.is_none() {
            bail!("此操作仅适用于侧边聊天");
        }
        if self.session(session_id)?.status.active() {
            bail!("请先停止侧边聊天，再确认后台写入已结束");
        }
        let pending = self.pending_side_write(session_id)?;
        if pending.as_deref() == Some(request_id) {
            return Ok(true);
        }
        if pending.is_none()
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM requests WHERE id=?1 AND session_id=?2
                        AND side_write_verified_end IS NOT NULL
                    UNION ALL SELECT 1 FROM side_launch_writes WHERE id=?1 AND session_id=?2
                        AND verified_end IS NOT NULL)",
                params![request_id, session_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(false);
        }
        bail!("后台写入记录已变化，请重新核对后确认");
    }
    pub fn confirm_side_writes_ended(&self, session_id: &str, request_id: &str) -> Result<Session> {
        if !self.check_side_write_confirmation(session_id, request_id)? {
            return self.session(session_id);
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE requests SET side_write_verified_end=COALESCE((SELECT MAX(seq) FROM events),0),
                side_write_end=COALESCE((SELECT MAX(seq) FROM events),0)
             WHERE session_id=?1 AND permission_mode IS NOT NULL
                AND side_write_end IS NOT 0 AND side_write_verified_end IS NULL",
            [session_id],
        )?;
        tx.execute(
            "UPDATE side_launch_writes SET verified_end=COALESCE((SELECT MAX(seq) FROM events),0)
             WHERE session_id=?1 AND verified_end IS NULL",
            [session_id],
        )?;
        tx.commit()?;
        self.session(session_id)
    }
    pub fn active_side_chat_status(&self, parent_id: &str) -> Result<Option<Status>> {
        let raw: Option<String> = self
            .db
            .query_row(
                "SELECT json_extract(s.data, '$.status')
                 FROM side_chats c
                 JOIN sessions s ON s.id = c.session_id
                 WHERE c.parent_id = ?1
                   AND json_extract(s.data, '$.status') IN ('running', 'waiting')
                 ORDER BY CASE json_extract(s.data, '$.status') WHEN 'running' THEN 0 ELSE 1 END
                 LIMIT 1",
                [parent_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match raw.as_deref() {
            Some("running") => Some(Status::Running),
            Some("waiting") => Some(Status::Waiting),
            _ => None,
        })
    }
    pub fn project_session_recovery(&self, session: &mut Session) -> Result<()> {
        session.parent_session_id = self
            .side_parent(&session.id)?
            .map(|(parent_id, _)| parent_id);
        session.side_chat_status = if session.parent_session_id.is_none() {
            self.active_side_chat_status(&session.id)?
        } else {
            None
        };
        session.side_write_pending = self.pending_side_write(&session.id)?;
        session.agent_close_pending = match self
            .db
            .prepare_cached("SELECT close_id FROM unconfirmed_agent_closes WHERE session_id=?1")?
            .query_row([&session.id], |row| row.get(0))
            .optional()?
        {
            Some(close_id) => Some(close_id),
            None => self
                .db
                .prepare_cached(
                    "SELECT close_id FROM unconfirmed_background_writes WHERE session_id=?1",
                )?
                .query_row([&session.id], |row| row.get(0))
                .optional()?,
        };
        Ok(())
    }

    /// Populate live recovery projections for a whole slice of sessions without N+1 queries.
    pub fn project_session_recovery_batch(&self, sessions: &mut [Session]) -> Result<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        if sessions.len() == 1 {
            return self.project_session_recovery(&mut sessions[0]);
        }
        use std::collections::HashMap;

        let mut parent_by_child: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = self
                .db
                .prepare_cached("SELECT session_id, parent_id FROM side_chats")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (child, parent) = row?;
                parent_by_child.insert(child, parent);
            }
        }

        let mut active_side_by_parent: HashMap<String, Status> = HashMap::new();
        if !parent_by_child.is_empty() {
            let mut stmt = self.db.prepare_cached(
                "SELECT c.parent_id, json_extract(s.data, '$.status')
                 FROM side_chats c
                 JOIN sessions s ON s.id = c.session_id
                 WHERE json_extract(s.data, '$.status') IN ('running', 'waiting')",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (parent, raw_status) = row?;
                let next = match raw_status.as_str() {
                    "running" => Status::Running,
                    "waiting" => Status::Waiting,
                    _ => continue,
                };
                match active_side_by_parent.get(&parent) {
                    Some(Status::Running) => {}
                    _ => {
                        active_side_by_parent.insert(parent, next);
                    }
                }
            }
        }

        let mut pending_side_writes: HashMap<String, (i64, i64, String)> = HashMap::new();
        if !parent_by_child.is_empty() {
            let mut stmt = self.db.prepare_cached(
                "SELECT c.session_id, r.id, COALESCE(r.side_write_start,
                    (SELECT MIN(seq) FROM events WHERE session_id=r.session_id
                     AND json_extract(data,'$.kind')='user'
                     AND json_extract(data,'$.request_id')=r.id), 0) AS start_seq,
                    0 AS launch_order
                 FROM side_chats c JOIN requests r ON r.session_id=c.session_id
                 WHERE r.permission_mode IS NOT NULL
                   AND r.side_write_end IS NOT 0 AND r.side_write_verified_end IS NULL
                 UNION ALL
                 SELECT session_id, id, start_seq, rowid AS launch_order
                 FROM side_launch_writes
                 WHERE verified_end IS NULL",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (sid, req_id, start_seq, launch_order) = row?;
                let replace =
                    pending_side_writes
                        .get(&sid)
                        .is_none_or(|(prev_seq, prev_order, _)| {
                            (start_seq, launch_order) > (*prev_seq, *prev_order)
                        });
                if replace {
                    pending_side_writes.insert(sid, (start_seq, launch_order, req_id));
                }
            }
        }

        let mut close_pending: HashMap<String, String> = HashMap::new();
        {
            let mut bg_stmt = self
                .db
                .prepare_cached("SELECT session_id, close_id FROM unconfirmed_background_writes")?;
            let rows = bg_stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (sid, cid) = row?;
                close_pending.insert(sid, cid);
            }
            // `unconfirmed_agent_closes` takes precedence over `unconfirmed_background_writes`.
            let mut agent_stmt = self
                .db
                .prepare_cached("SELECT session_id, close_id FROM unconfirmed_agent_closes")?;
            let rows = agent_stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (sid, cid) = row?;
                close_pending.insert(sid, cid);
            }
        }

        for session in sessions {
            session.parent_session_id = parent_by_child.get(&session.id).cloned();
            session.side_chat_status = if session.parent_session_id.is_none() {
                active_side_by_parent.get(&session.id).cloned()
            } else {
                None
            };
            session.side_write_pending = pending_side_writes
                .get(&session.id)
                .map(|(_, _, req_id)| req_id.clone());
            session.agent_close_pending = close_pending.get(&session.id).cloned();
        }
        Ok(())
    }
    pub fn unconfirmed_agent_close(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT reason FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn unconfirmed_background_write(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT reason FROM unconfirmed_background_writes WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub(crate) fn promote_unconfirmed_close_in_tx(
        tx: &rusqlite::Transaction<'_>,
        id: &str,
    ) -> Result<()> {
        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT reason, close_id FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((reason, close_id)) = existing {
            let token = close_id
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            tx.execute(
                "INSERT INTO unconfirmed_background_writes(session_id,reason,close_id) VALUES (?1,?2,?3)
                 ON CONFLICT(session_id) DO UPDATE SET reason=excluded.reason,close_id=excluded.close_id",
                params![id, reason, token],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO unconfirmed_write_windows(close_id,session_id,start_seq,verified_end)
                 VALUES (?1,?2,COALESCE((SELECT MAX(seq) FROM events),0),NULL)",
                params![token, id],
            )?;
            tx.execute(
                "DELETE FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
            )?;
        }
        Ok(())
    }
    pub fn promote_unconfirmed_close_to_background_write(&self, id: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        Self::promote_unconfirmed_close_in_tx(&tx, id)?;
        tx.commit()?;
        Ok(())
    }
    pub fn has_any_unconfirmed_activity(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM unconfirmed_agent_closes
                UNION ALL
                SELECT 1 FROM unconfirmed_background_writes
            )",
            [],
            |row| row.get(0),
        )?)
    }
    pub fn turn_overlaps_unconfirmed_writes(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<bool> {
        if self.has_any_unconfirmed_activity()? {
            return Ok(true);
        }
        Ok(self.db.query_row(
            "WITH turn_bounds AS (
                SELECT
                    COALESCE((SELECT MIN(seq) FROM events WHERE session_id=?1
                        AND json_extract(data,'$.kind') IN ('user','queued_message_sent')
                        AND json_extract(data,'$.request_id')=?2), 0) AS start_seq,
                    COALESCE((SELECT MAX(seq) FROM events), 0) AS current_seq
            )
            SELECT EXISTS(
                SELECT 1 FROM unconfirmed_write_windows w CROSS JOIN turn_bounds t
                WHERE w.verified_end IS NULL
                   OR (w.start_seq <= t.current_seq AND w.verified_end >= t.start_seq)
            )",
            params![session_id, request_id],
            |row| row.get(0),
        )?)
    }
    pub fn overlapping_unconfirmed_write(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "WITH main_turn AS (
                    SELECT
                        COALESCE((SELECT MIN(seq) FROM events WHERE session_id=?1
                            AND json_extract(data,'$.kind') IN ('user','queued_message_sent')
                            AND json_extract(data,'$.request_id')=?2), 0) AS start_seq,
                        (SELECT MIN(seq) FROM events WHERE session_id=?1
                            AND json_extract(data,'$.kind')='turn_changes'
                            AND json_extract(data,'$.changes.request_id')=?2) AS end_seq
                )
                SELECT w.session_id FROM unconfirmed_write_windows w CROSS JOIN main_turn t
                WHERE w.verified_end IS NULL
                   OR ((t.end_seq IS NULL OR w.start_seq < t.end_seq) AND w.verified_end >= t.start_seq)
                LIMIT 1",
                params![session_id, request_id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn check_no_unconfirmed_closes(&self) -> Result<()> {
        let pending: Option<String> = self
            .db
            .query_row(
                "SELECT session_id FROM unconfirmed_agent_closes
                 UNION ALL
                 SELECT session_id FROM unconfirmed_background_writes
                 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = pending {
            bail!("会话（{id}）的原生关闭状态待确认，请核对后再撤销");
        }
        Ok(())
    }
    pub fn record_unconfirmed_agent_close(&self, id: &str, reason: &str) -> Result<()> {
        let close_id = Uuid::new_v4().to_string();
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,?2,?3)
             ON CONFLICT(session_id) DO UPDATE SET reason=excluded.reason,close_id=excluded.close_id",
            params![id, reason, close_id],
        )?;
        tx.execute(
            "INSERT INTO unconfirmed_write_windows(close_id,session_id,start_seq,verified_end)
             VALUES (?1,?2,COALESCE((SELECT MAX(seq) FROM events),0),NULL)",
            params![close_id, id],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn clear_unconfirmed_agent_close(&self, id: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let close_id: Option<String> = tx
            .query_row(
                "SELECT close_id FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        tx.execute(
            "DELETE FROM unconfirmed_agent_closes WHERE session_id=?1",
            [id],
        )?;
        if let Some(close_id) = close_id {
            tx.execute(
                "DELETE FROM unconfirmed_write_windows WHERE close_id=?1 AND verified_end IS NULL",
                [close_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn confirm_agent_closed(&self, id: &str, close_id: &str) -> Result<Session> {
        let session = self.session(id)?;
        if session.status.active() {
            bail!("会话仍在执行，无法确认关闭");
        }
        let tx = self.db.unchecked_transaction()?;
        let current_close_id: Option<String> = match tx
            .query_row(
                "SELECT close_id FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        {
            Some(token) => Some(token),
            None => tx
                .query_row(
                    "SELECT close_id FROM unconfirmed_background_writes WHERE session_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?,
        };
        if let Some(expected) = current_close_id {
            if expected != close_id {
                bail!("关闭记录已变化，请重新核对");
            }
            tx.execute(
                "DELETE FROM unconfirmed_agent_closes WHERE session_id=?1",
                [id],
            )?;
            tx.execute(
                "DELETE FROM unconfirmed_background_writes WHERE session_id=?1",
                [id],
            )?;
            tx.execute(
                "UPDATE unconfirmed_write_windows
                 SET verified_end=COALESCE((SELECT MAX(seq) FROM events),0)
                 WHERE session_id=?1 AND verified_end IS NULL",
                [id],
            )?;
        }
        tx.commit()?;
        self.session(id)
    }
    pub fn mark_side_write_not_started(&self, request_id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE requests SET side_write_start=NULL,side_write_end=0
             WHERE id=?1 AND side_write_start IS NOT NULL AND side_write_end IS NULL",
            [request_id],
        )?;
        self.db.execute(
            "DELETE FROM side_launch_writes WHERE id=?1 AND verified_end IS NULL",
            [request_id],
        )?;
        Ok(())
    }
    /// Native permissions can allow writes outside the project's canonical root.
    /// Unknown ends block restoration now, even when they started after capture.
    /// Verified ends still protect historically overlapping changes host-wide.
    pub fn overlapping_side_chat(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<Option<(String, bool)>> {
        Ok(self.db.query_row(
            "WITH main_turn AS (
                SELECT
                    (SELECT MIN(seq) FROM events WHERE session_id=?1 AND json_extract(data,'$.kind')='user'
                        AND json_extract(data,'$.request_id')=?2) AS start_seq,
                    (SELECT MIN(seq) FROM events WHERE session_id=?1 AND json_extract(data,'$.kind')='turn_changes'
                        AND json_extract(data,'$.changes.request_id')=?2) AS end_seq
            ), writes AS (
            SELECT side.session_id, COALESCE(r.side_write_start, admitted.seq) AS start_seq,
                r.side_write_verified_end AS verified_end FROM side_chats side
                JOIN events admitted ON admitted.session_id=side.session_id AND json_extract(admitted.data,'$.kind')='user'
                JOIN requests r ON r.session_id=side.session_id AND r.id=json_extract(admitted.data,'$.request_id')
                WHERE r.permission_mode IS NOT NULL AND r.side_write_end IS NOT 0
            UNION ALL SELECT session_id,start_seq,verified_end FROM side_launch_writes)
            SELECT writes.session_id, writes.verified_end IS NULL FROM writes CROSS JOIN main_turn
                WHERE writes.session_id!=?1 AND (writes.verified_end IS NULL
                    OR (writes.start_seq < main_turn.end_seq AND writes.verified_end >= main_turn.start_seq))
                LIMIT 1",
            params![session_id, request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?)
    }
    /// Checks both durable admission ledgers globally in one SQLite read snapshot.
    /// Queue tombstones and unknown statuses still reserve the request identity.
    /// This is only a point-in-time absence check, not proof of a timed-out send's outcome.
    pub fn request_identity_absent(&mut self, request_id: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM requests WHERE id=?1)
                    AND NOT EXISTS(SELECT 1 FROM message_queue WHERE request_id=?1)",
                [request_id],
                |row| row.get(0),
            )
            .context("读取请求持久化身份失败")
    }
    pub fn latest_request(&self, id: &str) -> Result<String> {
        self.db
            .query_row(
                "SELECT id FROM requests WHERE session_id=?1 ORDER BY rowid DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .map_err(Into::into)
    }
    pub fn update_turn(&self, id: &str, turn: &crate::task_changes::FrozenTurn) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        if tx.execute("UPDATE turn_changes SET data=?3 WHERE session_id=?1 AND request_id=?2 AND data IS NOT NULL",
            params![id,turn.changes.request_id,crate::snapshot_storage::small_json(turn)?])? != 1 { bail!("本轮变更记录缺失"); }
        tx.execute(
            "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
            params![
                id,
                now(),
                crate::snapshot_storage::small_json(&EventKind::TurnChanges {
                    changes: turn.changes.clone()
                })?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Durable admission evidence survives stop, close and daemon restart.
    #[cfg(test)]
    pub fn has_admitted_request(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests WHERE session_id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }
    pub fn record_confirmed_not_started(
        &self,
        session_id: &str,
        request_id: &str,
        evidence: ConfirmedNotStarted,
    ) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE requests SET confirmed_not_started=?3 WHERE session_id=?1 AND id=?2
             AND confirmed_not_started IS NULL",
            params![session_id, request_id, evidence.as_str()],
        )?;
        if changed != 1 {
            bail!("Agent 未启动证据未能保存到当前请求；不能确认安全重试");
        }
        Ok(())
    }
    /// Atomically persists a pre-launch cancellation in one immediate write transaction:
    /// marks `request_id` as `CancelledBeforeLaunch`, pauses the session queue if not
    /// already paused, updates `sessions.status` to `Stopped` (preserving `unread`
    /// semantics), and appends the `State(Stopped)` event. Either every write commits
    /// together or SQLite rolls back completely so subsequent retries remain safe.
    pub fn finalize_pre_launch_stop(
        &mut self,
        session_id: &str,
        request_id: &str,
        pause_reason: &str,
        stop_message: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE requests SET confirmed_not_started=?3 WHERE session_id=?1 AND id=?2
             AND confirmed_not_started IS NULL",
            params![
                session_id,
                request_id,
                ConfirmedNotStarted::CancelledBeforeLaunch.as_str(),
            ],
        )?;
        if changed != 1 {
            bail!("Agent 未启动证据未能保存到当前请求；不能确认安全重试");
        }
        let already_paused: bool = tx
            .query_row(
                "SELECT paused FROM message_queue_state WHERE session_id=?1",
                [session_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !already_paused {
            tx.execute(
                "INSERT INTO message_queue_state(session_id,paused,reason) VALUES (?1,1,?2)
                 ON CONFLICT(session_id) DO UPDATE SET paused=1,reason=excluded.reason",
                params![session_id, pause_reason],
            )?;
        }
        let raw_session: String = tx
            .query_row("SELECT data FROM sessions WHERE id=?1", [session_id], |r| {
                r.get(0)
            })
            .optional()?
            .context("会话不存在")?;
        let mut session: Session = serde_json::from_str(&raw_session)?;
        let was_active = session.status.active();
        if was_active {
            session.unread = true;
        }
        session.status = Status::Stopped;
        tx.execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            params![session_id, serde_json::to_string(&session)?],
        )?;
        tx.execute(
            "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
            params![
                session_id,
                now(),
                serde_json::to_string(&EventKind::State {
                    status: Status::Stopped,
                    message: Some(stop_message.into()),
                })?
            ],
        )?;
        if was_active {
            Self::mark_idle_owner_unread_in_tx(&tx, session_id, true, false)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// NULL and unrecognized evidence remain conservative, including old rows.
    pub fn has_possibly_started_request(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests WHERE session_id=?1
             AND confirmed_not_started IS NOT 'enoent'
             AND confirmed_not_started IS NOT 'e2big'
             AND confirmed_not_started IS NOT 'cancelled_before_launch')",
            [id],
            |row| row.get(0),
        )?)
    }
    /// True when the session has exactly one request that was not proven unlaunched,
    /// allowing the first actually-executing turn to establish the task-level baseline
    /// while keeping legacy sessions (whose historical rows have NULL evidence) conservative.
    pub fn first_request(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM requests WHERE session_id=?1
             AND confirmed_not_started IS NOT 'enoent'
             AND confirmed_not_started IS NOT 'e2big'
             AND confirmed_not_started IS NOT 'cancelled_before_launch'",
            [id],
            |r| r.get::<_, u32>(0),
        )? == 1)
    }
    pub fn observe_tool(&self, session: &str, id: &str, name: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        index_tool(&tx, session, id, name)?;
        tx.commit()?;
        Ok(())
    }
    pub fn sources(&self, session: &str) -> Result<(Vec<continue_protocol::TaskSource>, bool)> {
        self.session(session)?;
        // Bounded lazy indexing supports older histories without inventing sources.
        let history = self.db.prepare("SELECT data FROM events WHERE session_id=?1 AND json_extract(data,'$.kind') IN ('user','queued_message_sent','tool') ORDER BY seq DESC LIMIT 257")?.query_map([session], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut partial = history.len() > 256;
        let tx = self.db.unchecked_transaction()?;
        for data in history.iter().take(256).rev() {
            let event: EventKind = serde_json::from_str(data)?;
            index_event(&tx, session, &event)?;
        }
        tx.commit()?;
        let rows = self
            .db
            .prepare(
                "SELECT data FROM task_sources WHERE session_id=?1 ORDER BY at DESC,id LIMIT 129",
            )?
            .query_map([session], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        partial |= rows.len() > 128;
        Ok((
            rows.iter()
                .take(128)
                .map(|row| serde_json::from_str(row).map_err(Into::into))
                .collect::<Result<_>>()?,
            partial,
        ))
    }
    pub fn grant_reference(&self, project: &str, path: &str, directory: bool) -> Result<()> {
        let changed = self.db.execute(
            "INSERT INTO reference_access(project_id,path,directory)
            SELECT ?1,?2,?3 WHERE (SELECT COUNT(*) FROM reference_access WHERE project_id=?1)<512
            OR EXISTS(SELECT 1 FROM reference_access WHERE project_id=?1 AND path=?2)
            ON CONFLICT(project_id,path) DO UPDATE SET directory=excluded.directory",
            params![project, path, directory],
        )?;
        if changed == 0 {
            bail!("可预览的项目外文件数量已达上限");
        }
        Ok(())
    }
    pub fn reference_access(
        &self,
        project: &str,
    ) -> Result<(Vec<continue_protocol::FileEntry>, bool)> {
        self.project(project)?;
        let mut query = self.db.prepare("SELECT path,directory FROM reference_access WHERE project_id=?1 ORDER BY path LIMIT 513")?;
        let rows = query.query_map([project], |r| {
            let path: String = r.get(0)?;
            Ok(continue_protocol::FileEntry {
                name: Path::new(&path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone()),
                path,
                directory: r.get(1)?,
            })
        })?;
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut truncated = false;
        for row in rows {
            let entry = row?;
            bytes += serde_json::to_vec(&entry)?.len();
            if entries.len() == 512 || bytes > continue_protocol::MAX_FRAME / 2 {
                truncated = true;
                break;
            }
            entries.push(entry);
        }
        Ok((entries, truncated))
    }
    pub fn revoke_reference_access(&self, project: &str, path: &str) -> Result<bool> {
        self.project(project)?;
        // Delete the recorded canonical key even if the file was moved or removed.
        let removed = self.db.execute(
            "DELETE FROM reference_access WHERE project_id=?1 AND path=?2",
            params![project, path],
        )?;
        Ok(removed != 0)
    }
    pub fn reference_allowed(&self, project: &str, target: &Path) -> Result<bool> {
        let rows = self
            .db
            .prepare("SELECT path,directory FROM reference_access WHERE project_id=?1 ORDER BY path LIMIT 512")?
            .query_map([project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .iter()
            .any(|(path, dir)| target == Path::new(path) || (*dir && target.starts_with(path))))
    }
    pub fn state(&mut self, id: &str, status: Status, message: Option<String>) -> Result<()> {
        let mut session = self.session(id)?;
        let settled_from_active = session.status.active()
            && matches!(status, Status::Completed | Status::Failed | Status::Stopped);
        if settled_from_active {
            session.unread = true;
        }
        session.status = status.clone();
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            params![id, serde_json::to_string(&session)?],
        )?;
        tx.execute(
            "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
            params![
                id,
                now(),
                serde_json::to_string(&EventKind::State { status, message })?
            ],
        )?;
        if settled_from_active {
            Self::mark_idle_owner_unread_in_tx(&tx, id, true, false)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Checks durable request identity before current launch configuration is consulted.
    #[allow(clippy::too_many_arguments)]
    pub fn already_accepted(
        &self,
        id: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
        effort: Option<Effort>,
        provider_fingerprint: Option<&str>,
        permission_mode: Option<&str>,
    ) -> Result<bool> {
        if request_id.is_empty()
            || request_id.len() > 100
            || text.trim().is_empty()
            || text.len() > 128 * 1024
        {
            bail!("任务内容或请求 ID 无效（输入上限 128 KiB）");
        }
        let existing = self
            .db
            .query_row(
                "SELECT session_id,text,model,effort,provider_fingerprint,permission_mode FROM requests WHERE id=?1",
                [request_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()?;
        if let Some((
            session,
            previous,
            previous_model,
            previous_effort,
            previous_provider,
            previous_permission,
        )) = existing
        {
            if session != id
                || previous != text
                || previous_model.as_deref() != model
                || previous_effort.as_deref() != effort.map(Effort::as_str)
                || previous_permission.as_deref() != permission_mode
            {
                bail!("请求 ID 已被其他任务使用");
            }
            if previous_provider.as_deref() != provider_fingerprint {
                bail!("此请求已接受，但 Provider 配置已改变；请核对原请求状态后再发送新消息");
            }
            return Ok(true);
        }
        Ok(false)
    }
    /// Returns false for an exact already-accepted request; conflicting reuse fails.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        id: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
        effort: Option<Effort>,
        provider_fingerprint: Option<&str>,
        permission_mode: Option<&str>,
    ) -> Result<bool> {
        Ok(self
            .begin_with_source(
                id,
                request_id,
                text,
                model,
                effort,
                provider_fingerprint,
                permission_mode,
            )?
            .is_some())
    }
    /// Capture the source User row at durable admission, without scanning history.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn begin_with_source(
        &mut self,
        id: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
        effort: Option<Effort>,
        provider_fingerprint: Option<&str>,
        permission_mode: Option<&str>,
    ) -> Result<Option<f64>> {
        self.begin_with_source_and_promote(
            id,
            request_id,
            text,
            model,
            effort,
            provider_fingerprint,
            permission_mode,
            false,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn begin_with_source_and_promote(
        &mut self,
        id: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
        effort: Option<Effort>,
        provider_fingerprint: Option<&str>,
        permission_mode: Option<&str>,
        promote_unconfirmed_close: bool,
    ) -> Result<Option<f64>> {
        self.begin_with_source_and_promote_checked(
            id,
            request_id,
            text,
            model,
            effort,
            provider_fingerprint,
            permission_mode,
            promote_unconfirmed_close,
            &|| Ok(()),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn begin_with_source_and_promote_checked(
        &mut self,
        id: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
        effort: Option<Effort>,
        provider_fingerprint: Option<&str>,
        permission_mode: Option<&str>,
        promote_unconfirmed_close: bool,
        pre_commit_check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<f64>> {
        if self.already_accepted(
            id,
            request_id,
            text,
            model,
            effort,
            provider_fingerprint,
            permission_mode,
        )? {
            return Ok(None);
        }
        let mut session = self.session(id)?;
        if session.status.active() {
            bail!("会话已有运行中的任务");
        }
        if session.archived {
            bail!("请先取消归档再发送消息");
        }
        session.status = Status::Running;
        session.model = model.map(str::to_owned);
        session.effort = effort;
        session.permission_mode = permission_mode.map(str::to_owned);
        let is_side_chat = self.side_parent(id)?.is_some();
        if !session.custom_title && session.title == "新任务" {
            session.title = initial_prompt_title(text, false);
        } else if !session.custom_title
            && session.title == "侧边聊天"
            && session.native_id.is_none()
            && is_side_chat
        {
            session.title = initial_prompt_title(text, true);
        }
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO requests(id,session_id,text,model,effort,provider_fingerprint,permission_mode) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![request_id, id, text, model, effort.map(Effort::as_str), provider_fingerprint, permission_mode],
        )?;
        tx.execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            params![id, serde_json::to_string(&session)?],
        )?;
        let mut source_user_seq = None;
        for event in [
            EventKind::User {
                text: text.into(),
                request_id: request_id.into(),
            },
            EventKind::State {
                status: Status::Running,
                message: None,
            },
        ] {
            tx.execute(
                "INSERT INTO events(session_id,at,data) VALUES (?1,?2,?3)",
                params![id, now(), serde_json::to_string(&event)?],
            )?;
            if matches!(event, EventKind::User { .. }) {
                source_user_seq = Some(tx.last_insert_rowid() as f64);
            }
            index_event(&tx, id, &event)?;
        }
        if is_side_chat && permission_mode.is_some() {
            // Keep the durable admission separate from possible native writes.
            // Legacy rows have NULL here, so they retain the conservative fence.
            tx.execute(
                "UPDATE requests SET side_write_end=0 WHERE id=?1",
                [request_id],
            )?;
        }
        tx.execute("UPDATE message_queue SET status='dispatched' WHERE request_id=?1 AND session_id=?2 AND status IN ('pending','forwarded')", params![request_id,id])?;
        if promote_unconfirmed_close {
            Self::promote_unconfirmed_close_in_tx(&tx, id)?;
        }
        pre_commit_check()?;
        tx.commit()?;
        Ok(source_user_seq)
    }
    fn presentation_event(&self, id: &str, data: &str) -> Result<EventKind> {
        let event = self.event_for_display(id, data)?;
        if matches!(event, EventKind::ToolResult { .. }) && data.contains("\"source\"") {
            return Ok(crate::agents::normalize_history_event(
                &self.session(id)?.agent,
                event,
            ));
        }
        Ok(event)
    }
    /// Presentation delivery for one stored event: payloads up to the whole
    /// threshold stream through unchanged; larger ones become bounded previews
    /// whose full bytes load separately in frame-safe chunks.
    /// Presentation delivery for one stored event, measured in serialized
    /// bytes: JSON escaping can inflate a payload sixfold, so decoded length
    /// alone cannot keep a response inside one frame. Returns the event, its
    /// full payload size when previewed, and the wire size for batch budgets.
    fn present_event(&self, id: &str, data: &str) -> Result<(EventKind, Option<usize>, usize)> {
        let event = self.presentation_event(id, data)?;
        let whole_limit = match &event {
            EventKind::Text { .. } | EventKind::Notice { .. } => TEXT_WHOLE_WIRE,
            _ => WHOLE_EVENT_WIRE,
        };
        let wire = serde_json::to_vec(&event)?.len();
        if wire <= whole_limit {
            return Ok((event, None, wire));
        }
        let (payload, _) = presentation_payload(&event)?;
        let size = payload.len();
        let mut head_limit = PREVIEW_BYTES.min(size);
        let (preview, wire) = loop {
            let head = clip_head(&payload, head_limit);
            let preview = preview_event(&event, head, size);
            let wire = serde_json::to_vec(&preview)?.len();
            // Escape-heavy heads shrink until their serialized form is bounded.
            if wire <= PREVIEW_WIRE || head_limit <= 32 {
                break (preview, wire);
            }
            head_limit = (head_limit / 2).max(32);
        };
        Ok((preview, Some(size), wire))
    }
    /// One stream payload per event, parsed once and shared across chunks so
    /// repeated requests slice a cached string instead of re-reading the row
    /// under the shared database lock.
    fn streamed_payload(&self, id: &str, seq: i64) -> Result<std::sync::Arc<CachedPayload>> {
        {
            let mut cache = self
                .content_cache
                .lock()
                .map_err(|_| anyhow::anyhow!("事件内容缓存锁异常"))?;
            if let Some(index) = cache
                .entries
                .iter()
                .position(|entry| entry.session == id && entry.seq == seq)
            {
                let entry = cache.entries.remove(index).unwrap();
                cache.entries.push_back(entry.clone());
                return Ok(entry);
            }
        }
        let data: Option<String> = self
            .db
            .prepare_cached("SELECT data FROM events WHERE session_id=?1 AND seq=?2")?
            .query_row(params![id, seq], |row| row.get(0))
            .optional()?;
        let Some(data) = data else {
            bail!("事件不存在");
        };
        let event = self.presentation_event(id, &data)?;
        let (text, encoding) = presentation_payload(&event)?;
        let entry = std::sync::Arc::new(CachedPayload {
            session: id.into(),
            seq,
            encoding,
            text,
        });
        let mut cache = self
            .content_cache
            .lock()
            .map_err(|_| anyhow::anyhow!("事件内容缓存锁异常"))?;
        cache.bytes += entry.text.len();
        cache.entries.push_back(entry.clone());
        while cache.bytes > CACHE_BYTES {
            let Some(evicted) = cache.entries.pop_front() else {
                break;
            };
            cache.bytes = cache.bytes.saturating_sub(evicted.text.len());
        }
        Ok(entry)
    }
    /// Streams one stored event's full payload in chunks. Offsets come from a
    /// previous response's `next`; any other value — including one landing
    /// inside a multibyte character — must fail instead of panicking while the
    /// shared database lock is held. Chunk sizes shrink until their serialized
    /// form stays frame-safe under escape inflation.
    pub fn event_content(
        &self,
        id: &str,
        seq: f64,
        offset: usize,
    ) -> Result<(ContentEncoding, String, usize, Option<usize>)> {
        if !seq.is_finite() || seq < 0.0 || seq.fract() != 0.0 {
            bail!("事件序号无效");
        }
        let entry = self.streamed_payload(id, seq as i64)?;
        let payload = entry.text.as_str();
        let total = payload.len();
        if offset > total || !payload.is_char_boundary(offset) {
            bail!("事件内容偏移无效");
        }
        let mut end = (offset + CHUNK_RAW).min(total);
        while end > offset && !payload.is_char_boundary(end) {
            end -= 1;
        }
        while end > offset {
            let fits = serde_json::to_string(&payload[offset..end])?.len() + 512 <= CHUNK_WIRE;
            if fits {
                break;
            }
            // Halve the candidate; a span of one character always fits.
            let mut half = offset + (end - offset) / 2;
            if half == offset {
                half = offset + payload[offset..].chars().next().unwrap().len_utf8();
            }
            while half < end && !payload.is_char_boundary(half) {
                half += 1;
            }
            if half >= end {
                bail!("事件内容分块异常");
            }
            end = half;
        }
        let chunk = payload[offset..end].to_owned();
        Ok((entry.encoding, chunk, total, (end < total).then_some(end)))
    }
    fn event_for_display(&self, session: &str, data: &str) -> Result<EventKind> {
        let mut event: EventKind = serde_json::from_str(data)?;
        if let EventKind::TurnChanges { changes } = &mut event {
            use crate::task_changes::{LEGACY_WINDOWS_UNDO_REASON, WINDOWS_NON_GIT_UNDO};
            if changes.undo_unavailable.as_deref() == Some(WINDOWS_NON_GIT_UNDO) {
                changes.undo_unavailable = Some(LEGACY_WINDOWS_UNDO_REASON.into());
            } else if changes.undo_unavailable.is_none()
                && changes.undo == continue_protocol::TurnUndoStatus::Ready
            {
                // Newly frozen turns record the assessment made against materialized
                // snapshots. Inline legacy rows and unassessed object-backed rows still
                // project missing Windows metadata without mutating stored events.
                let projection = self.db.query_row(
                    "SELECT COALESCE(json_extract(data,'$.undo_assessed_v1'),0), CASE WHEN json_type(data,'$.before.root_identity.windows_v1') IS NOT NULL AND json_type(data,'$.before.windows_files_v1') IS NULL AND json_type(data,'$.after.windows_files_v1') IS NULL THEN '此历史快照缺少 Windows 文件权限元数据，不能撤销' ELSE json_extract(data,'$.changes.undo_unavailable') END FROM turn_changes WHERE session_id=?1 AND request_id=?2 AND data IS NOT NULL",
                    params![session, changes.request_id], |row| Ok((row.get::<_, bool>(0)?, row.get::<_, Option<String>>(1)?)),
                ).optional()?;
                if let Some((assessed, reason)) = projection {
                    changes.undo_unavailable = match reason.as_deref() {
                        Some(WINDOWS_NON_GIT_UNDO) => Some(LEGACY_WINDOWS_UNDO_REASON.into()),
                        None if !assessed => {
                            self.turn_changes(session, &changes.request_id)?
                                .changes
                                .undo_unavailable
                        }
                        _ => reason,
                    };
                }
            }
        }
        Ok(event)
    }
    /// Reverse pages avoid replaying every historical tool output to show the latest reply.
    pub fn history(
        &self,
        id: &str,
        before: Option<f64>,
    ) -> Result<(Vec<Event>, bool, bool, Option<f64>)> {
        if before.is_some_and(|v| !v.is_finite() || v < 0.0) {
            bail!("事件游标无效");
        }
        let mut statement = self.db.prepare(
            "SELECT seq,at,octet_length(data),CASE WHEN octet_length(data)>?3 THEN NULL ELSE data END \
             FROM events WHERE session_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT 16385",
        )?;
        let mut rows = statement.query(params![id, before.unwrap_or(f64::MAX), ROW_READ_BYTES])?;
        let mut events: Vec<Event> = Vec::new();
        let mut text_fragments: Vec<String> = Vec::new();
        let mut bytes = 0;
        let mut oldest = None;
        let mut count = 0;
        let mut turns = 0;
        let mut has_more = false;
        let mut split_text = false;
        while let Some(row) = rows.next()? {
            let row_bytes = row.get::<_, i64>(2)?;
            let (event, content_size, wire) = match row.get::<_, Option<String>>(3)? {
                Some(data) => self.present_event(id, &data)?,
                // Rows past the read bound preview from their byte length
                // alone; their payload still streams on explicit request.
                None => {
                    let notice = EventKind::Notice {
                        text: format!(
                            "内容 {row_bytes} 字节超过读取上限，已省略展示；原始记录保留。"
                        ),
                    };
                    let wire = serde_json::to_vec(&notice)?.len();
                    (notice, Some(row_bytes as usize), wire)
                }
            };
            let text = match &event {
                EventKind::Text { text } => Some(text),
                _ => None,
            };
            let joins = text.is_some()
                && events
                    .last()
                    .is_some_and(|e| matches!(e.event, EventKind::Text { .. }));
            // Budget the serialized bytes actually delivered: previews stream
            // as bounded heads, so a huge stored row cannot monopolize the
            // window or inflate a response past one frame.
            let size = wire + if joins { 0 } else { id.len() + 96 };
            if turns == 12
                || count == 16384
                || (!joins && events.len() == 128)
                || (bytes + size > 256 * 1024 && !events.is_empty())
            {
                has_more = true;
                split_text = joins;
                break;
            }
            if !joins {
                flush_history_text(&mut events, &mut text_fragments);
            }
            oldest = Some(row.get::<_, i64>(0)? as f64);
            if matches!(event, EventKind::User { .. }) {
                turns += 1;
            }
            let event = match event {
                EventKind::Text { text } => {
                    text_fragments.push(text);
                    EventKind::Text {
                        text: String::new(),
                    }
                }
                other => other,
            };
            if !joins {
                // Text placeholders merge fragments across sequence numbers, so
                // only discrete events keep their load-full identity here.
                let content_size = if matches!(event, EventKind::Text { .. }) {
                    None
                } else {
                    content_size
                };
                events.push(Event {
                    seq: oldest.unwrap(),
                    session_id: id.into(),
                    at: row.get(1)?,
                    event,
                    content_size,
                });
            }
            count += 1;
            bytes += size;
        }
        flush_history_text(&mut events, &mut text_fragments);
        events.reverse();
        let mut needs_earlier = has_more && split_text;
        if has_more && let Some(first) = oldest {
            // Only unresolved approvals in the current live turn force an earlier window.
            let pending: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events a WHERE a.session_id=?1 AND a.seq<?2
                 AND json_extract(a.data,'$.kind')='approval'
                 AND a.seq>COALESCE((SELECT MAX(u.seq) FROM events u WHERE u.session_id=a.session_id
                 AND json_extract(u.data,'$.kind')='user'),0)
                 AND NOT EXISTS(SELECT 1 FROM events e WHERE e.session_id=a.session_id AND e.seq>a.seq
                 AND json_extract(e.data,'$.kind')='state' AND json_extract(e.data,'$.status') NOT IN ('running','waiting'))
                 AND NOT EXISTS(SELECT 1 FROM events r WHERE r.session_id=a.session_id AND r.seq>a.seq
                 AND json_extract(r.data,'$.kind')='approval_resolved'
                 AND json_extract(r.data,'$.request_id')=json_extract(a.data,'$.request_id')))",
                params![id, first], |r| r.get(0)
            )?;
            needs_earlier |= pending;
        }
        Ok((
            events,
            has_more,
            needs_earlier,
            if has_more { oldest } else { None },
        ))
    }
    pub fn events(&self, id: &str, after: f64) -> Result<(Vec<Event>, bool)> {
        if !after.is_finite() || after < 0.0 {
            bail!("事件游标无效");
        }
        let mut statement = self.db.prepare_cached(
            "SELECT seq,at,octet_length(data),CASE WHEN octet_length(data)>?3 THEN NULL ELSE data END \
             FROM events WHERE session_id=?1 AND seq>?2 ORDER BY seq LIMIT 513",
        )?;
        let mut rows = statement.query(params![id, after, ROW_READ_BYTES])?;
        let mut events: Vec<Event> = Vec::new();
        let mut bytes = 0;
        let mut scanned = 0usize;
        while let Some(row) = rows.next()? {
            let row_seq = row.get::<_, i64>(0)? as f64;
            let row_at: f64 = row.get(1)?;
            let row_bytes = row.get::<_, i64>(2)?;
            let (event, content_size, wire) = match row.get::<_, Option<String>>(3)? {
                Some(data) => self.present_event(id, &data)?,
                None => {
                    let notice = EventKind::Notice {
                        text: format!(
                            "内容 {row_bytes} 字节超过读取上限，已省略展示；原始记录保留。"
                        ),
                    };
                    let wire = serde_json::to_vec(&notice)?.len();
                    (notice, Some(row_bytes as usize), wire)
                }
            };
            let size = wire + id.len() + 96;
            if scanned == 512
                || events.len() == 200
                || (bytes + size > 1024 * 1024 && !events.is_empty())
            {
                return Ok((events, true));
            }
            scanned += 1;
            bytes += size;
            events.push(Event {
                seq: row_seq,
                session_id: id.into(),
                at: row_at,
                event,
                content_size,
            });
        }
        Ok((events, false))
    }
}
fn flush_history_text(events: &mut [Event], fragments: &mut Vec<String>) {
    if let Some(Event {
        event: EventKind::Text { text },
        ..
    }) = events.last_mut()
    {
        *text = fragments.drain(..).rev().collect();
    }
}
pub(crate) fn bounded_subagent_event(mut event: EventKind) -> Result<(EventKind, bool)> {
    fn clip(text: &mut String, limit: usize) -> bool {
        if text.len() <= limit {
            return false;
        }
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n…（内容已截断）");
        true
    }
    fn value(value: &mut serde_json::Value) -> Result<bool> {
        let mut encoded = serde_json::to_string(value)?;
        if encoded.len() <= 32 * 1024 {
            return Ok(false);
        }
        clip(&mut encoded, 16 * 1024);
        *value = serde_json::Value::String(encoded);
        Ok(true)
    }
    let truncated = match &mut event {
        EventKind::Text { text } | EventKind::Notice { text } => {
            if serde_json::to_string(text)?.len() > 32 * 1024 {
                clip(text, 16 * 1024);
                true
            } else {
                false
            }
        }
        EventKind::Tool { id, name, input } => {
            if id.len() > 256 {
                bail!("子智能体工具标识过长");
            }
            clip(name, 256) | value(input)?
        }
        EventKind::ToolResult { id, content, .. } => {
            if id.len() > 256 {
                bail!("子智能体工具标识过长");
            }
            value(content)?
        }
        EventKind::Progress { .. } => false,
        _ => bail!("不支持的子智能体过程事件"),
    };
    Ok((event, truncated))
}

fn index_event(tx: &rusqlite::Transaction<'_>, session: &str, event: &EventKind) -> Result<()> {
    if let EventKind::Tool { id, name, .. } = event {
        return index_tool(tx, session, id, name);
    }
    for source in crate::sources::event_sources(event) {
        index_source(tx, session, source)?;
    }
    Ok(())
}
fn index_tool(tx: &rusqlite::Transaction<'_>, session: &str, id: &str, name: &str) -> Result<()> {
    if id.is_empty() || id.len() > 512 {
        return Ok(());
    }
    if tx.execute(
        "INSERT OR IGNORE INTO observed_tools(session_id,id) VALUES (?1,?2)",
        params![session, id],
    )? == 0
    {
        return Ok(());
    }
    if let Some(source) = crate::sources::tool_source(name) {
        index_source(tx, session, source)?;
    }
    Ok(())
}
fn index_source(
    tx: &rusqlite::Transaction<'_>,
    session: &str,
    mut source: continue_protocol::TaskSource,
) -> Result<()> {
    if let Some(data) = tx
        .query_row(
            "SELECT data FROM task_sources WHERE session_id=?1 AND id=?2",
            params![session, source.id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        let previous: continue_protocol::TaskSource = serde_json::from_str(&data)?;
        source.uses = previous.uses.saturating_add(source.uses);
        for tool in previous.tools {
            if !source.tools.contains(&tool) && source.tools.len() < 64 {
                source.tools.push(tool);
            }
        }
    } else {
        let count: u32 = tx.query_row(
            "SELECT COUNT(*) FROM task_sources WHERE session_id=?1",
            [session],
            |r| r.get(0),
        )?;
        if count >= 512 {
            return Ok(());
        }
    }
    tx.execute("INSERT INTO task_sources(session_id,id,data,at) VALUES (?1,?2,?3,?4) ON CONFLICT(session_id,id) DO UPDATE SET data=excluded.data,at=excluded.at",params![session,source.id,serde_json::to_string(&source)?,now()])?;
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn history_and_turn_project_object_backed_legacy_windows_undo() {
        use super::*;
        use crate::task_changes::{LEGACY_WINDOWS_UNDO_REASON, WINDOWS_NON_GIT_UNDO};
        use serde_json::json;
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::open(&temp.path().join("state.sqlite")).unwrap();
        let project = store.add_project(temp.path()).unwrap();
        let session = store
            .create_session(project.id, "claude".into())
            .unwrap()
            .id;
        store
            .begin(&session, "r", "edit", None, None, None, None)
            .unwrap();
        let snapshot = json!({"at":0.0, "root_identity":{"windows_v1":{"volume":1,"file_id":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1]}}, "files":{"file.txt":[1]}, "truncated":false});
        let object = crate::snapshot_storage::save_json(&store.snapshot_dir, &snapshot).unwrap();
        let reference = json!({"at":0.0,"manifest":object,"files":{},"truncated":false});
        let changes: continue_protocol::TurnChanges = serde_json::from_value(json!({"request_id":"r", "summary":{"entries":[],"added":0,"removed":0,"binary_files":0,"truncated":false}, "interrupted":false,"background_pending":false,"undo":"ready"})).unwrap();
        let data = json!({"changes":changes,"before":reference,"after":reference}).to_string();
        store
            .db
            .execute(
                "INSERT INTO turn_changes(session_id,request_id,data) VALUES (?1,'r',?2)",
                params![session, data],
            )
            .unwrap();
        let reason = store
            .turn_changes(&session, "r")
            .unwrap()
            .changes
            .undo_unavailable
            .unwrap();
        assert!(reason.contains("Windows 文件权限"));
        for (stored, expected) in [
            (None, reason.as_str()),
            (
                Some(WINDOWS_NON_GIT_UNDO.to_owned()),
                LEGACY_WINDOWS_UNDO_REASON,
            ),
        ] {
            let mut changes = changes.clone();
            changes.undo_unavailable = stored;
            let event = serde_json::to_string(&EventKind::TurnChanges { changes }).unwrap();
            let EventKind::TurnChanges { changes } =
                store.event_for_display(&session, &event).unwrap()
            else {
                panic!("expected turn changes")
            };
            assert_eq!(changes.undo_unavailable.as_deref(), Some(expected));
        }
    }
    #[test]
    fn filesystem_root_project_uses_its_canonical_path_as_name() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().ancestors().last().unwrap();
        let store = super::Store::open(&temporary.path().join("state.sqlite")).unwrap();
        let project = store.add_named_project(root, None).unwrap();
        assert!(!project.name.is_empty());
        assert_eq!(project.name, project.path);
    }
    #[test]
    fn update_project_validates_paths_conflicts_and_session_guards() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let root_a = dir.path().join("alpha");
        let root_b = dir.path().join("beta");
        let root_c = dir.path().join("gamma");
        let root_hidden = dir.path().join("hidden-empty");
        let root_hidden_history = dir.path().join("hidden-history");
        for path in [
            &root_a,
            &root_b,
            &root_c,
            &root_hidden,
            &root_hidden_history,
        ] {
            std::fs::create_dir_all(path.join("nested")).unwrap();
        }
        let file_path = dir.path().join("plain.txt");
        std::fs::write(&file_path, "not a directory").unwrap();

        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(&root_a).unwrap();
        let _other = store.add_project(&root_c).unwrap();
        let hidden_empty = store
            .add_named_project(&root_hidden, Some("Empty Removed"))
            .unwrap();
        store
            .db
            .execute(
                "INSERT INTO project_former_paths(project_id, path, updated_at) VALUES(?1, ?2, ?3)",
                params![hidden_empty.id, "/tmp/former-hidden", 1.0],
            )
            .unwrap();
        store
            .db
            .execute(
                "INSERT INTO reference_access(project_id, path, directory) VALUES(?1, ?2, 0)",
                params![hidden_empty.id, "/tmp/allowed.txt"],
            )
            .unwrap();
        store.remove_project(&hidden_empty.id).unwrap();

        let hidden_history = store
            .add_named_project(&root_hidden_history, Some("Archived Alpha"))
            .unwrap();
        store
            .create_session(hidden_history.id.clone(), "codex".into())
            .unwrap();
        store.remove_project(&hidden_history.id).unwrap();

        // Reject invalid names, missing project, relative/missing/file paths, visible conflicts,
        // and hidden projects that still own historical sessions (with an actionable message).
        assert!(
            store
                .prepare_project_update("missing", "Valid", &root_b)
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, "   ", &root_b)
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, "bad\nname", &root_b)
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, &"x".repeat(101), &root_b)
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, "Valid", Path::new("relative/path"))
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, "Valid", &dir.path().join("missing"))
                .is_err()
        );
        assert!(
            store
                .prepare_project_update(&project.id, "Valid", &file_path)
                .is_err()
        );
        let visible_err = store
            .prepare_project_update(&project.id, "Valid", &root_c)
            .err()
            .unwrap()
            .to_string();
        assert_eq!(visible_err, "该目录已关联其他项目");
        let hidden_history_err = store
            .prepare_project_update(&project.id, "Valid", &root_hidden_history)
            .err()
            .unwrap()
            .to_string();
        assert!(
            hidden_history_err.contains("已移除的项目「Archived Alpha」（含历史会话）"),
            "unexpected error for hidden project with history: {hidden_history_err}"
        );

        // Equivalent canonical path keeps path_changed = false even while a session is running.
        let mut main = store
            .create_session(project.id.clone(), "codex".into())
            .unwrap();
        main.native_id = Some("native-main".into());
        store.save(&main).unwrap();
        let side = store.open_side_chat(&main.id, None).unwrap();
        store
            .begin(&main.id, "turn-1", "work", None, None, None, None)
            .unwrap();
        let same_root_alias = root_a.join("nested").join("..");
        let same = store
            .prepare_project_update(&project.id, "  Alpha Renamed  ", &same_root_alias)
            .unwrap();
        assert!(!same.path_changed);
        assert_eq!(same.project.name, "Alpha Renamed");

        // Active main turn blocks directory change.
        assert!(
            store
                .prepare_project_update(&project.id, "Moved", &root_b)
                .is_err()
        );
        store.state(&main.id, Status::Completed, None).unwrap();

        // Active side chat, pending side write, and unconfirmed close each block directory change.
        store
            .begin(
                &side.id,
                "side-1",
                "side work",
                None,
                None,
                None,
                Some("default"),
            )
            .unwrap();
        store.start_side_write("side-1").unwrap();
        assert!(
            store
                .prepare_project_update(&project.id, "Moved", &root_b)
                .is_err()
        );
        store.state(&side.id, Status::Completed, None).unwrap();
        assert!(
            store
                .prepare_project_update(&project.id, "Moved", &root_b)
                .is_err(),
            "pending side write must be confirmed before moving project root"
        );
        store.confirm_side_writes_ended(&side.id, "side-1").unwrap();

        store
            .record_unconfirmed_agent_close(&main.id, "close pending")
            .unwrap();
        assert!(
            store
                .prepare_project_update(&project.id, "Moved", &root_b)
                .is_err()
        );
        store.clear_unconfirmed_agent_close(&main.id).unwrap();

        // Once all sessions are idle and confirmed, prepare + commit updates both name and canonical path.
        let prepared = store
            .prepare_project_update(&project.id, "  Beta Workspace  ", &root_b.join("nested/.."))
            .unwrap();
        assert!(prepared.path_changed);
        assert!(prepared.session_ids.contains(&main.id));
        assert!(prepared.session_ids.contains(&side.id));
        let updated = store.commit_project_update(&prepared).unwrap();
        assert_eq!(updated.name, "Beta Workspace");
        assert_eq!(
            updated.path,
            root_b.canonicalize().unwrap().to_str().unwrap()
        );
        let persisted = store.project(&project.id).unwrap();
        assert_eq!(persisted.name, updated.name);
        assert_eq!(persisted.path, updated.path);

        // Moving into an empty hidden project's directory reclaims its stale DB rows atomically.
        let reclaim_prepared = store
            .prepare_project_update(&project.id, "Reclaimed Workspace", &root_hidden)
            .unwrap();
        assert!(reclaim_prepared.path_changed);
        assert_eq!(
            reclaim_prepared.reclaim_hidden_project_id.as_deref(),
            Some(hidden_empty.id.as_str())
        );
        let reclaimed = store.commit_project_update(&reclaim_prepared).unwrap();
        assert_eq!(
            reclaimed.path,
            root_hidden.canonicalize().unwrap().to_str().unwrap()
        );
        assert!(store.project(&hidden_empty.id).is_err());
        assert!(
            store
                .project_former_paths(&project.id)
                .unwrap()
                .contains(&updated.path)
        );
    }

    #[test]
    fn confirmed_not_started_is_request_bound_durable_and_unknown_is_conservative() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let mut store = super::Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "cursor".into())
            .unwrap();
        let other = store.create_session(project.id, "cursor".into()).unwrap();
        store
            .begin(&session.id, "failed-spawn", "hello", None, None, None, None)
            .unwrap();
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        assert!(
            store
                .record_confirmed_not_started(
                    &other.id,
                    "failed-spawn",
                    super::ConfirmedNotStarted::Enoent
                )
                .is_err()
        );
        store.db.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(
            store
                .record_confirmed_not_started(
                    &session.id,
                    "failed-spawn",
                    super::ConfirmedNotStarted::Enoent
                )
                .is_err()
        );
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        store.db.execute_batch("PRAGMA query_only=OFF").unwrap();
        store
            .record_confirmed_not_started(
                &session.id,
                "failed-spawn",
                super::ConfirmedNotStarted::Enoent,
            )
            .unwrap();
        assert!(!store.has_possibly_started_request(&session.id).unwrap());
        assert!(store.has_admitted_request(&session.id).unwrap());
        drop(store);
        let mut store = super::Store::open(&path).unwrap();
        assert!(!store.has_possibly_started_request(&session.id).unwrap());
        assert!(
            store
                .already_accepted(&session.id, "failed-spawn", "hello", None, None, None, None)
                .unwrap()
        );
        store
            .db
            .execute(
                "INSERT INTO requests(id,session_id,text) VALUES ('legacy',?1,'old')",
                [&session.id],
            )
            .unwrap();
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        store
            .db
            .execute(
                "UPDATE requests SET confirmed_not_started='future-unrecognized' WHERE id='legacy'",
                [],
            )
            .unwrap();
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        store
            .db
            .execute(
                "UPDATE requests SET confirmed_not_started='e2big' WHERE id='legacy'",
                [],
            )
            .unwrap();
        assert!(!store.has_possibly_started_request(&session.id).unwrap());

        // Pre-launch cancellation also proves no Agent started and lets the next turn
        // become `first_request` to establish the session's task-level baseline.
        let fresh = store
            .create_session(session.project_id.clone(), "claude".into())
            .unwrap();
        store
            .begin(&fresh.id, "turn-1", "first", None, None, None, None)
            .unwrap();
        assert!(store.first_request(&fresh.id).unwrap());
        store
            .record_confirmed_not_started(
                &fresh.id,
                "turn-1",
                super::ConfirmedNotStarted::CancelledBeforeLaunch,
            )
            .unwrap();
        store
            .state(&fresh.id, super::Status::Stopped, None)
            .unwrap();
        assert!(!store.has_possibly_started_request(&fresh.id).unwrap());
        store
            .begin(&fresh.id, "turn-2", "second", None, None, None, None)
            .unwrap();
        assert!(store.first_request(&fresh.id).unwrap());
        store
            .state(&fresh.id, super::Status::Completed, None)
            .unwrap();
        store
            .begin(&fresh.id, "turn-3", "third", None, None, None, None)
            .unwrap();
        assert!(!store.first_request(&fresh.id).unwrap());
    }
    #[test]
    fn finalize_pre_launch_stop_is_atomic_and_retryable() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = super::Store::open(&directory.path().join("state.sqlite")).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .begin(&session.id, "turn-1", "first", None, None, None, None)
            .unwrap();
        assert_eq!(
            store.session(&session.id).unwrap().status,
            super::Status::Running
        );
        assert_eq!(store.queue_state(&session.id).unwrap(), (false, None));

        // Inject a failure on the final `sessions` status update: every prior write in the
        // transaction (`confirmed_not_started`, `message_queue_state`) must roll back cleanly.
        store
            .db
            .execute_batch(
                "CREATE TRIGGER fail_stopped_session_update
                 BEFORE UPDATE ON sessions
                 WHEN NEW.data LIKE '%\"stopped\"%'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected session stop failure');
                 END;",
            )
            .unwrap();
        let err = store
            .finalize_pre_launch_stop(
                &session.id,
                "turn-1",
                "当前执行已停止，队列已暂停",
                "已停止",
            )
            .unwrap_err();
        assert!(err.to_string().contains("injected session stop failure"));
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        assert_eq!(store.queue_state(&session.id).unwrap(), (false, None));
        assert_eq!(
            store.session(&session.id).unwrap().status,
            super::Status::Running
        );
        let (events, _) = store.events(&session.id, 0.0).unwrap();
        assert!(!events.iter().any(|e| matches!(
            &e.event,
            continue_protocol::EventKind::State {
                status: super::Status::Stopped,
                ..
            }
        )));
        store
            .db
            .execute_batch("DROP TRIGGER fail_stopped_session_update;")
            .unwrap();

        // Inject a failure on the final `events` insert: still zero partial writes.
        store
            .db
            .execute_batch(
                "CREATE TRIGGER fail_stopped_event_insert
                 BEFORE INSERT ON events
                 WHEN NEW.data LIKE '%\"stopped\"%'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected event stop failure');
                 END;",
            )
            .unwrap();
        let err = store
            .finalize_pre_launch_stop(
                &session.id,
                "turn-1",
                "当前执行已停止，队列已暂停",
                "已停止",
            )
            .unwrap_err();
        assert!(err.to_string().contains("injected event stop failure"));
        assert!(store.has_possibly_started_request(&session.id).unwrap());
        assert_eq!(store.queue_state(&session.id).unwrap(), (false, None));
        assert_eq!(
            store.session(&session.id).unwrap().status,
            super::Status::Running
        );
        store
            .db
            .execute_batch("DROP TRIGGER fail_stopped_event_insert;")
            .unwrap();

        // Once the fault clears, retrying with the same request ID commits all writes together.
        store
            .finalize_pre_launch_stop(
                &session.id,
                "turn-1",
                "当前执行已停止，队列已暂停",
                "已停止",
            )
            .unwrap();
        assert!(!store.has_possibly_started_request(&session.id).unwrap());
        assert_eq!(
            store.queue_state(&session.id).unwrap(),
            (true, Some("当前执行已停止，队列已暂停".into()))
        );
        let stopped = store.session(&session.id).unwrap();
        assert_eq!(stopped.status, super::Status::Stopped);
        assert!(stopped.unread);
        let (events, _) = store.events(&session.id, 0.0).unwrap();
        assert!(matches!(
            events.last().map(|e| &e.event),
            Some(continue_protocol::EventKind::State {
                status: super::Status::Stopped,
                message: Some(msg),
            }) if msg == "已停止"
        ));

        // The next actually-executing turn still qualifies as `first_request` for task baseline.
        store
            .begin(&session.id, "turn-2", "second", None, None, None, None)
            .unwrap();
        assert!(store.first_request(&session.id).unwrap());
    }
    #[test]
    fn admission_returns_source_user_sequence_without_replaying_duplicates() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = super::Store::open(&directory.path().join("state.sqlite")).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "codex".into()).unwrap();
        let seq = store
            .begin_with_source(&session.id, "source", "hello", None, None, None, None)
            .unwrap()
            .unwrap();
        let (events, _) = store.events(&session.id, 0.0).unwrap();
        let user = events.iter().find(|event| matches!(&event.event, super::EventKind::User { request_id, .. } if request_id == "source")).unwrap();
        assert_eq!(seq, user.seq);
        assert!(events.iter().any(|event| event.seq > seq));
        assert!(
            store
                .begin_with_source(&session.id, "source", "hello", None, None, None, None)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store.events(&session.id, 0.0).unwrap().0.len(),
            events.len()
        );
        assert!(
            store
                .begin_with_source(&session.id, "source", "different", None, None, None, None)
                .is_err()
        );
    }

    #[test]
    fn side_chat_relationship_survives_restart_and_an_interrupted_turn_stays_unknown() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let mut store = super::Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let mut parent = store
            .create_session(project.id.clone(), "codex".into())
            .unwrap();
        parent.native_id = Some("native-main".into());
        store.save(&parent).unwrap();
        let side = store.open_side_chat(&parent.id, None).unwrap();
        store
            .begin(&side.id, "lost", "side question", None, None, None, None)
            .unwrap();
        store.db.execute_batch("ALTER TABLE side_chats RENAME TO side_chats_current;
            CREATE TABLE side_chats(parent_id TEXT PRIMARY KEY REFERENCES sessions(id), session_id TEXT NOT NULL UNIQUE REFERENCES sessions(id), parent_native_id TEXT NOT NULL);
            INSERT INTO side_chats SELECT parent_id,session_id,parent_native_id FROM side_chats_current;
            DROP TABLE side_chats_current;").unwrap();
        drop(store);
        let store = super::Store::open(&path).unwrap();
        let restored = store.open_side_chat(&parent.id, None).unwrap();
        assert_eq!(restored.id, side.id);
        assert_eq!(restored.status, super::Status::Unknown);
        assert_eq!(
            store.session(&parent.id).unwrap().status,
            super::Status::Ready
        );
        let second_id = uuid::Uuid::new_v4().to_string();
        let second = store.open_side_chat(&parent.id, Some(&second_id)).unwrap();
        assert_ne!(restored.id, second.id);
        assert_eq!(
            store.side_chat_history(&parent.id, None).unwrap().0.len(),
            2
        );
        assert_eq!(store.sessions(&project.id).unwrap().len(), 1);
        assert!(store.events(&parent.id, 0.0).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn side_write_confirmation_survives_restart_and_preserves_earlier_overlap() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        for interrupted in [false, true] {
            let db_path = path.with_extension(if interrupted {
                "interrupted"
            } else {
                "finished"
            });
            let mut store = Store::open(&db_path).unwrap();
            let project = store.add_project(directory.path()).unwrap();
            let mut parent = store.create_session(project.id, "codex".into()).unwrap();
            parent.native_id = Some("native-main".into());
            store.save(&parent).unwrap();
            let side = store.open_side_chat(&parent.id, None).unwrap();
            store
                .begin(
                    &side.id,
                    "original",
                    "edit",
                    None,
                    None,
                    None,
                    Some("default"),
                )
                .unwrap();
            store.start_side_write("original").unwrap();
            if !interrupted {
                store.state(&side.id, Status::Completed, None).unwrap();
                store
                    .confirm_side_writes_ended(&side.id, "original")
                    .unwrap();
            }
            drop(store);

            let mut store = Store::open(&db_path).unwrap();
            assert_eq!(
                store.pending_side_write(&side.id).unwrap().is_some(),
                interrupted
            );
            store
                .begin(
                    &side.id,
                    "resumed",
                    "edit again",
                    None,
                    None,
                    None,
                    Some("default"),
                )
                .unwrap();
            store.start_side_write("resumed").unwrap();
            store.state(&side.id, Status::Completed, None).unwrap();
            assert_eq!(
                store.pending_side_write(&side.id).unwrap().as_deref(),
                Some("resumed")
            );
            assert!(
                store
                    .confirm_side_writes_ended(&side.id, "original")
                    .is_err()
            );

            store
                .begin(&parent.id, "main", "edit", None, None, None, None)
                .unwrap();
            let before = crate::task_changes::Snapshot::unavailable("fixture".into());
            store
                .save_turn_baseline(&parent.id, "main", &before)
                .unwrap();
            let turn = crate::task_changes::FrozenTurn::freeze(
                "main".into(),
                before,
                crate::task_changes::Snapshot::unavailable("fixture".into()),
                false,
                false,
            )
            .await
            .unwrap();
            store.finish_turn(&parent.id, &turn).unwrap();
            assert_eq!(
                store.overlapping_side_chat(&parent.id, "main").unwrap(),
                Some((side.id.clone(), true))
            );
            store
                .confirm_side_writes_ended(&side.id, "resumed")
                .unwrap();
            assert!(
                store
                    .confirm_side_writes_ended(&side.id, "resumed")
                    .unwrap()
                    .side_write_pending
                    .is_none()
            );
            assert_eq!(
                store.overlapping_side_chat(&parent.id, "main").unwrap(),
                Some((side.id, false))
            );
        }
    }

    #[test]
    fn older_side_write_boundaries_require_verification_even_after_downgrade() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let mut parent = store.create_session(project.id, "codex".into()).unwrap();
        parent.native_id = Some("native-main".into());
        store.save(&parent).unwrap();
        let side = store.open_side_chat(&parent.id, None).unwrap();
        for id in ["finished", "never-started"] {
            store
                .begin(&side.id, id, "edit", None, None, None, Some("default"))
                .unwrap();
            store.state(&side.id, Status::Completed, None).unwrap();
        }
        store
            .db
            .execute_batch(
                "CREATE INDEX pending_side_writes ON requests(session_id);
                 UPDATE requests SET side_write_end=2 WHERE id='finished';",
            )
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.pending_side_write(&side.id).unwrap().as_deref(),
            Some("finished")
        );
        store
            .confirm_side_writes_ended(&side.id, "finished")
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(store.pending_side_write(&side.id).unwrap().is_none());
        store.db.execute(
            "INSERT INTO requests(id,session_id,text,permission_mode,side_write_start,side_write_end)
             VALUES ('after-downgrade',?1,'edit','default',3,4)", [&side.id],
        ).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.pending_side_write(&side.id).unwrap().as_deref(),
            Some("after-downgrade")
        );
        let verified: i64 = store
            .db
            .query_row(
                "SELECT side_write_verified_end FROM requests WHERE id='finished'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(verified > 0);
    }

    #[test]
    fn side_launch_writes_survive_restart_without_changing_the_request_ledger() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let mut parent = store.create_session(project.id, "claude".into()).unwrap();
        parent.native_id = Some(uuid::Uuid::new_v4().to_string());
        store.save(&parent).unwrap();
        assert!(store.start_side_launch_write(&parent.id).unwrap().is_none());
        let side = store.open_side_chat(&parent.id, None).unwrap();
        store
            .begin(&side.id, "sent", "hello", None, None, None, Some("default"))
            .unwrap();
        store.start_side_write("sent").unwrap();
        store.state(&side.id, Status::Completed, None).unwrap();
        store.confirm_side_writes_ended(&side.id, "sent").unwrap();
        let first = store.start_side_launch_write(&side.id).unwrap().unwrap();
        let latest = store.start_side_launch_write(&side.id).unwrap().unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.pending_side_write(&side.id).unwrap().as_deref(),
            Some(latest.as_str())
        );
        assert!(store.confirm_side_writes_ended(&side.id, &first).is_err());
        assert!(store.confirm_side_writes_ended(&side.id, "sent").is_err());
        store.confirm_side_writes_ended(&side.id, &latest).unwrap();
        assert!(
            !store
                .check_side_write_confirmation(&side.id, &latest)
                .unwrap()
        );
        assert_eq!(store.latest_request(&side.id).unwrap(), "sent");
        let missing = store.start_side_launch_write(&side.id).unwrap().unwrap();
        store.mark_side_write_not_started(&missing).unwrap();
        assert!(store.pending_side_write(&side.id).unwrap().is_none());
        assert!(
            !store
                .check_side_write_confirmation(&side.id, &latest)
                .unwrap()
        );
    }

    #[test]
    fn open_side_chat_inherits_for_new_chats_and_preserves_legacy_readonly_records() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let store = super::Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let mut parent = store.create_session(project.id, "codex".into()).unwrap();
        parent.native_id = Some("native-main".into());
        store.save(&parent).unwrap();

        let default_side = store.open_side_chat(&parent.id, None).unwrap();
        assert_eq!(default_side.permission_mode.as_deref(), Some("inherit"));

        // Simulate a historical pre-upgrade read-only side chat (`permission_mode: null`).
        let mut legacy_readonly = default_side;
        legacy_readonly.permission_mode = None;
        store.save(&legacy_readonly).unwrap();

        parent.model = Some("gpt-5".into());
        parent.effort = Some(continue_protocol::Effort::High);
        parent.permission_mode = Some("bypass_permissions".into());
        store.save(&parent).unwrap();

        let restored_legacy = store
            .open_side_chat(&parent.id, Some(&legacy_readonly.id))
            .unwrap();
        assert_eq!(restored_legacy.permission_mode, None);

        let new_id = uuid::Uuid::new_v4().to_string();
        let inherited = store.open_side_chat(&parent.id, Some(&new_id)).unwrap();
        assert_eq!(inherited.model.as_deref(), Some("gpt-5"));
        assert_eq!(inherited.effort, Some(continue_protocol::Effort::High));
        assert_eq!(
            inherited.permission_mode.as_deref(),
            Some("bypass_permissions")
        );
    }

    #[test]
    fn undo_checks_pending_writes_independently_of_the_captured_turn_interval() {
        for launch in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let mut store = Store::open(&directory.path().join("state.sqlite")).unwrap();
            let project = store.add_project(directory.path()).unwrap();
            let mut main = store.create_session(project.id, "codex".into()).unwrap();
            main.native_id = Some("native-main".into());
            store.save(&main).unwrap();
            let side = store.open_side_chat(&main.id, None).unwrap();
            store
                .begin(&main.id, "main", "edit", None, None, None, None)
                .unwrap();
            // The query consumes the persisted temporal markers, not file bytes.
            store
                .db
                .execute(
                    "INSERT INTO events(session_id,at,data) VALUES (?1,0,
                '{\"kind\":\"turn_changes\",\"changes\":{\"request_id\":\"main\"}}')",
                    [&main.id],
                )
                .unwrap();
            store.state(&main.id, Status::Completed, None).unwrap();
            let write = if launch {
                store.start_side_launch_write(&side.id).unwrap().unwrap()
            } else {
                store
                    .begin(&side.id, "side", "edit", None, None, None, Some("default"))
                    .unwrap();
                store.start_side_write("side").unwrap();
                store.state(&side.id, Status::Completed, None).unwrap();
                "side".into()
            };
            assert_eq!(
                store.overlapping_side_chat(&main.id, "main").unwrap(),
                Some((side.id.clone(), true))
            );
            store.confirm_side_writes_ended(&side.id, &write).unwrap();
            assert_eq!(
                store.overlapping_side_chat(&main.id, "main").unwrap(),
                None,
                "a verified later interval does not contaminate the historical snapshot"
            );
        }
    }

    #[test]
    fn unconfirmed_close_survives_reopening_the_store() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "codex".into()).unwrap();
        assert!(
            store
                .unconfirmed_agent_close(&session.id)
                .unwrap()
                .is_none()
        );
        store
            .record_unconfirmed_agent_close(&session.id, "background state unknown")
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store
                .unconfirmed_agent_close(&session.id)
                .unwrap()
                .as_deref(),
            Some("background state unknown")
        );
        let mut session = store.session(&session.id).unwrap();
        store.project_session_recovery(&mut session).unwrap();
        let close_id = session.agent_close_pending.take().unwrap();
        assert!(store.confirm_agent_closed(&session.id, "stale").is_err());
        store.confirm_agent_closed(&session.id, &close_id).unwrap();
        store
            .record_unconfirmed_agent_close(&session.id, "another close")
            .unwrap();
        assert!(store.confirm_agent_closed(&session.id, &close_id).is_err());
        store.project_session_recovery(&mut session).unwrap();
        store
            .confirm_agent_closed(&session.id, &session.agent_close_pending.unwrap())
            .unwrap();
        assert!(
            store
                .unconfirmed_agent_close(&session.id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn parent_projection_summarizes_active_side_chats_with_running_priority_and_clears_after_restart()
     {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let mut store = super::Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let mut parent = store.create_session(project.id, "claude".into()).unwrap();
        parent.native_id = Some("native-parent".into());
        parent.status = super::Status::Completed;
        store.save(&parent).unwrap();

        let side_a_id = uuid::Uuid::new_v4().to_string();
        let side_b_id = uuid::Uuid::new_v4().to_string();
        let side_a = store.open_side_chat(&parent.id, Some(&side_a_id)).unwrap();
        let side_b = store.open_side_chat(&parent.id, Some(&side_b_id)).unwrap();

        let mut projected = store.session(&parent.id).unwrap();
        store.project_session_recovery(&mut projected).unwrap();
        assert_eq!(projected.side_chat_status, None);

        store
            .state(&side_a.id, super::Status::Waiting, None)
            .unwrap();
        let mut projected = store.session(&parent.id).unwrap();
        store.project_session_recovery(&mut projected).unwrap();
        assert_eq!(projected.side_chat_status, Some(super::Status::Waiting));

        let mut projected_side = store.session(&side_a.id).unwrap();
        store.project_session_recovery(&mut projected_side).unwrap();
        assert_eq!(
            projected_side.parent_session_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert_eq!(projected_side.side_chat_status, None);

        store
            .state(&side_b.id, super::Status::Running, None)
            .unwrap();
        let mut projected = store.session(&parent.id).unwrap();
        store.project_session_recovery(&mut projected).unwrap();
        assert_eq!(projected.side_chat_status, Some(super::Status::Running));

        store
            .state(&side_b.id, super::Status::Completed, None)
            .unwrap();
        let mut projected = store.session(&parent.id).unwrap();
        store.project_session_recovery(&mut projected).unwrap();
        assert_eq!(projected.side_chat_status, Some(super::Status::Waiting));

        drop(store);
        let reopened = super::Store::open(&path).unwrap();
        assert_eq!(
            reopened.session(&side_a.id).unwrap().status,
            super::Status::Unknown
        );
        let mut projected = reopened.session(&parent.id).unwrap();
        reopened.project_session_recovery(&mut projected).unwrap();
        assert_eq!(projected.side_chat_status, None);
    }

    #[test]
    fn native_rename_context_survives_restart_and_rejects_unknown_or_changed_launches() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.sqlite");
        let store = super::Store::open(&path).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        assert!(
            !store
                .native_rename_context_matches(&session.id, "native", Some("B"))
                .unwrap()
        );
        store
            .remember_native_context(&session.id, "native", Some("B"), "env")
            .unwrap();
        drop(store);
        let store = super::Store::open(&path).unwrap();
        assert!(
            store
                .native_rename_context_matches(&session.id, "native", Some("B"))
                .unwrap()
        );
        assert!(
            !store
                .native_rename_context_matches(&session.id, "native", Some("A"))
                .unwrap()
        );
        assert!(
            !store
                .native_rename_context_matches(&session.id, "other", Some("B"))
                .unwrap()
        );
        store
            .remember_native_context(&session.id, "native", Some("C"), "env")
            .unwrap();
        assert!(
            !store
                .native_rename_context_matches(&session.id, "native", Some("B"))
                .unwrap()
        );
        assert!(
            store
                .native_rename_context_matches(&session.id, "native", Some("C"))
                .unwrap()
        );
    }

    #[test]
    fn legacy_handback_history_pages_keep_one_masked_event_per_identity() {
        use super::*;
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("state.sqlite")).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "child".into(),
                        tool_use_id: Some("parent-tool".into()),
                        agent_type: None,
                        title: None,
                        status: Some(SubagentStatus::Completed),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        let event = |seq, event| Event {
            seq,
            session_id: session.id.clone(),
            at: 0.0,
            event,
            content_size: None,
        };
        let prefix: Vec<_> = (0..125)
            .map(|i| {
                event(
                    i as f64,
                    EventKind::Notice {
                        text: "Earlier activity".into(),
                    },
                )
            })
            .chain([
                event(
                    125.0,
                    EventKind::Tool {
                        id: "handback".into(),
                        name: "SubagentHandback".into(),
                        input: serde_json::json!({"message":"All tests pass"}),
                    },
                ),
                event(
                    126.0,
                    EventKind::ToolResult {
                        id: "handback".into(),
                        content: serde_json::json!("{\"success\":true}"),
                        is_error: false,
                    },
                ),
            ])
            .collect();
        for variant in 0..3 {
            let mut cached = prefix.clone();
            if variant == 2 {
                cached.push(event(
                    126.0 + 1.0 / 64.0,
                    EventKind::Text {
                        text: "All tests pass".into(),
                    },
                ));
            }
            if variant != 0 {
                cached.push(event(
                    126.0 + 1.0 / 64.0,
                    EventKind::Text {
                        text: "All tests pas[redacted]".into(),
                    },
                ));
            }
            cached.push(event(
                127.0,
                EventKind::Notice {
                    text: "Later activity".into(),
                },
            ));
            let snapshot = (cached, false);
            let normalized =
                crate::agents::normalize_child_transcript("claude", snapshot.clone()).unwrap();
            assert!(
                normalized
                    .0
                    .windows(2)
                    .all(|pair| pair[0].seq < pair[1].seq)
            );
            store
                .cache_subagent_transcript(&session.id, "child", &snapshot)
                .unwrap();
            let (mut after, mut replay) = (None, Vec::new());
            loop {
                let continue_protocol::Response::SubagentHistory {
                    events,
                    after: cursor,
                    has_more,
                    source,
                    ..
                } = store
                    .subagent_history(&session.id, "child", after, Some("legacy"), false)
                    .unwrap()
                else {
                    panic!("history")
                };
                assert_eq!(source, "legacy");
                if after.is_none() {
                    assert_eq!(events.len(), 128);
                    assert!(
                        matches!(&events[127].event, EventKind::Text { text } if text == if variant == 0 { "All tests pass" } else { "All tests pas[redacted]" })
                    );
                }
                replay.extend(events);
                after = cursor;
                if !has_more {
                    break;
                }
            }
            assert_eq!(
                serde_json::to_value(&replay).unwrap(),
                serde_json::to_value(&normalized.0).unwrap()
            );
            assert_eq!(
                serde_json::to_value(
                    crate::agents::normalize_child_transcript("claude", normalized.clone())
                        .unwrap()
                )
                .unwrap(),
                serde_json::to_value(normalized).unwrap()
            );
        }
    }

    #[test]
    fn native_titles_require_one_known_context_across_the_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = super::Store::open(&directory.path().join("state.sqlite")).unwrap();
        let project = store.add_project(directory.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        let cli = crate::providers::turn_fingerprint(Some(&continue_protocol::TurnProvider::Cli))
            .unwrap()
            .unwrap();
        let matches = |fingerprint: &str, legacy| {
            store
                .native_title_context_matches(&session.id, Some(fingerprint), legacy)
                .unwrap()
        };
        assert!(matches(&cli, true));
        store.db.execute("INSERT INTO requests(id,session_id,text,provider_fingerprint) VALUES ('legacy',?1,'input',NULL)",[&session.id]).unwrap();
        assert!(matches(&cli, true));
        assert!(!matches("configured", false));
        store
            .db
            .execute(
                "UPDATE requests SET provider_fingerprint='configured' WHERE session_id=?1",
                [&session.id],
            )
            .unwrap();
        assert!(matches("configured", false));
        assert!(!matches(&cli, true));
        store.db.execute("INSERT INTO requests(id,session_id,text,provider_fingerprint) VALUES ('changed',?1,'input','other')",[&session.id]).unwrap();
        assert!(!matches("configured", false));
        assert!(!matches("other", false));
        assert!(!matches(&cli, true));
    }
    #[test]
    fn concurrent_preview_grants_cannot_exceed_the_limit() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("access.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        for i in 0..511 {
            store
                .grant_reference(&project.id, &format!("/outside/{i}"), false)
                .unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|i| {
                let path = path.clone();
                let project = project.id.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let other = Store::open(&path).unwrap();
                    barrier.wait();
                    other
                        .grant_reference(&project, &format!("/racing/{i}"), false)
                        .is_ok()
                })
            })
            .collect();
        let granted = workers
            .into_iter()
            .map(|worker| usize::from(worker.join().unwrap()))
            .sum::<usize>();
        assert_eq!(granted, 1);
        assert_eq!(store.reference_access(&project.id).unwrap().0.len(), 512);
    }
    #[test]
    fn activity_index_migration_keeps_history_and_survives_reopening() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .event(
                &session.id,
                EventKind::Text {
                    text: "preserved".into(),
                },
            )
            .unwrap();
        store.db.execute_batch("DROP INDEX events_recent_activity_v2; CREATE INDEX events_recent_activity ON events(session_id,seq);").unwrap();
        drop(store);
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            assert_eq!(
                store
                    .db
                    .query_row(
                        "SELECT COUNT(*) FROM events WHERE session_id=?1",
                        [&session.id],
                        |row| row.get::<_, u32>(0)
                    )
                    .unwrap(),
                1
            );
            assert_eq!(store.db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('events_recent_activity','events_recent_activity_v2')", [], |row| row.get::<_, u32>(0)).unwrap(), 1);
        }
    }
    #[test]
    fn retained_preview_access_lists_fit_the_wire_budget_even_with_long_paths() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("access.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        for i in 0..512 {
            let path = format!("/{}{i}.md", "many\\folder/".repeat(300));
            store.grant_reference(&project.id, &path, false).unwrap();
        }
        let (entries, truncated) = store.reference_access(&project.id).unwrap();
        assert!(truncated && !entries.is_empty() && entries.len() < 512);
        let response = continue_protocol::Response::ReferenceAccess { entries, truncated };
        assert!(serde_json::to_vec(&response).unwrap().len() < continue_protocol::MAX_FRAME);
    }
    #[test]
    fn retained_preview_access_is_bounded_durable_and_revocable_without_the_file() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("access.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        for i in 0..512 {
            store
                .grant_reference(&project.id, &format!("/outside/{i:03}"), true)
                .unwrap();
        }
        assert!(
            store
                .grant_reference(&project.id, "/overflow", false)
                .is_err()
        );
        store
            .grant_reference(&project.id, "/outside/000", false)
            .unwrap();
        assert!(
            !store
                .reference_allowed(&project.id, Path::new("/outside/000/child.md"))
                .unwrap()
        );
        assert!(
            store
                .reference_allowed(&project.id, Path::new("/outside/001/child.md"))
                .unwrap()
        );
        assert!(
            !store
                .reference_allowed(&project.id, Path::new("/outside/001-other/child.md"))
                .unwrap()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        let (entries, truncated) = store.reference_access(&project.id).unwrap();
        assert_eq!(entries.len(), 512);
        assert!(!truncated);
        assert_eq!(entries[0].path, "/outside/000");
        // Legacy versions could retain more than the new admission limit.
        store.db.execute("INSERT INTO reference_access(project_id,path,directory) VALUES (?1,'/legacy-a',0),(?1,'/legacy-b',0)", [&project.id]).unwrap();
        let (entries, truncated) = store.reference_access(&project.id).unwrap();
        assert_eq!(entries.len(), 512);
        assert!(truncated);
        store
            .revoke_reference_access(&project.id, "/legacy-a")
            .unwrap();
        store
            .revoke_reference_access(&project.id, "/legacy-b")
            .unwrap();
        store
            .revoke_reference_access(&project.id, "/outside/001")
            .unwrap();
        store
            .revoke_reference_access(&project.id, "/outside/001")
            .unwrap();
        assert!(
            !store
                .reference_allowed(&project.id, Path::new("/outside/001/child.md"))
                .unwrap()
        );
        store
            .grant_reference(&project.id, "/overflow", false)
            .unwrap();
        assert!(store.reference_access("missing-project").is_err());
        assert!(
            store
                .revoke_reference_access("missing-project", "/overflow")
                .is_err()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(
            !store
                .reference_allowed(&project.id, Path::new("/outside/001"))
                .unwrap()
        );
    }
    #[test]
    fn native_names_follow_external_renames_while_generated_titles_preserve_manual_names() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("titles.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        assert_eq!(
            store
                .sync_native_title(&session.id, "Generated", false)
                .unwrap()
                .title,
            "Generated"
        );
        store.rename_session(&session.id, "Manual").unwrap();
        let current = store
            .sync_native_title(&session.id, "Later generated", false)
            .unwrap();
        assert_eq!(current.title, "Manual");
        assert!(current.custom_title);
        assert_eq!(
            store
                .sync_live_native_title(&session.id, "New manual")
                .unwrap()
                .title,
            "New manual"
        );
    }
    #[test]
    fn mark_title_requested_persists_across_reopen_and_defaults_false_for_legacy_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("title-requests.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let project_id = project.id.clone();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        assert!(!session.title_requested);
        store.mark_title_requested(&session.id).unwrap();
        assert!(store.session(&session.id).unwrap().title_requested);
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(
            store.session(&session.id).unwrap().title_requested,
            "the once marker survives a reopen"
        );
        // A legacy row written before the marker existed parses with the default.
        let legacy = serde_json::json!({
            "id": "legacy",
            "project_id": project_id,
            "title": "首条输入前缀",
            "agent": "claude",
            "native_id": null,
            "status": "ready",
            "created_at": 1.0
        });
        store
            .db
            .execute(
                "INSERT INTO sessions(id,project_id,data) VALUES ('legacy',?1,?2)",
                params![project_id, serde_json::to_string(&legacy).unwrap()],
            )
            .unwrap();
        let restored = store.session("legacy").unwrap();
        assert_eq!(restored.title, "首条输入前缀");
        assert!(!restored.title_requested);
    }
    #[test]
    fn sync_native_title_ai_writes_consume_the_generation_marker() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("sync-titles.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let mut session = store.create_session(project.id, "claude".into()).unwrap();
        session.native_id = Some("current".into());
        store.save(&session).unwrap();
        assert!(!store.session(&session.id).unwrap().title_requested);
        // A generated or imported AI title consumes the one generation chance.
        let imported = store
            .sync_native_title(&session.id, "AI 标题", false)
            .unwrap();
        assert_eq!(imported.title, "AI 标题");
        assert!(imported.title_requested);
        // A manual native name never consumes it for a fresh session.
        let other = store
            .create_session(session.project_id, "claude".into())
            .unwrap();
        let manual = store.sync_native_title(&other.id, "Manual", true).unwrap();
        assert!(manual.custom_title);
        assert!(!manual.title_requested);
    }
    #[test]
    fn upgrade_backfill_marks_consumed_titles_and_keeps_prefix_chances() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backfill.db");
        {
            let store = Store::open(&path).unwrap();
            let project = store.add_project(dir.path()).unwrap();
            let project_id = project.id.clone();
            let legacy =
                |store: &Store, id: &str, native: Option<&str>, custom: bool, title: &str| {
                    let value = serde_json::json!({
                        "id": id, "project_id": project_id, "title": title,
                        "agent": "claude", "native_id": native, "custom_title": custom,
                        "status": "ready", "created_at": 1.0
                    });
                    store
                        .db
                        .execute(
                            "INSERT INTO sessions(id,project_id,data) VALUES (?1,?2,?3)",
                            params![id, project_id, serde_json::to_string(&value).unwrap()],
                        )
                        .unwrap();
                };
            legacy(
                &store,
                "prefix-native",
                Some("n1"),
                false,
                "修复消息发送后的输入框",
            );
            legacy(&store, "ai-native", Some("n2"), false, "AI 生成的标题");
            legacy(&store, "orphan-native", Some("n3"), false, "来源不明的标题");
            legacy(&store, "opened-native", Some("n4"), false, "新任务");
            legacy(&store, "renamed-native", Some("n5"), true, "手改的标题");
            legacy(&store, "non-native", None, false, "修复消息发送后的输入框");
            for (request_id, session_id) in [
                ("r1", "prefix-native"),
                ("r2", "ai-native"),
                ("r3", "renamed-native"),
            ] {
                store
                    .db
                    .execute(
                        "INSERT INTO requests(id,session_id,text) VALUES (?1,?2,?3)",
                        params![request_id, session_id, "修复消息发送后的输入框"],
                    )
                    .unwrap();
            }
        }
        let store = Store::open(&path).unwrap();
        let flag = |store: &Store, id: &str| store.session(id).unwrap().title_requested;
        assert!(
            !flag(&store, "prefix-native"),
            "prefix titles keep the chance"
        );
        assert!(flag(&store, "ai-native"), "earned AI titles are consumed");
        assert!(
            flag(&store, "orphan-native"),
            "native history without a local turn is never regenerated over"
        );
        assert!(
            !flag(&store, "opened-native"),
            "sessions that were only opened keep their generation chance"
        );
        assert!(
            !flag(&store, "renamed-native"),
            "manual renames are not read as generated titles"
        );
        assert!(!flag(&store, "non-native"));
    }
    #[test]
    fn redacted_native_titles_survive_reimport_and_restart_without_raw_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("redacted-titles.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let mut session = store.create_session(project.id, "claude".into()).unwrap();
        session.native_id = Some("current".into());
        store.save(&session).unwrap();
        store
            .remember_title_credential(&session.id, "current", "private-token")
            .unwrap();
        assert_eq!(
            store
                .sync_native_title(&session.id, "Fix private-token", false)
                .unwrap()
                .title,
            "Fix [redacted]"
        );
        assert_eq!(
            store
                .sync_native_title(&session.id, "Other private-token", false)
                .unwrap()
                .title,
            "Other [redacted]"
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        for custom in [false, true] {
            assert_eq!(
                store
                    .sync_native_title(&session.id, "Fix private-token", custom)
                    .unwrap()
                    .title,
                "Fix [redacted]"
            );
        }
        store
            .remember_title_credential(&session.id, "current", "密钥🙂")
            .unwrap();
        assert_eq!(
            store
                .sync_native_title(&session.id, "修复密钥🙂 与 private-token", true)
                .unwrap()
                .title,
            "修复[redacted] 与 [redacted]"
        );
        let data: String = store
            .db
            .query_row("SELECT group_concat(data) FROM sessions", [], |row| {
                row.get(0)
            })
            .unwrap();
        let redactions: String = store
            .db
            .query_row(
                "SELECT group_concat(hex(secret_hash)) FROM native_title_secrets",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!data.contains("private-token") && !redactions.contains("private-token"));
        let mut replaced = store.session(&session.id).unwrap();
        replaced.native_id = Some("other".into());
        replaced.custom_title = false;
        store.save(&replaced).unwrap();
        assert_eq!(
            store
                .sync_native_title(&session.id, "Fix private-token", false)
                .unwrap()
                .title,
            "Fix private-token",
            "a redaction rule belongs only to its original native identity"
        );
    }
    #[test]
    fn subagent_transcripts_coalesce_streams_keep_aliases_and_survive_restart() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("children.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        for (native, tool) in [
            ("tool:first", "first"),
            ("native-first", "first"),
            ("tool:second", "second"),
        ] {
            store
                .event(
                    &session.id,
                    EventKind::Subagent {
                        update: SubagentUpdate {
                            agent_type: None,
                            id: native.into(),
                            tool_use_id: Some(tool.into()),
                            title: None,
                            status: Some(SubagentStatus::Running),
                            summary: None,
                            last_tool: None,
                        },
                    },
                )
                .unwrap();
        }
        let parent_count = store.events(&session.id, 0.0).unwrap().0.len();
        for (tool, text) in [("first", "一"), ("second", "other"), ("first", "二")] {
            store
                .subagent_event(&session.id, tool, EventKind::Text { text: text.into() })
                .unwrap();
        }
        let (first, truncated) = store
            .subagent_transcript(&session.id, "tool:first")
            .unwrap();
        assert!(!truncated);
        assert_eq!(first.len(), 1);
        assert!(matches!(&first[0].event, EventKind::Text { text } if text == "一二"));
        let second = store
            .subagent_transcript(&session.id, "tool:second")
            .unwrap()
            .0;
        assert!(matches!(&second[0].event, EventKind::Text { text } if text == "other"));
        assert_eq!(
            store.events(&session.id, 0.0).unwrap().0.len(),
            parent_count
        );
        let other = store
            .create_session(session.project_id.clone(), "claude".into())
            .unwrap();
        assert!(store.subagent_transcript(&other.id, "tool:first").is_err());
        assert!(
            store
                .subagent_event(
                    &other.id,
                    "first",
                    EventKind::Text {
                        text: "wrong session".into()
                    }
                )
                .is_err()
        );
        drop(store);
        let restored = Store::open(&path).unwrap();
        assert_eq!(
            restored
                .subagent_transcript(&session.id, "tool:first")
                .unwrap()
                .0
                .len(),
            1
        );
        assert_eq!(
            restored.subagents(&session.id).unwrap().0[0].status,
            SubagentStatus::Unknown
        );
    }

    #[test]
    fn full_child_stream_history_pages_without_losing_records_or_long_fields() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        agent_type: None,
                        id: "child".into(),
                        tool_use_id: Some("p".into()),
                        title: None,
                        status: Some(SubagentStatus::Running),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        for i in 0..600 {
            store
                .subagent_event(
                    &session.id,
                    "p",
                    EventKind::Tool {
                        id: format!("tool-{i}"),
                        name: "Read".into(),
                        input: serde_json::json!({"text":"参数".repeat(100)}),
                    },
                )
                .unwrap();
        }
        let report = "中文完整报告".repeat(20_000);
        store
            .subagent_event(
                &session.id,
                "p",
                EventKind::Tool {
                    id: "report".into(),
                    name: "SubagentHandback".into(),
                    input: serde_json::json!({"message":report}),
                },
            )
            .unwrap();
        store
            .subagent_event(
                &session.id,
                "p",
                EventKind::ToolResult {
                    id: "report".into(),
                    content: serde_json::json!("{\"success\":true}"),
                    is_error: false,
                },
            )
            .unwrap();
        let mut after = None;
        let mut found = Vec::new();
        loop {
            let response = store
                .subagent_history(&session.id, "child", after, Some("stream"), false)
                .unwrap();
            assert!(serde_json::to_vec(&response).unwrap().len() < continue_protocol::MAX_FRAME);
            let continue_protocol::Response::SubagentHistory {
                events,
                has_more,
                after: next,
                incomplete,
                ..
            } = response
            else {
                panic!("history");
            };
            assert!(!incomplete);
            assert!(next > after);
            found.extend(events);
            after = next;
            if !has_more {
                break;
            }
        }
        assert_eq!(found.len(), 603);
        assert!(matches!(&found[600].event,EventKind::Tool{input,..} if input["message"]==report));
        assert!(matches!(&found[602].event,EventKind::Text{text} if text==&report));
        assert!(
            store
                .subagent_history(&session.id, "other", None, None, false)
                .is_err()
        );
        assert!(
            store
                .subagent_history(&session.id, "child", Some(f64::NAN), None, false)
                .is_err()
        );
        drop(store);
        let reopened = Store::open(&dir.path().join("history.db")).unwrap();
        assert!(
            matches!(reopened.subagent_history(&session.id,"child",after,Some("stream"),false).unwrap(),continue_protocol::Response::SubagentHistory{events,has_more:false,..} if events.is_empty())
        );
    }

    #[test]
    fn subagent_transcripts_bound_content_and_records_without_inventing_results() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("children.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        agent_type: None,
                        id: "child".into(),
                        tool_use_id: Some("p".into()),
                        title: None,
                        status: Some(SubagentStatus::Running),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        store
            .subagent_event(
                &session.id,
                "p",
                EventKind::Text {
                    text: "中".repeat(100_000),
                },
            )
            .unwrap();
        let (events, partial) = store.subagent_transcript(&session.id, "child").unwrap();
        assert!(partial);
        assert!(serde_json::to_vec(&events).unwrap().len() < 128 * 1024);
        for i in 0..501 {
            store
                .subagent_event(
                    &session.id,
                    "p",
                    EventKind::Tool {
                        id: format!("t{i}"),
                        name: "Read".into(),
                        input: serde_json::json!({}),
                    },
                )
                .unwrap();
        }
        let (events, partial) = store.subagent_transcript(&session.id, "child").unwrap();
        assert!(partial);
        assert_eq!(events.len(), 500);
        assert!(
            events
                .iter()
                .all(|e| matches!(e.event, EventKind::Tool { .. }))
        );
        assert!(
            store
                .subagent_event(
                    &session.id,
                    "p",
                    EventKind::State {
                        status: Status::Completed,
                        message: None
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn recent_history_pages_all_visible_projects_and_ignores_read_metadata() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let other_dir = dir.path().join("other");
        std::fs::create_dir(&other_dir).unwrap();
        let other = store.add_project(&other_dir).unwrap();
        let mut ids = Vec::new();
        for i in 0..105 {
            let mut session = store
                .create_session(
                    if i % 2 == 0 {
                        project.id.clone()
                    } else {
                        other.id.clone()
                    },
                    "claude".into(),
                )
                .unwrap();
            session.created_at = 10.0;
            store.save(&session).unwrap();
            ids.push(session.id);
        }
        // Existing history is projected without rewriting session data.
        store
            .event(
                &ids[0],
                EventKind::Text {
                    text: "older conversation, new reply".into(),
                },
            )
            .unwrap();
        store
            .db
            .execute("UPDATE events SET at=20 WHERE session_id=?1", [&ids[0]])
            .unwrap();
        store.mark_session_unread(&ids[1], false).unwrap();
        store.rename_session(&ids[1], "metadata only").unwrap();
        store.pin_session(&ids[1], true).unwrap();
        store
            .event(
                &ids[1],
                EventKind::State {
                    status: Status::Ready,
                    message: None,
                },
            )
            .unwrap();
        let (first, next) = store.recent_sessions(None).unwrap();
        assert_eq!(first.len(), 100);
        assert_eq!(first[0].session.id, ids[0]);
        assert_eq!(first[0].updated_at, 20.0);
        assert!(first.iter().any(|row| row.session.project_id == other.id));
        let (second, end) = store.recent_sessions(next.as_ref()).unwrap();
        assert_eq!(second.len(), 5);
        assert!(end.is_none());
        let loaded: std::collections::HashSet<_> = first
            .iter()
            .chain(second.iter())
            .map(|row| row.session.id.clone())
            .collect();
        assert_eq!(loaded.len(), 105);
        store.archive_session(&ids[0], true).unwrap();
        store.remove_project(&other.id).unwrap();
        let (visible, _) = store.recent_sessions(None).unwrap();
        assert!(
            visible
                .iter()
                .all(|row| row.session.project_id == project.id && !row.session.archived)
        );
        assert!(!visible.iter().any(|row| row.session.id == ids[0]));
        assert!(
            store
                .recent_sessions(Some(&RecentCursor {
                    updated_at: -1.0,
                    id: "x".into()
                }))
                .is_err()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.recent_sessions(None).unwrap().0.len(), visible.len());
    }
    #[test]
    fn subagents_merge_native_identity_and_survive_history_windows_and_restart() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("children.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let other = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        store.event(&session.id, EventKind::Tool { id: "tool".into(), name: "Agent".into(), input: serde_json::json!({"prompt":"Inspect the exact changes. Original input."}) }).unwrap();
        store
            .event(
                &other.id,
                EventKind::Tool {
                    id: "tool".into(),
                    name: "Agent".into(),
                    input: serde_json::json!({"prompt":"Wrong session"}),
                },
            )
            .unwrap();
        let update = |id: &str, status| EventKind::Subagent {
            update: SubagentUpdate {
                agent_type: (id == "tool:tool").then(|| "review:code-reviewer".into()),
                id: id.into(),
                tool_use_id: Some("tool".into()),
                title: Some("检查代码".into()),
                status: Some(status),
                summary: None,
                last_tool: None,
            },
        };
        store
            .event(&session.id, update("tool:tool", SubagentStatus::Running))
            .unwrap();
        store
            .event(&session.id, update("native", SubagentStatus::Running))
            .unwrap();
        for _ in 0..140 {
            store
                .event(
                    &session.id,
                    EventKind::Notice {
                        text: "later".into(),
                    },
                )
                .unwrap();
        }
        let (tasks, _) = store.subagents(&session.id).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "tool:tool");
        assert_eq!(tasks[0].native_id, "native");
        assert_eq!(tasks[0].agent_type.as_deref(), Some("review:code-reviewer"));
        assert!(store.subagents(&other.id).unwrap().0.is_empty());
        store.state(&session.id, Status::Completed, None).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.subagents(&session.id).unwrap().0[0]
                .agent_type
                .as_deref(),
            Some("review:code-reviewer")
        );
        assert_eq!(
            store.subagents(&session.id).unwrap().0[0].status,
            SubagentStatus::Unknown
        );
        assert!(
            matches!(store.subagent_history(&session.id, "tool:tool", None, None, false).unwrap(), continue_protocol::Response::SubagentHistory { prompt: Some(prompt), .. } if prompt == "Inspect the exact changes. Original input.")
        );
        store
            .end_subagents(&session.id, SubagentStatus::Stopped)
            .unwrap();
        store
            .event(&session.id, update("native", SubagentStatus::Completed))
            .unwrap();
        store
            .event(&session.id, update("native", SubagentStatus::Running))
            .unwrap();
        assert_eq!(
            store.subagents(&session.id).unwrap().0[0].status,
            SubagentStatus::Completed
        );
        assert_eq!(
            store.subagents(&session.id).unwrap().0[0]
                .agent_type
                .as_deref(),
            Some("review:code-reviewer")
        );
        for n in 0..600 {
            store
                .event(
                    &session.id,
                    EventKind::Subagent {
                        update: SubagentUpdate {
                            agent_type: None,
                            id: format!("child-{n}"),
                            tool_use_id: None,
                            title: None,
                            status: Some(SubagentStatus::Completed),
                            summary: Some("x".repeat(1024)),
                            last_tool: None,
                        },
                    },
                )
                .unwrap();
        }
        // 602nd item is Running after >512 Completed items: Page 1 must place active items first
        // so legacy single-page clients still see the only running subagent.
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        agent_type: None,
                        id: "child-running".into(),
                        tool_use_id: None,
                        title: Some("active worker".into()),
                        status: Some(SubagentStatus::Running),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        let (first_page, next_offset, first_reset) = store.subagents_page(&session.id, 0).unwrap();
        assert!(!first_reset);
        assert_eq!(first_page.len(), 512);
        assert_eq!(first_page[0].native_id, "child-running");
        assert_eq!(first_page[0].status, SubagentStatus::Running);
        let cursor = next_offset.expect("more than 512 subagents must return a snapshot cursor");
        assert!(cursor > 0);
        let page_response = continue_protocol::Response::Subagents {
            tasks: first_page.clone(),
            truncated: next_offset.is_some(),
            next_offset,
            reset: None,
            background_tasks: Some(Vec::new()),
            settled_background_tasks: Some(Vec::new()),
        };
        assert!(serde_json::to_vec(&page_response).unwrap().len() < continue_protocol::MAX_FRAME);
        // Updating a Page-2 item (`child-0`, among the oldest completed items) between pages so its
        // live sort order jumps to Page 1 must neither duplicate Page-1 items nor skip `child-0`.
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        agent_type: None,
                        id: "child-0".into(),
                        tool_use_id: None,
                        title: Some("promoted".into()),
                        status: None,
                        summary: Some("updated between pages".into()),
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        let (second_page, end_offset, second_reset) =
            store.subagents_page(&session.id, cursor).unwrap();
        assert!(!second_reset);
        assert_eq!(second_page.len(), 90);
        assert_eq!(end_offset, None);
        let unique_ids: std::collections::HashSet<_> = first_page
            .iter()
            .chain(second_page.iter())
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(unique_ids.len(), 602);
        assert!(
            second_page
                .iter()
                .any(|item| item.native_id == "child-0" && item.title == "promoted")
        );
        let (tasks, truncated) = store.subagents(&session.id).unwrap();
        assert_eq!(tasks.len(), 602);
        assert!(!truncated);
    }

    #[test]
    fn subagents_page_restarts_from_first_page_when_snapshot_expires_after_promotion() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("subagents-reset.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();

        for i in 0..513 {
            let ts = (i + 1) as f64;
            let native_id = format!("item-{i}");
            store
                .db
                .execute(
                    "INSERT INTO subagents(session_id, id, native_id, tool_use_id, active, at, data) VALUES (?1, ?2, ?2, NULL, 0, ?3, ?4)",
                    rusqlite::params![
                        &session.id,
                        &native_id,
                        ts,
                        serde_json::to_string(&continue_protocol::Subagent {
                            id: native_id.clone(),
                            native_id: native_id.clone(),
                            tool_use_id: None,
                            title: format!("Task {i}"),
                            agent_type: None,
                            status: SubagentStatus::Completed,
                            summary: None,
                            last_tool: None,
                            started_at: Some(ts),
                            updated_at: ts,
                        })
                        .unwrap()
                    ],
                )
                .unwrap();
        }

        // Read Page 1: `item-0` is the single unreturned item (index 512).
        let (p1, cursor1, reset1) = store.subagents_page(&session.id, 0).unwrap();
        assert!(!reset1);
        assert_eq!(p1.len(), 512);
        assert!(!p1.iter().any(|t| t.native_id == "item-0"));
        let cursor1 = cursor1.expect("513 items require Page 2 cursor");

        // Promote `item-0` to Running so it jumps to index 0 of live sort order.
        store
            .db
            .execute(
                "UPDATE subagents SET active=1, at=9999.0, data=?2 WHERE session_id=?1 AND id='item-0'",
                rusqlite::params![
                    &session.id,
                    serde_json::to_string(&continue_protocol::Subagent {
                        id: "item-0".into(),
                        native_id: "item-0".into(),
                        tool_use_id: None,
                        title: "Task 0".into(),
                        agent_type: None,
                        status: SubagentStatus::Running,
                        summary: None,
                        last_tool: None,
                        started_at: Some(1.0),
                        updated_at: 9999.0,
                    })
                    .unwrap()
                ],
            )
            .unwrap();

        // Issue 4 concurrent Page-1 reads to evict `cursor1`'s unclaimed snapshot.
        for _ in 0..4 {
            let _ = store.subagents_page(&session.id, 0).unwrap();
        }

        // Resuming with evicted `cursor1` must signal `reset = true` and return fresh Page 1!
        let (restarted_p1, cursor2, reset2) = store.subagents_page(&session.id, cursor1).unwrap();
        assert!(reset2, "expired snapshot must instruct caller to restart");
        assert_eq!(restarted_p1.len(), 512);
        assert_eq!(restarted_p1[0].native_id, "item-0");
        assert_eq!(restarted_p1[0].status, SubagentStatus::Running);
        let cursor2 = cursor2.expect("restarted Page 1 must return cursor for remaining item");

        // Even 4 more unclaimed Page-1 reads must NOT evict `cursor2` because restarted cursors are claimed.
        for _ in 0..4 {
            let _ = store.subagents_page(&session.id, 0).unwrap();
        }

        let (restarted_p2, cursor3, reset3) = store.subagents_page(&session.id, cursor2).unwrap();
        assert!(!reset3);
        assert_eq!(restarted_p2.len(), 1);
        assert_eq!(cursor3, None);

        let distinct: std::collections::HashSet<_> = restarted_p1
            .iter()
            .chain(restarted_p2.iter())
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(distinct.len(), 513);
    }

    #[test]
    fn history_compacts_stream_chunks_and_pages_with_raw_cursors_without_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("history.db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        // Large older tool output must not delay the latest compact reply.
        for i in 0..300 {
            store
                .event(
                    &session.id,
                    super::EventKind::Notice {
                        text: format!("old-{i}"),
                    },
                )
                .unwrap();
        }
        store
            .event(
                &session.id,
                super::EventKind::User {
                    text: "latest".into(),
                    request_id: "latest".into(),
                },
            )
            .unwrap();
        for _ in 0..3000 {
            store
                .event(
                    &session.id,
                    super::EventKind::Text {
                        text: "你好".into(),
                    },
                )
                .unwrap();
        }
        store
            .event(
                &session.id,
                super::EventKind::State {
                    status: super::Status::Completed,
                    message: None,
                },
            )
            .unwrap();
        let raw = store
            .db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE session_id=?1",
                [&session.id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        let (latest, more, needs, mut cursor) = store.history(&session.id, None).unwrap();
        assert!(more);
        assert!(!needs);
        assert!(latest.len() <= 128);
        assert_eq!(
            latest
                .iter()
                .filter_map(|e| match &e.event {
                    super::EventKind::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>(),
            "你好".repeat(3000)
        );
        let newest = latest.last().unwrap().seq;
        assert!(store.events(&session.id, newest).unwrap().0.is_empty());
        let mut merged = latest;
        while more && cursor.is_some() {
            let (page, has_more, _, next) = store.history(&session.id, cursor).unwrap();
            assert!(page.last().unwrap().seq < cursor.unwrap());
            assert!(next.is_none_or(|n| n < cursor.unwrap()));
            merged.splice(0..0, page);
            cursor = if has_more { next } else { None };
        }
        assert_eq!(
            merged
                .iter()
                .filter(|e| matches!(e.event, super::EventKind::Notice { .. }))
                .count(),
            300
        );
        assert_eq!(
            store
                .db
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE session_id=?1",
                    [&session.id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            raw
        );
        assert!(store.history(&session.id, Some(-1.0)).is_err());
    }
    #[test]
    fn bounded_history_preserves_split_text_and_pending_approvals_until_resolved_or_expired() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(&dir.path().join("history.db")).unwrap();
        let p = store.add_project(dir.path()).unwrap();
        let s = store.create_session(p.id, "claude".into()).unwrap();
        store
            .event(
                &s.id,
                super::EventKind::Approval {
                    request_id: "a".into(),
                    tool_use_id: None,
                    tool: "Write".into(),
                    input: serde_json::json!({}),
                },
            )
            .unwrap();
        for _ in 0..300 {
            store
                .event(
                    &s.id,
                    super::EventKind::Notice {
                        text: "background".into(),
                    },
                )
                .unwrap();
        }
        assert!(store.history(&s.id, None).unwrap().2);
        store
            .event(
                &s.id,
                super::EventKind::ApprovalResolved {
                    request_id: "a".into(),
                    allow: true,
                },
            )
            .unwrap();
        assert!(!store.history(&s.id, None).unwrap().2);
        store
            .event(
                &s.id,
                super::EventKind::Approval {
                    request_id: "b".into(),
                    tool_use_id: None,
                    tool: "Read".into(),
                    input: serde_json::json!({}),
                },
            )
            .unwrap();
        for _ in 0..300 {
            store
                .event(
                    &s.id,
                    super::EventKind::Notice {
                        text: "background".into(),
                    },
                )
                .unwrap();
        }
        store
            .event(
                &s.id,
                super::EventKind::State {
                    status: super::Status::Failed,
                    message: None,
                },
            )
            .unwrap();
        assert!(!store.history(&s.id, None).unwrap().2);
        for _ in 0..400 {
            store
                .event(
                    &s.id,
                    super::EventKind::Text {
                        text: "x".repeat(1024),
                    },
                )
                .unwrap();
        }
        let (tail, more, split, cursor) = store.history(&s.id, None).unwrap();
        assert!(more && split);
        assert!(serde_json::to_vec(&tail).unwrap().len() < 270 * 1024);
        let (head, _, split, _) = store.history(&s.id, cursor).unwrap();
        assert!(!split);
        let text = head
            .iter()
            .chain(&tail)
            .filter_map(|e| match &e.event {
                super::EventKind::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text.len(), 400 * 1024);
    }
    #[test]
    fn permission_survives_restart_and_conflicting_request_reuse_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("permissions.db");
        let mut store = super::Store::open(&path).unwrap();
        let p = store.add_project(dir.path()).unwrap();
        let session = store.create_session(p.id, "claude".into()).unwrap();
        store
            .begin(
                &session.id,
                "permission",
                "hello",
                None,
                None,
                None,
                Some("plan"),
            )
            .unwrap();
        drop(store);
        let mut store = super::Store::open(&path).unwrap();
        assert_eq!(
            store
                .session(&session.id)
                .unwrap()
                .permission_mode
                .as_deref(),
            Some("plan")
        );
        assert!(
            !store
                .begin(
                    &session.id,
                    "permission",
                    "hello",
                    None,
                    None,
                    None,
                    Some("plan")
                )
                .unwrap()
        );
        assert!(
            store
                .begin(
                    &session.id,
                    "permission",
                    "hello",
                    None,
                    None,
                    None,
                    Some("bypassPermissions")
                )
                .is_err()
        );
        assert!(
            store
                .begin(&session.id, "permission", "hello", None, None, None, None)
                .is_err()
        );
        store
            .begin(&session.id, "native", "hello", None, None, None, None)
            .unwrap();
        assert!(
            store
                .session(&session.id)
                .unwrap()
                .permission_mode
                .is_none()
        );
    }

    use super::*;
    #[test]
    fn turn_fingerprint_is_durable_and_conflicting_retries_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(tmp.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        assert!(
            store
                .begin(
                    &session.id,
                    "snapshot",
                    "hello",
                    None,
                    None,
                    Some("digest-a"),
                    None
                )
                .unwrap()
        );
        drop(store);
        let mut reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.session(&session.id).unwrap().status,
            Status::Unknown
        );
        assert!(
            !reopened
                .begin(
                    &session.id,
                    "snapshot",
                    "hello",
                    None,
                    None,
                    Some("digest-a"),
                    None
                )
                .unwrap()
        );
        assert!(
            reopened
                .begin(
                    &session.id,
                    "snapshot",
                    "hello",
                    None,
                    None,
                    Some("digest-b"),
                    None
                )
                .is_err()
        );
        assert!(
            reopened
                .begin(&session.id, "snapshot", "hello", None, None, None, None)
                .is_err()
        );
    }
    #[test]
    fn session_organization_preserves_history_and_survives_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.db");
        let mut store = Store::open(&path).unwrap();
        let p = store.add_project(tmp.path()).unwrap();
        let s = store.create_session(p.id.clone(), "claude".into()).unwrap();
        assert!(store.rename_session(&s.id, "  ").is_err());
        assert!(store.rename_session(&s.id, "bad\nname").is_err());
        store.rename_session(&s.id, "新任务").unwrap();
        store.mark_session_unread(&s.id, true).unwrap();
        let pinned = store.pin_session(&s.id, true).unwrap().pinned_at;
        assert_eq!(store.pin_session(&s.id, true).unwrap().pinned_at, pinned);
        store
            .begin(
                &s.id,
                "request",
                "must not overwrite title",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(store.session(&s.id).unwrap().title, "新任务");
        assert!(store.archive_session(&s.id, true).is_err());
        store.state(&s.id, Status::Completed, None).unwrap();
        let before = store.events(&s.id, 0.0).unwrap().0.len();
        store.archive_session(&s.id, true).unwrap();
        assert!(store.pinned_sessions().unwrap().is_empty());
        assert!(store.pin_session(&s.id, true).is_err());
        assert!(
            store
                .begin(&s.id, "blocked", "hello", None, None, None, None)
                .is_err()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        let restored = store.session(&s.id).unwrap();
        assert!(restored.archived && restored.unread && restored.custom_title);
        assert_eq!(store.events(&s.id, 0.0).unwrap().0.len(), before);
        assert_eq!(store.sessions(&p.id).unwrap().len(), 1);
        store.archive_session(&s.id, false).unwrap();
        assert!(store.session(&s.id).unwrap().pinned_at.is_none());
        store.pin_session(&s.id, true).unwrap();
        store.remove_project(&p.id).unwrap();
        assert!(store.pinned_sessions().unwrap().is_empty());
    }
    #[test]
    fn turn_completion_persists_unread_until_acknowledged() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(tmp.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        for (index, final_status) in [Status::Completed, Status::Failed, Status::Stopped]
            .into_iter()
            .enumerate()
        {
            store
                .begin(
                    &session.id,
                    &format!("request-{index}"),
                    "hello",
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
            assert!(!store.session(&session.id).unwrap().unread);
            store.state(&session.id, Status::Waiting, None).unwrap();
            assert!(!store.session(&session.id).unwrap().unread);
            store
                .state(&session.id, final_status.clone(), None)
                .unwrap();
            assert!(store.session(&session.id).unwrap().unread);
            drop(store);
            store = Store::open(&path).unwrap();
            assert!(store.session(&session.id).unwrap().unread);
            store.mark_session_unread(&session.id, false).unwrap();
            store.state(&session.id, final_status, None).unwrap();
            assert!(!store.session(&session.id).unwrap().unread);
        }
    }
    #[test]
    fn legacy_sessions_default_to_unarchived_and_unpinned() {
        let session: Session = serde_json::from_value(serde_json::json!({
            "id":"legacy", "project_id":"p", "title":"old", "agent":"claude",
            "native_id":null, "status":"ready", "created_at":1.0
        }))
        .unwrap();
        assert!(!session.archived && !session.unread && !session.custom_title);
        assert!(session.pinned_at.is_none());
        assert!(session.effort.is_none());
    }
    #[test]
    fn request_identity_absent_checks_global_accepted_ids_despite_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("identity.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(tmp.path()).unwrap();
        let original = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let other = store.create_session(project.id, "claude".into()).unwrap();
        assert!(store.request_identity_absent("accepted").unwrap());
        store
            .begin(
                &original.id,
                "accepted",
                "hello",
                None,
                None,
                Some("provider-a"),
                None,
            )
            .unwrap();
        assert!(
            store
                .begin(
                    &other.id,
                    "accepted",
                    "hello",
                    None,
                    None,
                    Some("provider-a"),
                    None
                )
                .is_err()
        );
        assert!(
            store
                .begin(
                    &original.id,
                    "accepted",
                    "different",
                    None,
                    None,
                    Some("provider-a"),
                    None
                )
                .is_err()
        );
        assert!(
            store
                .begin(
                    &original.id,
                    "accepted",
                    "hello",
                    None,
                    None,
                    Some("provider-b"),
                    None
                )
                .is_err()
        );
        assert!(!store.request_identity_absent("accepted").unwrap());
        assert!(store.request_identity_absent("unused").unwrap());
        drop(store);
        let mut reopened = Store::open(&path).unwrap();
        assert!(!reopened.request_identity_absent("accepted").unwrap());
    }

    #[test]
    fn request_identity_absent_includes_every_queue_status_across_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("queue-identity.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(tmp.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        // Identity evidence does not depend on parsing legacy admission/data JSON.
        store.db.execute("INSERT INTO message_queue(request_id,session_id,admission,data) VALUES ('queued',?1,'invalid','invalid')", [&session.id]).unwrap();
        for status in [
            "pending",
            "dispatched",
            "forwarded",
            "taken",
            "cancelled",
            "uncertain",
            "future-status",
        ] {
            store
                .db
                .execute(
                    "UPDATE message_queue SET status=?1 WHERE request_id='queued'",
                    [status],
                )
                .unwrap();
            assert!(
                !store.request_identity_absent("queued").unwrap(),
                "{status}"
            );
            assert!(store.request_identity_absent("unused").unwrap(), "{status}");
        }
        assert!(store.queued(&session.id).unwrap().is_empty());
        drop(store);
        let mut reopened = Store::open(&path).unwrap();
        assert!(!reopened.request_identity_absent("queued").unwrap());
        assert!(reopened.request_identity_absent("unused").unwrap());
    }

    #[test]
    fn request_identity_absent_propagates_failures_from_either_table() {
        for table in ["requests", "message_queue"] {
            let tmp = tempfile::tempdir().unwrap();
            let mut store = Store::open(&tmp.path().join("broken.db")).unwrap();
            assert!(store.request_identity_absent("unused").unwrap());
            store
                .db
                .execute_batch(&format!(
                    "ALTER TABLE {table} RENAME TO unavailable_identity_table"
                ))
                .unwrap();
            let error = store.request_identity_absent("unused").unwrap_err();
            assert!(format!("{error:#}").contains(table), "{error:#}");
        }
    }

    #[test]
    fn legacy_request_migration_preserves_duplicate_protection() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("legacy.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE requests(id TEXT PRIMARY KEY,session_id TEXT NOT NULL,text TEXT NOT NULL); INSERT INTO requests VALUES('old','session','hello');").unwrap();
        drop(db);
        let mut store = Store::open(&path).unwrap();
        assert!(
            !store
                .begin("session", "old", "hello", None, None, None, None)
                .unwrap()
        );
        assert!(
            store
                .begin("session", "old", "hello", Some("sonnet"), None, None, None)
                .is_err()
        );
        drop(store);
        let mut reopened = Store::open(&path).unwrap();
        assert!(
            reopened
                .begin(
                    "session",
                    "old",
                    "hello",
                    None,
                    Some(Effort::High),
                    None,
                    None
                )
                .is_err()
        );
        assert!(
            !reopened
                .begin("session", "old", "hello", None, None, None, None)
                .unwrap()
        );
    }
    #[test]
    fn deduplication_and_restart_never_infer_success() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.db");
        let mut store = Store::open(&path).unwrap();
        let p = store.add_project(tmp.path()).unwrap();
        assert_eq!(p.id, store.add_project(tmp.path()).unwrap().id);
        let s = store.create_session(p.id, "claude".into()).unwrap();
        assert!(
            store
                .begin(&s.id, "one", "hello", None, None, None, None)
                .unwrap()
        );
        assert!(
            !store
                .begin(&s.id, "one", "hello", None, None, None, None)
                .unwrap()
        );
        assert!(
            store
                .begin(&s.id, "one", "different", None, None, None, None)
                .is_err()
        );
        assert!(
            store
                .begin(&s.id, "two", "hello", None, None, None, None)
                .is_err()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.session(&s.id).unwrap().status, Status::Unknown);
        let (events, _) = store.events(&s.id, 0.0).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(store.events(&s.id, events[0].seq).unwrap().0.len(), 2);
    }

    #[test]
    fn effort_persists_and_request_identity_includes_effort() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("effort.db");
        let mut store = Store::open(&path).unwrap();
        let p = store.add_project(tmp.path()).unwrap();
        let s = store.create_session(p.id, "claude".into()).unwrap();
        assert!(
            store
                .begin(
                    &s.id,
                    "effort",
                    "hello",
                    None,
                    Some(Effort::High),
                    None,
                    None
                )
                .unwrap()
        );
        assert!(
            !store
                .begin(
                    &s.id,
                    "effort",
                    "hello",
                    None,
                    Some(Effort::High),
                    None,
                    None
                )
                .unwrap()
        );
        assert!(
            store
                .begin(
                    &s.id,
                    "effort",
                    "hello",
                    None,
                    Some(Effort::Low),
                    None,
                    None
                )
                .is_err()
        );
        store.state(&s.id, Status::Completed, None).unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.session(&s.id).unwrap().effort, Some(Effort::High));
        assert!(
            store
                .begin(&s.id, "automatic", "hello", None, None, None, None)
                .unwrap()
        );
        assert_eq!(store.session(&s.id).unwrap().effort, None);
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;
    #[test]
    fn legacy_claude_image_results_are_projected_without_rewriting_saved_events() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        let native = serde_json::json!([{"type":"text","text":"image follows"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}]);
        store
            .event(
                &session.id,
                EventKind::ToolResult {
                    id: "read".into(),
                    content: native.clone(),
                    is_error: false,
                },
            )
            .unwrap();
        for events in [
            store.events(&session.id, 0.0).unwrap().0,
            store.history(&session.id, None).unwrap().0,
        ] {
            assert!(events.iter().any(|event| matches!(&event.event,EventKind::ToolResult{content,..} if content[1]["data_base64"] == "iVBORw0KGgo=" && content[1].get("source").is_none())));
        }
        let raw: String = store
            .db
            .query_row(
                "SELECT data FROM events WHERE session_id=?1 ORDER BY seq DESC LIMIT 1",
                [&session.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(raw.contains("source"));
    }
    #[tokio::test]
    async fn last_saved_turn_is_session_scoped_and_ignores_old_undo_updates_and_pending_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let other = store.create_session(project.id, "claude".into()).unwrap();
        assert!(store.last_turn_changes(&session.id).unwrap().is_none());
        assert!(store.last_turn_changes("missing").is_err());
        for id in ["first", "second"] {
            store
                .begin(&session.id, id, "edit", None, None, None, None)
                .unwrap();
            let before = crate::task_changes::Snapshot::unavailable("fixture".into());
            store.save_turn_baseline(&session.id, id, &before).unwrap();
            let turn = crate::task_changes::FrozenTurn::freeze(
                id.into(),
                before,
                crate::task_changes::Snapshot::unavailable("fixture".into()),
                false,
                false,
            )
            .await
            .unwrap();
            store.finish_turn(&session.id, &turn).unwrap();
            store.state(&session.id, Status::Completed, None).unwrap();
        }
        let mut older = store.turn_changes(&session.id, "first").unwrap();
        older.changes.undo = continue_protocol::TurnUndoStatus::Reverted;
        store.update_turn(&session.id, &older).unwrap();
        store
            .begin(&session.id, "pending", "edit", None, None, None, None)
            .unwrap();
        store
            .save_turn_baseline(
                &session.id,
                "pending",
                &crate::task_changes::Snapshot::unavailable("fixture".into()),
            )
            .unwrap();
        assert_eq!(
            store
                .last_turn_changes(&session.id)
                .unwrap()
                .unwrap()
                .changes
                .request_id,
            "second"
        );
        assert!(store.last_turn_changes(&other.id).unwrap().is_none());
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store
                .last_turn_changes(&session.id)
                .unwrap()
                .unwrap()
                .changes
                .request_id,
            "second"
        );
    }
    #[tokio::test]
    async fn turn_snapshots_and_uncertain_undo_persist_but_inflight_capture_recovers_as_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.join("a.txt"), "before\n").unwrap();
        let path = dir.path().join("store.db");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(&root).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .begin(&session.id, "r1", "edit", None, None, None, None)
            .unwrap();
        let before = crate::task_changes::Snapshot::capture(&root).await.unwrap();
        store
            .save_turn_baseline(&session.id, "r1", &before)
            .unwrap();
        store
            .save_turn_baseline(
                &session.id,
                "r1",
                &crate::task_changes::Snapshot::unavailable("duplicate".into()),
            )
            .unwrap();
        std::fs::write(root.join("a.txt"), "after\n").unwrap();
        let (_, saved) = store.pending_turn(&session.id).unwrap().unwrap();
        let after = crate::task_changes::Snapshot::capture(&root).await.unwrap();
        let mut turn =
            crate::task_changes::FrozenTurn::freeze("r1".into(), saved, after, false, false)
                .await
                .unwrap();
        store.finish_turn(&session.id, &turn).unwrap();
        store.finish_turn(&session.id, &turn).unwrap();
        store.state(&session.id, Status::Completed, None).unwrap();
        turn.changes.undo = continue_protocol::TurnUndoStatus::Unknown;
        store.update_turn(&session.id, &turn).unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let saved = store.turn_changes(&session.id, "r1").unwrap();
        assert_eq!(
            saved.changes.undo,
            continue_protocol::TurnUndoStatus::Unknown
        );
        assert!(saved.patch("a.txt").await.unwrap().0.contains("-before"));
        assert!(store.pending_turn(&session.id).unwrap().is_none());
        store
            .begin(&session.id, "r2", "next", None, None, None, None)
            .unwrap();
        store
            .save_turn_baseline(&session.id, "r2", &before)
            .unwrap();
        drop(store);
        std::fs::write(root.join("a.txt"), "changed while offline\n").unwrap();
        let store = Store::open(&path).unwrap();
        assert_eq!(store.session(&session.id).unwrap().status, Status::Unknown);
        assert!(store.pending_turn(&session.id).unwrap().is_none());
        let events = store.events(&session.id, 0.).unwrap().0;
        let changes: Vec<_> = events
            .iter()
            .filter_map(|e| {
                if let EventKind::TurnChanges { changes } = &e.event {
                    Some(changes)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            changes.iter().filter(|c| c.request_id == "r1").count(),
            2,
            "one result plus one unknown undo intent"
        );
        let unknown = changes.iter().find(|c| c.request_id == "r2").unwrap();
        assert!(
            unknown.interrupted
                && unknown.summary.unavailable.is_some()
                && unknown.summary.entries.is_empty()
        );
        assert!(store.turn_changes(&session.id, "r2").is_err());
    }
    #[test]
    fn baselines_and_observed_sources_persist_without_recounting_tools() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let baseline = crate::task_changes::Snapshot::unavailable("legacy".into());
        store.save_baseline(&session.id, &baseline).unwrap();
        store
            .save_baseline(
                &session.id,
                &crate::task_changes::Snapshot::unavailable("replacement".into()),
            )
            .unwrap();
        store
            .observe_tool(&session.id, "one", "mcp__docs__read")
            .unwrap();
        store
            .observe_tool(&session.id, "one", "mcp__docs__read")
            .unwrap();
        store
            .observe_tool(&session.id, "child:two", "mcp__docs__search")
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store
                .baseline(&session.id)
                .unwrap()
                .unwrap()
                .unavailable
                .as_deref(),
            Some("legacy")
        );
        let (sources, truncated) = store.sources(&session.id).unwrap();
        assert!(!truncated);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].uses, 2);
        assert_eq!(sources[0].tools.len(), 2);
    }
}

#[cfg(test)]
mod large_snapshot_tests {
    use super::*;
    use crate::task_changes::{FrozenTurn, Snapshot};
    use tokio::io::AsyncReadExt;
    #[test]
    fn event_content_rejects_mid_character_offsets_and_keeps_other_sessions_live() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let other = store.create_session(project.id, "claude".into()).unwrap();
        let record = |store: &Store, session: &str, body: &str| -> f64 {
            store
                .event(
                    session,
                    EventKind::ToolResult {
                        id: "exec".into(),
                        content: serde_json::json!(body),
                        is_error: false,
                    },
                )
                .unwrap();
            store
                .db
                .query_row(
                    "SELECT MAX(seq) FROM events WHERE session_id=?1",
                    params![session],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap() as f64
        };
        let cjk = record(&store, &session.id, &"中文负载".repeat(60_000));
        let emoji = record(&store, &session.id, &"\u{1F600}".repeat(40_000));
        // Offsets landing inside multibyte characters must fail before slicing
        // instead of panicking with the shared database lock held.
        for (seq, offset) in [(cjk, 1), (cjk, 4), (emoji, 2), (emoji, 3)] {
            assert!(store.event_content(&session.id, seq, offset).is_err());
        }
        // Valid boundaries keep streaming, and a rejected request never
        // poisons access for other sessions.
        assert!(matches!(
            store.event_content(&session.id, cjk, 0),
            Ok((ContentEncoding::Text, _, _, Some(_)))
        ));
        store
            .event(
                &other.id,
                EventKind::Text {
                    text: "still alive".into(),
                },
            )
            .unwrap();
        let (events, _) = store.events(&other.id, 0.0).unwrap();
        assert!(matches!(
            events.as_slice(),
            [Event {
                event: EventKind::Text { text },
                ..
            }] if text == "still alive"
        ));
    }
    #[test]
    fn escape_inflation_stays_frame_safe_in_previews_and_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        // 400k NUL bytes decode under the whole threshold but serialize to
        // 2.4 MB; wire budgets must preview instead of blowing the frame.
        for body in ["\0".repeat(400_000), "\\".repeat(300_000)] {
            store
                .event(
                    &session.id,
                    EventKind::ToolResult {
                        id: "exec".into(),
                        content: serde_json::json!(body),
                        is_error: false,
                    },
                )
                .unwrap();
        }
        let (events, _) = store.events(&session.id, 0.0).unwrap();
        assert_eq!(events.len(), 2);
        for event in &events {
            let wire = serde_json::to_vec(&event).unwrap().len();
            assert!(wire <= PREVIEW_WIRE, "preview wire {wire}");
            assert!(event.content_size.is_some());
        }
        assert!(serde_json::to_vec(&events).unwrap().len() < continue_protocol::MAX_FRAME);
        // Chunks shrink until each serialized chunk fits a frame on its own.
        for (index, body) in ["\0".repeat(400_000), "\\".repeat(300_000)]
            .into_iter()
            .enumerate()
        {
            let seq = events[index].seq;
            let mut assembled = String::new();
            let mut offset = 0;
            loop {
                let (_, chunk, total, next) =
                    store.event_content(&session.id, seq, offset).unwrap();
                assert_eq!(total, body.len());
                assert!(
                    serde_json::to_string(&chunk).unwrap().len() + 512 <= CHUNK_WIRE,
                    "chunk wire exceeds frame budget"
                );
                assembled.push_str(&chunk);
                match next {
                    Some(next_offset) => offset = next_offset,
                    None => break,
                }
            }
            assert_eq!(assembled, body);
        }
    }
    #[test]
    fn oversized_events_preview_stream_content_and_keep_polls_advancing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        // Multibyte payload forces chunk boundaries inside UTF-8 sequences.
        let body = "结果行·".repeat(52_000);
        assert!(body.len() > WHOLE_EVENT_WIRE && body.len() < continue_protocol::MAX_FRAME);
        store
            .event(
                &session.id,
                EventKind::ToolResult {
                    id: "exec-oversized".into(),
                    content: serde_json::json!(body),
                    is_error: false,
                },
            )
            .unwrap();
        let tool_seq = store.db.last_insert_rowid() as f64;
        let entries:Vec<_>=(0..20_000).map(|n|serde_json::json!({"path":format!("{n:05}-{}", "a".repeat(180)),"status":"A","added":1,"removed":0})).collect();
        let old=serde_json::json!({"kind":"turn_changes","changes":{"request_id":"legacy","summary":{"entries":entries,"added":20000,"removed":0,"binary_files":0,"truncated":false,"baseline_at":1,"unavailable":null},"interrupted":false,"background_pending":false,"undo":"ready"}}).to_string();
        assert!(old.len() > continue_protocol::MAX_FRAME);
        store
            .db
            .execute(
                "INSERT INTO events(session_id,at,data) VALUES (?1,1,?2)",
                params![session.id, old],
            )
            .unwrap();
        let legacy_seq = store.db.last_insert_rowid() as f64;
        store
            .event(
                &session.id,
                EventKind::Text {
                    text: "visible final reply".into(),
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
        // The oversized tool result previews with its leading bytes and keeps
        // its full payload addressable; the frame-breaking legacy row degrades
        // to a notice. Previewed rows bill their bounded heads, so one poll
        // now carries the whole tail instead of one row per round.
        let (events, more) = store.events(&session.id, 0.0).unwrap();
        assert!(!more);
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].seq, tool_seq);
        let preview = match (&events[0].event, events[0].content_size) {
            (
                EventKind::ToolResult {
                    content: serde_json::Value::String(head),
                    ..
                },
                Some(size),
            ) if head.ends_with(PRESENTATION_MARKER)
                && head.starts_with(&body[..head.len() - PRESENTATION_MARKER.len()])
                && head.len() <= PREVIEW_BYTES + PRESENTATION_MARKER.len()
                && size == body.len() =>
            {
                head.clone()
            }
            other => panic!("preview mismatch: {other:?}"),
        };
        assert!(preview.len() < 96 * 1024);
        assert_eq!(events[1].seq, legacy_seq);
        assert!(matches!(&events[1].event, EventKind::Notice { .. }));
        assert!(events[1].content_size.is_some());
        assert!(
            matches!(&events[2].event, EventKind::Text { text } if text == "visible final reply")
        );
        assert!(events[2].content_size.is_none());
        assert!(matches!(
            events[3].event,
            EventKind::State {
                status: Status::Completed,
                ..
            }
        ));
        assert!(
            store
                .events(&session.id, events[3].seq)
                .unwrap()
                .0
                .is_empty()
        );
        // Whole-size events still split across poll batches without ever
        // stalling the cursor.
        let budget_session = store.create_session(project.id, "claude".into()).unwrap();
        let whole = "整行".repeat(66_666);
        assert!(whole.len() < WHOLE_EVENT_WIRE);
        for n in 0..3 {
            store
                .event(
                    &budget_session.id,
                    EventKind::ToolResult {
                        id: format!("exec-{n}"),
                        content: serde_json::json!(whole),
                        is_error: false,
                    },
                )
                .unwrap();
        }
        let (batch, more) = store.events(&budget_session.id, 0.0).unwrap();
        assert!(more && batch.len() == 2, "batch={}", batch.len());
        assert!(batch.iter().all(|e| e.content_size.is_none()));
        let (rest, more) = store
            .events(&budget_session.id, batch.last().unwrap().seq)
            .unwrap();
        assert!(!more && rest.len() == 1);
        let (history, ..) = store.history(&session.id, None).unwrap();
        assert!(history.iter().any(|e| e.seq == legacy_seq
            && matches!(e.event, EventKind::Notice { .. })
            && e.content_size.is_some()));
        let preserved: String = store
            .db
            .query_row("SELECT data FROM events WHERE seq=?1", [legacy_seq], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(preserved, old);
        // Streamed chunks reassemble to the exact stored payload, with
        // boundaries snapped to UTF-8 character edges.
        let mut assembled = String::new();
        let mut offset = 0;
        let mut chunks = 0;
        loop {
            let (encoding, chunk, total, next) =
                store.event_content(&session.id, tool_seq, offset).unwrap();
            assert_eq!(encoding, ContentEncoding::Text);
            assert_eq!(total, body.len());
            assert!(chunk.len() <= CHUNK_RAW);
            assembled.push_str(&chunk);
            chunks += 1;
            match next {
                Some(next_offset) => {
                    assert!(next_offset > offset);
                    offset = next_offset;
                }
                None => break,
            }
        }
        assert!(chunks > 1, "payload must span multiple chunks");
        assert_eq!(assembled, body);
        assert!(matches!(
            store.event_content(&session.id, legacy_seq, 0),
            Ok((ContentEncoding::Json, _, _, _))
        ));
        assert!(
            store
                .event_content(&session.id, tool_seq, body.len() + 1)
                .is_err()
        );
        assert!(store.event_content(&session.id, tool_seq + 0.5, 0).is_err());
        assert!(store.event_content(&session.id, 999_999.0, 0).is_err());
    }
    #[tokio::test]
    async fn large_file_bytes_stay_on_disk_and_small_references_survive_restart_and_undo() {
        use std::io::{Seek, SeekFrom, Write};
        let state = tempfile::tempdir().unwrap();
        let project_root = tempfile::tempdir().unwrap();
        let root = project_root.path();
        let path = state.path().join("state.sqlite");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(root).unwrap();
        let mut session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .begin(&session.id, "large-turn", "edit", None, None, None, None)
            .unwrap();
        let file = std::fs::File::create(root.join("large.bin")).unwrap();
        file.set_len(32 * 1024 * 1024).unwrap();
        drop(file);
        let before = Snapshot::capture_stored(
            root,
            &store.snapshot_dir,
            &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
        )
        .await
        .unwrap();
        assert!(serde_json::to_string(&before).unwrap().len() < 1024);
        store.save_baseline(&session.id, &before).unwrap();
        store
            .save_turn_baseline(&session.id, "large-turn", &before)
            .unwrap();
        let baseline_bytes: i64 = store
            .db
            .query_row("SELECT octet_length(baseline) FROM turn_changes", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(baseline_bytes < 1024);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("large.bin"))
            .unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(b"x").unwrap();
        file.sync_all().unwrap();
        drop(file);
        let after = Snapshot::capture_stored(
            root,
            &store.snapshot_dir,
            &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
        )
        .await
        .unwrap();
        let turn = FrozenTurn::freeze("large-turn".into(), before, after, false, false)
            .await
            .unwrap();
        assert!(serde_json::to_string(&turn).unwrap().len() < 2048);
        store.finish_turn(&session.id, &turn).unwrap();
        session.status = Status::Completed;
        store.save(&session).unwrap();
        let orphan = crate::snapshot_storage::save_file(
            &store.snapshot_dir,
            tokio::io::repeat(12).take(12345),
        )
        .await
        .unwrap();
        let orphan_path = orphan.path().unwrap();
        std::fs::write(store.snapshot_dir.join("keep.txt"), "not an object").unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(!orphan_path.exists());
        assert!(store.snapshot_dir.join("keep.txt").exists());
        let turn = store.turn_changes(&session.id, "large-turn").unwrap();
        turn.validate_undo(root).unwrap();
        assert!(turn.patch("large.bin").await.unwrap().0.contains("Binary"));
        turn.restore(root).await.unwrap();
        let mut restored = std::fs::File::open(root.join("large.bin")).unwrap();
        restored.seek(SeekFrom::End(-1)).unwrap();
        let mut byte = [1];
        std::io::Read::read_exact(&mut restored, &mut byte).unwrap();
        assert_eq!(byte, [0]);
        assert!(store.pending_turn(&session.id).unwrap().is_none());
        assert!(store.baseline(&session.id).unwrap().is_some());
    }
    #[tokio::test]
    async fn legacy_large_rows_archive_exactly_and_migrate_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let mut store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .begin(&session.id, "legacy", "edit", None, None, None, None)
            .unwrap();
        let snapshot = Snapshot::unavailable("legacy".into());
        let baseline = serde_json::to_string(&snapshot).unwrap() + &" ".repeat(1024 * 1024);
        let frozen = FrozenTurn::freeze("legacy".into(), snapshot.clone(), snapshot, false, false)
            .await
            .unwrap();
        let data = serde_json::to_string(&frozen).unwrap() + &" ".repeat(1024 * 1024);
        store
            .db
            .execute(
                "INSERT INTO task_baselines(session_id,data) VALUES (?1,?2)",
                params![session.id, baseline],
            )
            .unwrap();
        store.db.execute("INSERT INTO turn_changes(session_id,request_id,baseline,data) VALUES (?1,'legacy',?2,?3)",params![session.id,baseline,data]).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(store.pending_turn(&session.id).unwrap().is_none());
        assert!(
            store
                .baseline(&session.id)
                .unwrap()
                .unwrap()
                .unavailable
                .is_some()
        );
        assert!(
            store
                .turn_changes(&session.id, "legacy")
                .unwrap()
                .changes
                .summary
                .unavailable
                .is_some()
        );
        let archive: Vec<(String, String, String)> = store
            .db
            .prepare("SELECT source_table,source_column,path FROM snapshot_legacy_archive")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(archive.len(), 3);
        for (table, column, name) in archive {
            let bytes =
                std::fs::read_to_string(store.snapshot_dir.join("legacy").join(name)).unwrap();
            assert_eq!(
                &bytes,
                if table == "turn_changes" && column == "data" {
                    &data
                } else {
                    &baseline
                }
            );
        }
        drop(store);
        let store = Store::open(&path).unwrap();
        let count: i64 = store
            .db
            .query_row("SELECT COUNT(*) FROM snapshot_legacy_archive", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 3);
    }
}

#[cfg(test)]
mod legacy_snapshot_compatibility {
    use super::*;
    use crate::task_changes::{FrozenTurn, Snapshot};
    #[tokio::test]
    async fn complete_legacy_snapshots_keep_historical_diff_and_undo_after_migration() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let path = state.path().join("state.sqlite");
        let mut store = Store::open(&path).unwrap();
        let saved_project = store.add_project(project.path()).unwrap();
        let mut session = store
            .create_session(saved_project.id, "claude".into())
            .unwrap();
        store
            .begin(&session.id, "old-format", "edit", None, None, None, None)
            .unwrap();
        let old = "before\n".repeat(50_000);
        let new = "after\n".repeat(50_000);
        std::fs::write(project.path().join("source.txt"), &old).unwrap();
        let before = Snapshot::capture(project.path()).await.unwrap();
        std::fs::write(project.path().join("source.txt"), &new).unwrap();
        let after = Snapshot::capture(project.path()).await.unwrap();
        let turn = FrozenTurn::freeze("old-format".into(), before.clone(), after, false, false)
            .await
            .unwrap();
        let original = serde_json::to_string(&turn).unwrap();
        assert!(original.len() > crate::snapshot_storage::RECORD_LIMIT);
        store
            .db
            .execute(
                "INSERT INTO task_baselines(session_id,data) VALUES (?1,?2)",
                params![session.id, serde_json::to_string(&before).unwrap()],
            )
            .unwrap();
        store
            .db
            .execute(
                "INSERT INTO turn_changes(session_id,request_id,data) VALUES (?1,'old-format',?2)",
                params![session.id, original],
            )
            .unwrap();
        session.status = Status::Completed;
        store.save(&session).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        let turn = store.turn_changes(&session.id, "old-format").unwrap();
        assert!(turn.changes.summary.unavailable.is_none());
        assert!(!turn.changes.summary.truncated);
        assert_eq!(turn.changes.undo, continue_protocol::TurnUndoStatus::Ready);
        let patch = turn.patch("source.txt").await.unwrap().0;
        assert!(patch.contains("-before") && patch.contains("+after"));
        let summary = store
            .baseline(&session.id)
            .unwrap()
            .unwrap()
            .summary(
                project.path(),
                &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
            )
            .await
            .unwrap();
        assert_eq!(summary.entries[0].path, "source.txt");
        assert!(summary.unavailable.is_none());
        turn.validate_undo(project.path()).unwrap();
        turn.restore(project.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(project.path().join("source.txt")).unwrap(),
            old
        );
        let largest: i64 = store
            .db
            .query_row(
                "SELECT MAX(octet_length(data)) FROM turn_changes",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(largest < crate::snapshot_storage::RECORD_LIMIT as i64);
    }
    #[test]
    fn very_large_legacy_blob_is_streamed_to_archive_without_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let store = Store::open(&path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        const SIZE: i64 = 96 * 1024 * 1024 + 1;
        store
            .db
            .execute(
                "INSERT INTO task_baselines(session_id,data) VALUES (?1,zeroblob(?2))",
                params![session.id, SIZE],
            )
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(
            store
                .baseline(&session.id)
                .unwrap()
                .unwrap()
                .unavailable
                .unwrap()
                .contains("归档")
        );
        let name: String = store
            .db
            .query_row("SELECT path FROM snapshot_legacy_archive", [], |r| r.get(0))
            .unwrap();
        let archive = store.snapshot_dir.join("legacy").join(name);
        assert_eq!(std::fs::metadata(&archive).unwrap().len(), SIZE as u64);
        let mut file = std::fs::File::open(archive).unwrap();
        let mut bytes = [1; 65536];
        let mut total = 0;
        loop {
            let count = std::io::Read::read(&mut file, &mut bytes).unwrap();
            if count == 0 {
                break;
            }
            assert!(bytes[..count].iter().all(|b| *b == 0));
            total += count as i64;
        }
        assert_eq!(total, SIZE);
        let size: i64 = store
            .db
            .query_row("SELECT octet_length(data) FROM task_baselines", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(size < 1024);
    }

    #[test]
    fn background_tasks_track_active_lifecycle_and_settle_on_end_or_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.sqlite");
        let store = Store::open(&db_path).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();

        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-1".into(),
                    tool_use_id: Some("tool-bg-1".into()),
                    title: Some("Run integration suite".into()),
                    command: Some("cargo test --test e2e".into()),
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-2".into(),
                    tool_use_id: Some("tool-bg-2".into()),
                    title: Some("Watch server logs".into()),
                    command: Some("tail -f server.log".into()),
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();

        let active = store.active_background_tasks(&session.id).unwrap();
        assert_eq!(active.len(), 2);
        assert!(active.iter().any(|item| {
            item.id == "bg-1"
                && item.title == "Run integration suite"
                && item.command.as_deref() == Some("cargo test --test e2e")
                && item.started_at.is_some()
        }));

        // Completing bg-1 removes it from active_background_tasks and prevents resurrection.
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-1".into(),
                    tool_use_id: None,
                    title: None,
                    command: None,
                    status: Some(SubagentStatus::Completed),
                    summary: Some("0 failures".into()),
                },
            )
            .unwrap();
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-1".into(),
                    tool_use_id: None,
                    title: None,
                    command: None,
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();
        let active_after_done = store.active_background_tasks(&session.id).unwrap();
        assert_eq!(active_after_done.len(), 1);
        assert_eq!(active_after_done[0].id, "bg-2");
        let settled_after_done = store.settled_background_tasks(&session.id).unwrap();
        assert_eq!(settled_after_done.len(), 1);
        assert_eq!(settled_after_done[0].id, "bg-1");
        assert_eq!(settled_after_done[0].status, SubagentStatus::Completed);
        assert_eq!(settled_after_done[0].summary.as_deref(), Some("0 failures"));

        // Reopening Store transitions surviving active background tasks to Unknown (inactive).
        drop(store);
        let reopened = Store::open(&db_path).unwrap();
        assert!(
            reopened
                .active_background_tasks(&session.id)
                .unwrap()
                .is_empty()
        );

        // Starting bg-3 and calling end_subagents settles active background tasks as Stopped.
        reopened
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-3".into(),
                    tool_use_id: None,
                    title: Some("Dev server".into()),
                    command: Some("npm run dev".into()),
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();
        assert_eq!(
            reopened.active_background_tasks(&session.id).unwrap().len(),
            1
        );
        reopened
            .end_subagents(&session.id, SubagentStatus::Stopped)
            .unwrap();
        assert!(
            reopened
                .active_background_tasks(&session.id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn synchronous_full_and_deferred_gc_and_sync_pin_unarchive_upserts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.sqlite");
        let store = Store::open(&db_path).unwrap();

        // 1. PRAGMA synchronous must remain FULL (2) so admissions and undo records survive power loss.
        let sync_mode: i64 = store
            .db
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sync_mode, 2, "SQLite synchronous pragma must be FULL (2)");

        // 2. Pinning and unarchiving must advance meta_seq and emit full upserts so other clients
        // never miss sessions that were previously absent from their pinned/active lists.
        let project_dir = dir.path().join("proj");
        std::fs::create_dir(&project_dir).unwrap();
        let project = store.add_project(&project_dir).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        let continue_protocol::Response::SessionStates {
            state_seq: seq_created,
            ..
        } = store.sync_session_states("srv-test", 0, 0).unwrap()
        else {
            panic!("expected initial session_states");
        };

        store.pin_session(&session.id, true).unwrap();
        let continue_protocol::Response::SessionStates {
            state_seq: seq_pinned,
            patches: pin_patches,
            upserts: pin_upserts,
            ..
        } = store
            .sync_session_states("srv-test", seq_created, 0)
            .unwrap()
        else {
            panic!("expected pin session_states");
        };
        assert!(pin_patches.is_empty());
        assert_eq!(pin_upserts.len(), 1);
        assert!(pin_upserts[0].session.pinned_at.is_some());

        store.archive_session(&session.id, true).unwrap();
        let continue_protocol::Response::SessionStates {
            state_seq: seq_archived,
            upserts: arch_upserts,
            ..
        } = store
            .sync_session_states("srv-test", seq_pinned, 0)
            .unwrap()
        else {
            panic!("expected archive session_states");
        };
        assert_eq!(arch_upserts.len(), 1);
        assert!(arch_upserts[0].session.archived);

        store.archive_session(&session.id, false).unwrap();
        let continue_protocol::Response::SessionStates {
            patches: unarch_patches,
            upserts: unarch_upserts,
            ..
        } = store
            .sync_session_states("srv-test", seq_archived, 0)
            .unwrap()
        else {
            panic!("expected unarchive session_states");
        };
        assert!(unarch_patches.is_empty());
        assert_eq!(unarch_upserts.len(), 1);
        assert!(!unarch_upserts[0].session.archived);

        // 3. Deferred background GC must never remove an older orphan object that a concurrent
        // capture already reused via existing_object() before committing SQLite references.
        let reused_obj =
            crate::snapshot_storage::save_bytes(&store.snapshot_dir, b"reused-orphan").unwrap();
        let stale_obj =
            crate::snapshot_storage::save_bytes(&store.snapshot_dir, b"stale-orphan").unwrap();
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
        for obj in [&reused_obj, &stale_obj] {
            let p = obj.path().unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(old_time)
                .unwrap();
        }
        crate::snapshot_storage::begin_startup_gc_window();
        assert!(
            crate::snapshot_storage::existing_object(
                &store.snapshot_dir,
                reused_obj.key(),
                b"reused-orphan".len() as u64,
            )
            .is_some()
        );
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        store.run_deferred_snapshot_gc(cutoff).unwrap();
        assert!(
            reused_obj.path().is_ok(),
            "reused orphan object must survive deferred background GC"
        );
        assert!(
            stale_obj.path().is_err(),
            "unreferenced stale orphan object must be collected"
        );
    }

    #[test]
    fn side_chat_initial_title_ignores_quotes_and_manifests_and_respects_manual_rename() {
        assert_eq!(
            initial_prompt_title(
                "> 父对话摘录\n\n定位缓存击穿原因\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n[{\"path\":\"a.rs\"}]",
                true
            ),
            "定位缓存击穿原因"
        );
        assert_eq!(
            initial_prompt_title("> 仅包含引用行的问题", true),
            "仅包含引用行的问题"
        );
        assert_eq!(
            initial_prompt_title(
                "\n\n会话注释（所选原文与用户评论）：\n{\"version\":1}",
                true
            ),
            "侧边聊天"
        );

        let dir = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(project_dir.path()).unwrap();
        let mut parent = store.create_session(project.id, "claude".into()).unwrap();
        parent.native_id = Some("11111111-1111-4111-8111-111111111111".into());
        parent.title = "主会话标题".into();
        parent.custom_title = true;
        store.save(&parent).unwrap();

        let side = store.open_side_chat(&parent.id, None).unwrap();
        assert_eq!(side.title, "侧边聊天");
        assert!(!side.custom_title);

        let renamed = store.rename_session(&side.id, "手动命名的侧聊").unwrap();
        assert_eq!(renamed.title, "手动命名的侧聊");
        assert!(renamed.custom_title);
    }

    #[test]
    fn upgrade_backfill_preserves_auto_naming_for_legacy_manifest_and_whitespace_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.sqlite");
        let project_dir = tempfile::tempdir().unwrap();
        let store = Store::open(&db_path).unwrap();
        let project = store.add_project(project_dir.path()).unwrap();

        let main_prompt = "  检查配置\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n[{\"path\":\"a.rs\"}]";
        let mut legacy_main = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        legacy_main.native_id = Some("11111111-1111-4111-8111-111111111111".into());
        legacy_main.title = legacy_initial_prompt_title(main_prompt, false);
        store.save(&legacy_main).unwrap();
        store
            .db
            .execute(
                "INSERT INTO requests(id,session_id,text) VALUES (?1,?2,?3)",
                params!["req-main", legacy_main.id, main_prompt],
            )
            .unwrap();

        let side_prompt = "> 父引用\n\n会话注释（所选原文与用户评论）：\n{\"version\":1}";
        let mut legacy_side = store.open_side_chat(&legacy_main.id, None).unwrap();
        legacy_side.native_id = Some("22222222-2222-4222-8222-222222222222".into());
        legacy_side.title = legacy_initial_prompt_title(side_prompt, true);
        store.save(&legacy_side).unwrap();
        store
            .db
            .execute(
                "INSERT INTO requests(id,session_id,text) VALUES (?1,?2,?3)",
                params!["req-side", legacy_side.id, side_prompt],
            )
            .unwrap();

        let mut already_named = store.create_session(project.id, "claude".into()).unwrap();
        already_named.native_id = Some("33333333-3333-4333-8333-333333333333".into());
        already_named.title = "已完成的自动标题".into();
        store.save(&already_named).unwrap();
        store
            .db
            .execute(
                "INSERT INTO requests(id,session_id,text) VALUES (?1,?2,?3)",
                params!["req-named", already_named.id, main_prompt],
            )
            .unwrap();

        store
            .db
            .execute(
                "UPDATE sessions SET data = json_remove(data, '$.title_requested')",
                [],
            )
            .unwrap();
        drop(store);

        let upgraded = Store::open(&db_path).unwrap();
        assert!(
            !upgraded.session(&legacy_main.id).unwrap().title_requested,
            "legacy main session still holding raw prompt prefix must retain auto-naming"
        );
        assert!(
            !upgraded.session(&legacy_side.id).unwrap().title_requested,
            "legacy side session still holding legacy prompt prefix must retain auto-naming"
        );
        assert!(
            upgraded.session(&already_named.id).unwrap().title_requested,
            "legacy session whose title already moved past prompt prefix marks title_requested"
        );
    }

    #[test]
    fn state_hub_never_acknowledges_unpublished_runtime_bump() {
        let hub = std::sync::Arc::new(StateHub::default());
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut writers = Vec::new();
        for worker in 0..4 {
            let hub = std::sync::Arc::clone(&hub);
            writers.push(std::thread::spawn(move || {
                for i in 0..1000 {
                    hub.bump_runtime(&format!("s-{worker}-{i}"));
                }
            }));
        }
        let reader_hub = std::sync::Arc::clone(&hub);
        let reader_done = std::sync::Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            let mut cursor = 0u64;
            while !reader_done.load(std::sync::atomic::Ordering::Relaxed) {
                match reader_hub.runtime_changed_since(cursor) {
                    Some((next, ids)) => {
                        if next > cursor {
                            assert!(
                                !ids.is_empty(),
                                "runtime_seq advanced {cursor} -> {next} without any dirty session id"
                            );
                            cursor = next;
                        }
                    }
                    None => {
                        // Overflowed 256-entry ring; reset to current published watermark.
                        cursor = reader_hub.current_watermarks().1;
                    }
                }
            }
        });
        for w in writers {
            w.join().unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        reader.join().unwrap();
        assert_eq!(hub.current_watermarks().1, 4000);
    }

    #[tokio::test]
    async fn read_pool_holds_permit_until_cancelled_blocking_query_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.sqlite");
        let store = Store::open(&db_path).unwrap();
        let pool = store.open_read_pool(4).unwrap();

        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let mut release_txs = Vec::new();
        let mut handles = Vec::new();

        for idx in 0..4 {
            let p = std::sync::Arc::clone(&pool);
            let entered = entered_tx.clone();
            let (rel_tx, rel_rx) = std::sync::mpsc::channel::<()>();
            release_txs.push(rel_tx);
            handles.push(tokio::spawn(async move {
                p.read(move |s| {
                    let _ = entered.send(idx);
                    let _ = rel_rx.recv();
                    let v: i64 = s.db.query_row("SELECT 1", [], |r| r.get(0))?;
                    Ok(v)
                })
                .await
            }));
        }

        // Wait until all 4 pool slots are actively executing inside SQLite.
        for _ in 0..4 {
            tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
                .await
                .expect("blocking reader should start")
                .expect("channel open");
        }
        assert_eq!(pool.permits.available_permits(), 0);
        assert_eq!(pool.connections.lock().unwrap().len(), 0);

        // Start a 5th reader that must wait for a real query to complete.
        let fifth_entered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fifth_flag = std::sync::Arc::clone(&fifth_entered);
        let fifth_pool = std::sync::Arc::clone(&pool);
        let fifth_handle = tokio::spawn(async move {
            fifth_pool
                .read(move |s| {
                    fifth_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    let v: i64 = s.db.query_row("SELECT 5", [], |r| r.get(0))?;
                    Ok(v)
                })
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert!(
            !fifth_entered.load(std::sync::atomic::Ordering::SeqCst),
            "5th reader must block while all 4 connections are busy"
        );

        // Abort the first async task (simulating client disconnect aborting `push_task`)
        // while its blocking SQLite query is still executing.
        handles[0].abort();
        let _ = (&mut handles[0]).await;

        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(
            !fifth_entered.load(std::sync::atomic::Ordering::SeqCst),
            "5th reader must NOT enter before the aborted task's blocking query actually finishes"
        );
        assert_eq!(pool.permits.available_permits(), 0);

        // Now unblock the aborted query's blocking thread: its lease must return the
        // connection and release the permit so the 5th reader can proceed.
        release_txs[0].send(()).unwrap();
        let fifth_res = tokio::time::timeout(std::time::Duration::from_secs(5), fifth_handle)
            .await
            .expect("5th reader should complete once aborted query finishes")
            .unwrap()
            .unwrap();
        assert_eq!(fifth_res, 5);
        assert!(fifth_entered.load(std::sync::atomic::Ordering::SeqCst));

        // Release remaining 3 readers and verify idle pool size stays strictly capped at 4.
        for tx in release_txs.into_iter().skip(1) {
            tx.send(()).unwrap();
        }
        for handle in handles.into_iter().skip(1) {
            assert_eq!(handle.await.unwrap().unwrap(), 1);
        }
        assert_eq!(pool.permits.available_permits(), 4);
        assert_eq!(
            pool.connections.lock().unwrap().len(),
            4,
            "idle connection pool must never exceed configured concurrency cap (4)"
        );
    }

    #[test]
    fn side_chat_completion_marks_idle_parent_unread_and_bumps_parent_state_seq() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let mut parent = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();
        parent.native_id = Some("native-parent".into());
        store.save(&parent).unwrap();

        store
            .begin(
                &parent.id,
                "req-parent-1",
                "main prompt",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store.state(&parent.id, Status::Completed, None).unwrap();
        store.mark_session_unread(&parent.id, false).unwrap();
        assert!(!store.session(&parent.id).unwrap().unread);

        let side = store.open_side_chat(&parent.id, None).unwrap();
        let continue_protocol::Response::SessionStates {
            state_seq: baseline_seq,
            runtime_seq: baseline_rt,
            ..
        } = store.sync_session_states("srv", 0, 0).unwrap()
        else {
            panic!("expected session_states baseline");
        };

        // Starting the side chat bumps parent's state_seq directly from Store::begin
        // so incremental SessionStates projects side_chat_status: Running without a full reset.
        store
            .begin(
                &side.id,
                "req-side-1",
                "side question",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let continue_protocol::Response::SessionStates {
            state_seq: running_seq,
            runtime_seq: running_rt,
            reset,
            patches,
            upserts,
            ..
        } = store
            .sync_session_states("srv", baseline_seq, baseline_rt)
            .unwrap()
        else {
            panic!("expected incremental session_states");
        };
        assert!(!reset);
        let parent_running_side = patches
            .iter()
            .find(|p| p.id == parent.id)
            .map(|p| (p.side_chat_status.clone(), p.unread))
            .or_else(|| {
                upserts
                    .iter()
                    .find(|u| u.session.id == parent.id)
                    .map(|u| (u.session.side_chat_status.clone(), u.session.unread))
            });
        assert_eq!(parent_running_side, Some((Some(Status::Running), false)));

        // Completing the side chat while parent is idle marks parent unread and pushes the delta.
        store.state(&side.id, Status::Completed, None).unwrap();
        assert!(store.session(&parent.id).unwrap().unread);
        let continue_protocol::Response::SessionStates {
            reset,
            patches,
            upserts,
            ..
        } = store
            .sync_session_states("srv", running_seq, running_rt)
            .unwrap()
        else {
            panic!("expected incremental session_states on side completion");
        };
        assert!(!reset);
        let parent_settled_side = patches
            .iter()
            .find(|p| p.id == parent.id)
            .map(|p| (p.side_chat_status.clone(), p.unread))
            .or_else(|| {
                upserts
                    .iter()
                    .find(|u| u.session.id == parent.id)
                    .map(|u| (u.session.side_chat_status.clone(), u.session.unread))
            });
        assert_eq!(parent_settled_side, Some((None, true)));

        // If parent itself is actively running a main turn, side-chat completion must not
        // prematurely mark parent unread before the main turn settles.
        store.mark_session_unread(&parent.id, false).unwrap();
        store
            .begin(
                &parent.id,
                "req-parent-2",
                "second main",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store
            .begin(
                &side.id,
                "req-side-2",
                "concurrent side",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store.state(&side.id, Status::Completed, None).unwrap();
        assert!(!store.session(&parent.id).unwrap().unread);
        store.state(&parent.id, Status::Completed, None).unwrap();
        assert!(store.session(&parent.id).unwrap().unread);
    }

    #[test]
    fn post_turn_background_task_and_subagent_completion_mark_idle_session_unread() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("state.sqlite")).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store
            .create_session(project.id.clone(), "claude".into())
            .unwrap();

        // Mid-turn subagents completing while the main turn is Running do not set unread early.
        store
            .begin(&session.id, "req-1", "run with bg", None, None, None, None)
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "mid-sub".into(),
                        tool_use_id: Some("tool-mid".into()),
                        title: Some("Mid-turn helper".into()),
                        agent_type: None,
                        status: Some(SubagentStatus::Running),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "mid-sub".into(),
                        tool_use_id: Some("tool-mid".into()),
                        title: None,
                        agent_type: None,
                        status: Some(SubagentStatus::Completed),
                        summary: Some("done".into()),
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        assert!(!store.session(&session.id).unwrap().unread);

        // Background task and async subagent outlive the main turn; user reads the completed main turn.
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-1".into(),
                    tool_use_id: Some("tool-bg-1".into()),
                    title: Some("Watch build".into()),
                    command: Some("npm run watch".into()),
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "async-sub".into(),
                        tool_use_id: Some("tool-sub-1".into()),
                        title: Some("Async verifier".into()),
                        agent_type: None,
                        status: Some(SubagentStatus::Running),
                        summary: None,
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        store.state(&session.id, Status::Completed, None).unwrap();
        store.mark_session_unread(&session.id, false).unwrap();
        assert!(!store.session(&session.id).unwrap().unread);

        let continue_protocol::Response::SessionStates {
            state_seq: after_read_seq,
            runtime_seq: after_read_rt,
            ..
        } = store.sync_session_states("srv", 0, 0).unwrap()
        else {
            panic!("expected session_states baseline");
        };

        // Background task settles -> marks idle session unread and bumps state_seq.
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-1".into(),
                    tool_use_id: Some("tool-bg-1".into()),
                    title: None,
                    command: None,
                    status: Some(SubagentStatus::Completed),
                    summary: Some("Build finished".into()),
                },
            )
            .unwrap();
        assert!(store.session(&session.id).unwrap().unread);
        let continue_protocol::Response::SessionStates {
            patches, upserts, ..
        } = store
            .sync_session_states("srv", after_read_seq, after_read_rt)
            .unwrap()
        else {
            panic!("expected incremental session_states");
        };
        let bg_unread = patches
            .iter()
            .find(|p| p.id == session.id)
            .map(|p| p.unread)
            .or_else(|| {
                upserts
                    .iter()
                    .find(|u| u.session.id == session.id)
                    .map(|u| u.session.unread)
            });
        assert_eq!(bg_unread, Some(true));

        // User acknowledges read; then the async subagent settles -> marks unread again.
        store.mark_session_unread(&session.id, false).unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "async-sub".into(),
                        tool_use_id: Some("tool-sub-1".into()),
                        title: None,
                        agent_type: None,
                        status: Some(SubagentStatus::Completed),
                        summary: Some("Checks passed".into()),
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        assert!(store.session(&session.id).unwrap().unread);

        // Idempotent duplicate completion on an already-settled subagent does not re-mark unread.
        store.mark_session_unread(&session.id, false).unwrap();
        store
            .event(
                &session.id,
                EventKind::Subagent {
                    update: SubagentUpdate {
                        id: "async-sub".into(),
                        tool_use_id: Some("tool-sub-1".into()),
                        title: None,
                        agent_type: None,
                        status: Some(SubagentStatus::Completed),
                        summary: Some("Checks passed".into()),
                        last_tool: None,
                    },
                },
            )
            .unwrap();
        assert!(!store.session(&session.id).unwrap().unread);

        // Forced runtime sweep (`end_subagents` on manual session close or daemon recovery)
        // must not mark an already-read idle session unread.
        store
            .update_background_task(
                &session.id,
                BackgroundTaskUpdate {
                    id: "bg-2".into(),
                    tool_use_id: None,
                    title: Some(" Watcher ".into()),
                    command: None,
                    status: Some(SubagentStatus::Running),
                    summary: None,
                },
            )
            .unwrap();
        store
            .end_subagents(&session.id, SubagentStatus::Stopped)
            .unwrap();
        assert!(!store.session(&session.id).unwrap().unread);
    }
}

#[cfg(test)]
mod read_receipt_races {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Store, Session, Session) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite");
        let mut store = Store::open(&db).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let mut main = store.create_session(project.id, "claude".into()).unwrap();
        main.native_id = Some("review-fixture".into());
        store.save(&main).unwrap();
        store
            .begin(&main.id, "main-r", "main", None, None, None, None)
            .unwrap();
        store.state(&main.id, Status::Completed, None).unwrap();
        let side = store.open_side_chat(&main.id, None).unwrap();
        (dir, store, main, side)
    }

    fn state_seq(store: &Store) -> u64 {
        let continue_protocol::Response::SessionStates { state_seq, .. } =
            store.sync_session_states("srv", 0, 0).unwrap()
        else {
            panic!("expected session states");
        };
        state_seq
    }

    fn unread_seq(store: &Store, id: &str) -> i64 {
        store
            .db
            .query_row(
                "SELECT unread_seq FROM session_activity WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn background_unread_seq(store: &Store, id: &str) -> i64 {
        store
            .db
            .query_row(
                "SELECT background_unread_seq FROM session_activity WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn last_event_seq(store: &Store, id: &str) -> i64 {
        store
            .db
            .query_row(
                "SELECT last_event_seq FROM session_activity WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn synced_generations(
        store: &Store,
        after_state_seq: u64,
        id: &str,
    ) -> (Option<f64>, Option<f64>) {
        let response = store
            .sync_session_states("srv", after_state_seq, 0)
            .unwrap();
        let continue_protocol::Response::SessionStates {
            patches, upserts, ..
        } = response
        else {
            panic!("expected incremental session states");
        };
        if let Some(patch) = patches.iter().find(|patch| patch.id == id) {
            (patch.unread_seq, patch.background_unread_seq)
        } else if let Some(upsert) = upserts.iter().find(|upsert| upsert.session.id == id) {
            (upsert.unread_seq, upsert.background_unread_seq)
        } else {
            panic!("session {id} missing from sync");
        }
    }

    #[test]
    fn stale_state_frontier_read_preserves_newer_side_unread_until_observed() {
        let (_dir, mut store, main, side) = fixture();
        let seen = state_seq(&store);
        assert!(store.session(&main.id).unwrap().unread);
        assert!(unread_seq(&store, &main.id) <= seen as i64);

        store
            .begin(&side.id, "side-r", "side", None, None, None, None)
            .unwrap();
        store.state(&side.id, Status::Completed, None).unwrap();
        assert!(store.session(&main.id).unwrap().unread);
        let latest = state_seq(&store);
        assert!(latest > seen);
        assert!(unread_seq(&store, &side.id) > seen as i64);
        let (side_unread, side_background) = synced_generations(&store, seen, &side.id);
        assert_eq!(side_unread, Some(unread_seq(&store, &side.id) as f64));
        assert_eq!(side_background, Some(0.0));

        let stale = store
            .mark_session_unread_observed(&main.id, false, None, Some(seen as f64))
            .unwrap();
        assert!(stale.unread, "stale receipt erased the newer reminder");
        drop(store);

        let reopened = Store::open(&_dir.path().join("state.sqlite")).unwrap();
        assert!(reopened.session(&main.id).unwrap().unread);
        assert!(reopened.session(&side.id).unwrap().unread);

        let legacy = reopened.mark_session_unread(&main.id, false).unwrap();
        assert!(
            legacy.unread,
            "unfenced legacy receipt must stay conservative"
        );

        // Viewing the side chat produces a receipt with the newer frontier.
        // The child can remain unread in storage; the parent reminder must no
        // longer be blocked merely because that child is still unread.
        let current = reopened
            .mark_session_unread_observed(&main.id, false, None, Some(latest as f64))
            .unwrap();
        assert!(!current.unread);
        assert!(reopened.session(&side.id).unwrap().unread);
    }

    #[test]
    fn stale_event_frontier_read_preserves_newer_main_content() {
        let (_dir, store, main, _side) = fixture();
        let before = last_event_seq(&store, &main.id);
        store
            .event(
                &main.id,
                EventKind::Text {
                    text: "late reply".into(),
                },
            )
            .unwrap();
        let after = last_event_seq(&store, &main.id);
        assert!(after > before);

        let stale = store
            .mark_session_unread_observed(&main.id, false, Some(before as f64), None)
            .unwrap();
        assert!(stale.unread);

        let zero_frontier = store
            .mark_session_unread_observed(&main.id, false, Some(0.0), Some(f64::MAX))
            .unwrap();
        assert!(zero_frontier.unread);

        let unknown_frontier = store
            .mark_session_unread_observed(&main.id, false, None, Some(f64::MAX))
            .unwrap();
        assert!(!unknown_frontier.unread);

        let current = store
            .mark_session_unread_observed(&main.id, false, Some(after as f64), None)
            .unwrap();
        assert!(!current.unread);
    }

    #[test]
    fn background_completion_advances_generation_while_owner_is_unread() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite");
        let mut store = Store::open(&db).unwrap();
        let project = store.add_project(dir.path()).unwrap();
        let session = store.create_session(project.id, "claude".into()).unwrap();
        store
            .begin(&session.id, "main", "run", None, None, None, None)
            .unwrap();
        let task = |status| BackgroundTaskUpdate {
            id: "bg".into(),
            tool_use_id: None,
            title: Some("build".into()),
            command: None,
            status: Some(status),
            summary: None,
        };
        store
            .update_background_task(&session.id, task(SubagentStatus::Running))
            .unwrap();
        store.state(&session.id, Status::Completed, None).unwrap();
        assert!(store.session(&session.id).unwrap().unread);
        assert_eq!(background_unread_seq(&store, &session.id), 0);

        let before_event = last_event_seq(&store, &session.id);
        let before_state: i64 = store
            .db
            .query_row(
                "SELECT seq FROM state_seq_counter WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let before_unread = unread_seq(&store, &session.id);
        let before_background = background_unread_seq(&store, &session.id);

        store
            .update_background_task(&session.id, task(SubagentStatus::Completed))
            .unwrap();

        assert!(store.session(&session.id).unwrap().unread);
        assert!(unread_seq(&store, &session.id) > before_unread);
        assert!(background_unread_seq(&store, &session.id) > before_background);

        let (synced_unread, synced_background) =
            synced_generations(&store, before_state as u64, &session.id);
        assert_eq!(synced_unread, Some(unread_seq(&store, &session.id) as f64));
        assert_eq!(
            synced_background,
            Some(background_unread_seq(&store, &session.id) as f64)
        );

        let stale = store
            .mark_session_unread_observed(
                &session.id,
                false,
                Some(before_event as f64),
                Some(before_state as f64),
            )
            .unwrap();
        assert!(stale.unread, "stale receipt erased the background reminder");

        drop(store);
        let reopened = Store::open(&db).unwrap();
        assert!(reopened.session(&session.id).unwrap().unread);
    }
}
