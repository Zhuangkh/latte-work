//! Bounded, size-rotating structured logging and secret-safe diagnostics.
//!
//! Uses `tracing` as the structured event/span facade while enforcing strict per-file
//! byte rotation, a hard ceiling on total retained log files, per-record byte limits,
//! symlink rejection, and private (`0700`/`0600`) permissions on Unix.

use anyhow::{Context, Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::io::AsyncReadExt;
use tracing_core::{
    Event, Interest, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};

/// Default single log file byte ceiling (10 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Default number of retained files (`active` + `4` archives = 50 MiB total cap).
pub const DEFAULT_MAX_FILES: usize = 5;
/// Default maximum serialized byte length of a single JSON log line (8 KiB).
pub const DEFAULT_MAX_ENTRY_BYTES: usize = 8 * 1024;
/// Default capacity for child `stderr` ring capture (8 KiB).
pub const DEFAULT_STDERR_RING_BYTES: usize = 8 * 1024;

thread_local! {
    static SPAN_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

static GLOBAL_LOGGER: OnceLock<Arc<RotatingWriter>> = OnceLock::new();
static PANIC_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();

/// Configuration for a size-rotating, total-size-bounded log sink.
#[derive(Clone, Debug)]
pub struct LogConfig {
    pub dir: PathBuf,
    pub file_name: String,
    pub max_file_bytes: u64,
    pub max_files: usize,
    pub max_entry_bytes: usize,
    pub mirror_stderr: bool,
    pub min_level: Level,
}

impl LogConfig {
    /// Construct a standard configuration writing `file_name` inside `dir`.
    pub fn new(dir: impl Into<PathBuf>, file_name: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            file_name: file_name.into(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_files: DEFAULT_MAX_FILES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
            mirror_stderr: false,
            min_level: env_log_level().unwrap_or(Level::INFO),
        }
    }
}

fn env_log_level() -> Option<Level> {
    let raw = std::env::var("LATTE_WORK_LOG_LEVEL").ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(Level::TRACE),
        "debug" => Some(Level::DEBUG),
        "info" => Some(Level::INFO),
        "warn" | "warning" => Some(Level::WARN),
        "error" => Some(Level::ERROR),
        _ => None,
    }
}

fn ensure_private_log_dir(dir: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        ensure!(
            !meta.file_type().is_symlink(),
            "log directory must not be a symlink: {}",
            dir.display()
        );
        ensure!(
            meta.is_dir(),
            "log directory path is not a directory: {}",
            dir.display()
        );
    } else {
        if let Some(parent) = dir.parent()
            && let Ok(parent_meta) = std::fs::symlink_metadata(parent)
        {
            ensure!(
                !parent_meta.file_type().is_symlink(),
                "log parent directory must not be a symlink: {}",
                parent.display()
            );
        }
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create log directory {}", dir.display()))?;
    }
    let meta = std::fs::symlink_metadata(dir)?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_dir(),
        "invalid log directory {}",
        dir.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn ensure_not_symlink(path: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        ensure!(
            !meta.file_type().is_symlink(),
            "refusing to write symlinked log file {}",
            path.display()
        );
        ensure!(
            meta.is_file(),
            "log path is not a regular file: {}",
            path.display()
        );
    }
    Ok(())
}

fn open_private_append(path: &Path, truncate: bool) -> Result<(File, u64)> {
    ensure_not_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc_o_nofollow());
    }
    let file = opts
        .open(path)
        .with_context(|| format!("failed to open log file {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "log handle must reference a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok((file, if truncate { 0 } else { meta.len() }))
}

#[cfg(all(unix, target_os = "macos"))]
const fn libc_o_nofollow() -> i32 {
    0x0100
}

#[cfg(all(unix, target_os = "linux"))]
const fn libc_o_nofollow() -> i32 {
    0o0400000
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
const fn libc_o_nofollow() -> i32 {
    0
}

const ASYNC_LOG_QUEUE_CAPACITY: usize = 1024;
const ASYNC_LOG_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

struct InnerWriter {
    file: File,
    current_bytes: u64,
}

enum LogCommand {
    Line { bytes: Vec<u8>, flush_now: bool },
    Flush(std::sync::mpsc::SyncSender<()>),
    Shutdown,
}

/// Thread-safe size-rotating file sink with a strict ceiling on total retained bytes
/// and a bounded non-blocking background writer queue so callers never stall on disk I/O.
pub struct RotatingWriter {
    config: LogConfig,
    tx: Mutex<Option<std::sync::mpsc::SyncSender<LogCommand>>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    dropped: Arc<AtomicU64>,
}

fn archive_path_for(config: &LogConfig, index: usize) -> PathBuf {
    if index == 0 {
        config.dir.join(&config.file_name)
    } else {
        config.dir.join(format!("{}.{index}", config.file_name))
    }
}

fn rotate_inner(config: &LogConfig, state: &mut InnerWriter) -> Result<()> {
    let _ = state.file.flush();
    if config.max_files == 1 {
        state.file.set_len(0)?;
        state.file.seek(SeekFrom::Start(0))?;
        state.current_bytes = 0;
        return Ok(());
    }
    let oldest = archive_path_for(config, config.max_files - 1);
    if oldest.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(&oldest);
    }
    for idx in (1..config.max_files - 1).rev() {
        let from = archive_path_for(config, idx);
        let to = archive_path_for(config, idx + 1);
        if from.symlink_metadata().is_ok() {
            ensure_not_symlink(&from)?;
            ensure_not_symlink(&to)?;
            let _ = std::fs::rename(&from, &to);
        }
    }
    let active = archive_path_for(config, 0);
    let first_archive = archive_path_for(config, 1);
    ensure_not_symlink(&active)?;
    ensure_not_symlink(&first_archive)?;
    if active.symlink_metadata().is_ok() {
        std::fs::rename(&active, &first_archive)?;
    }
    let (fresh, len) = open_private_append(&active, true)?;
    state.file = fresh;
    state.current_bytes = len;
    Ok(())
}

fn write_line_inner(
    config: &LogConfig,
    state: &mut InnerWriter,
    line: &[u8],
    flush_now: bool,
) -> Result<()> {
    let incoming = line.len() as u64;
    if (state.current_bytes >= config.max_file_bytes)
        || (state.current_bytes > 0
            && state.current_bytes.saturating_add(incoming) > config.max_file_bytes)
    {
        rotate_inner(config, state)?;
    }
    if !line.is_empty() {
        state.file.write_all(line)?;
        state.current_bytes = state.current_bytes.saturating_add(incoming);
        if flush_now {
            let _ = state.file.flush();
        }
        if config.mirror_stderr {
            let _ = std::io::stderr().write_all(line);
        }
    }
    Ok(())
}

impl RotatingWriter {
    /// Open or create the rotating log sink and sweep any stale overflow archives.
    pub fn open(mut config: LogConfig) -> Result<Self> {
        if config.file_name.is_empty()
            || config.file_name.contains(['/', '\\', '\0'])
            || config.file_name == "."
            || config.file_name == ".."
        {
            bail!("invalid log file name");
        }
        config.max_files = config.max_files.max(1);
        config.max_file_bytes = config.max_file_bytes.max(1024);
        config.max_entry_bytes = config
            .max_entry_bytes
            .clamp(256, config.max_file_bytes as usize);

        ensure_private_log_dir(&config.dir)?;
        sweep_excess_archives(&config.dir, &config.file_name, config.max_files);
        let active = config.dir.join(&config.file_name);
        let (file, current_bytes) = open_private_append(&active, false)?;
        let mut inner = InnerWriter {
            file,
            current_bytes,
        };
        if current_bytes >= config.max_file_bytes {
            let _ = write_line_inner(&config, &mut inner, &[], false);
        }

        let (tx, rx) = std::sync::mpsc::sync_channel::<LogCommand>(ASYNC_LOG_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let worker_dropped = Arc::clone(&dropped);
        let worker_config = config.clone();
        let worker = std::thread::Builder::new()
            .name(format!("latte-log-{}", config.file_name))
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    let missed = worker_dropped.swap(0, Ordering::Relaxed);
                    if missed > 0 {
                        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
                        if let Ok(mut notice) = serde_json::to_vec(&json!({
                            "ts": ts,
                            "level": "WARN",
                            "target": "latte_work_log::queue",
                            "dropped_entries": missed,
                            "message": "dropped log entries while async writer queue was saturated"
                        })) {
                            notice.push(b'\n');
                            let _ = write_line_inner(&worker_config, &mut inner, &notice, false);
                        }
                    }
                    match cmd {
                        LogCommand::Line { bytes, flush_now } => {
                            let _ = write_line_inner(&worker_config, &mut inner, &bytes, flush_now);
                        }
                        LogCommand::Flush(ack) => {
                            let _ = inner.file.flush();
                            let _ = ack.send(());
                        }
                        LogCommand::Shutdown => {
                            let _ = inner.file.flush();
                            break;
                        }
                    }
                }
                let _ = inner.file.flush();
            })
            .context("failed to spawn async log writer thread")?;

        Ok(Self {
            config,
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            dropped,
        })
    }

    /// Enqueue a serialized log line without blocking the caller; drops and counts on saturation.
    pub fn try_enqueue(&self, bytes: Vec<u8>, flush_now: bool) {
        let sender = match self.tx.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        };
        if let Some(tx) = sender {
            if tx.try_send(LogCommand::Line { bytes, flush_now }).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Total log entries dropped while the bounded queue was saturated since the last drain notice.
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Write a single serialized log line (including trailing `\n`), flushing within a bounded wait.
    pub fn write_line(&self, line: &[u8], flush_now: bool) -> Result<()> {
        self.try_enqueue(line.to_vec(), flush_now);
        if flush_now {
            self.flush();
        }
        Ok(())
    }

    /// Flush queued log output to the OS within a bounded timeout (never blocks indefinitely).
    pub fn flush(&self) {
        let sender = match self.tx.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        };
        if let Some(tx) = sender {
            let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(1);
            if tx.try_send(LogCommand::Flush(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(ASYNC_LOG_FLUSH_TIMEOUT);
            }
        }
    }
}

impl Drop for RotatingWriter {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.try_send(LogCommand::Shutdown);
        }
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

fn sweep_excess_archives(dir: &Path, file_name: &str, max_files: usize) {
    let prefix = format!("{file_name}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(suffix) = name.strip_prefix(&prefix)
            && let Ok(index) = suffix.parse::<usize>()
            && index >= max_files
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[derive(Default)]
struct JsonVisitor {
    fields: BTreeMap<String, Value>,
    message: Option<String>,
}

impl JsonVisitor {
    fn record_str_value(&mut self, field: &Field, raw: &str) {
        let sanitized = redact_secrets(raw);
        let clipped = clip_utf8(&sanitized, 4096);
        if field.name() == "message" {
            self.message = Some(clipped);
        } else {
            self.fields
                .insert(field.name().to_owned(), Value::String(clipped));
        }
    }
}

impl Visit for JsonVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .insert(field.name().to_owned(), Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .insert(field.name().to_owned(), Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if value.is_finite() {
            self.fields
                .insert(field.name().to_owned(), Value::from(value));
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .insert(field.name().to_owned(), Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_str_value(field, value);
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        let mut chain = value.to_string();
        let mut source = value.source();
        while let Some(cause) = source {
            chain.push_str(": ");
            chain.push_str(&cause.to_string());
            source = cause.source();
        }
        self.record_str_value(field, &chain);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let formatted = format!("{value:?}");
        self.record_str_value(field, &formatted);
    }
}

struct SpanData {
    name: &'static str,
    fields: BTreeMap<String, Value>,
}

/// Structured `tracing` subscriber backed by [`RotatingWriter`].
pub struct BoundedSubscriber {
    writer: Arc<RotatingWriter>,
    min_level: Level,
    max_entry_bytes: usize,
    next_span_id: AtomicU64,
    spans: Mutex<HashMap<u64, SpanData>>,
    pid: u32,
}

impl BoundedSubscriber {
    /// Construct a new subscriber from an opened [`RotatingWriter`].
    pub fn new(writer: Arc<RotatingWriter>) -> Self {
        let min_level = writer.config.min_level;
        let max_entry_bytes = writer.config.max_entry_bytes;
        Self {
            writer,
            min_level,
            max_entry_bytes,
            next_span_id: AtomicU64::new(1),
            spans: Mutex::new(HashMap::new()),
            pid: std::process::id(),
        }
    }

    fn level_enabled(&self, level: &Level) -> bool {
        // In tracing_core, ERROR < WARN < INFO < DEBUG < TRACE in verbosity ordering:
        // Level::ERROR is the highest severity; `level <= &self.min_level` checks verbosity.
        level <= &self.min_level
    }

    fn serialize_event(&self, event: &Event<'_>) -> Vec<u8> {
        let meta = event.metadata();
        let mut visitor = JsonVisitor::default();
        event.record(&mut visitor);

        let mut map = Map::new();
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        map.insert("ts".into(), Value::String(ts.clone()));
        map.insert("level".into(), Value::String(meta.level().as_str().into()));
        map.insert("target".into(), Value::String(meta.target().into()));
        map.insert("pid".into(), Value::from(self.pid));

        // Inherit active span fields from outer to inner so inner/event fields win.
        SPAN_STACK.with(|stack| {
            let ids = stack.borrow();
            if !ids.is_empty()
                && let Ok(spans) = self.spans.lock()
            {
                let mut span_path = Vec::with_capacity(ids.len());
                for id in ids.iter() {
                    if let Some(span) = spans.get(id) {
                        span_path.push(span.name);
                        for (k, v) in &span.fields {
                            map.insert(k.clone(), v.clone());
                        }
                    }
                }
                if !span_path.is_empty() {
                    map.insert("span".into(), Value::String(span_path.join(":")));
                }
            }
        });

        if let Some(msg) = &visitor.message {
            map.insert("message".into(), Value::String(msg.clone()));
        }
        for (k, v) in visitor.fields {
            map.insert(k, v);
        }

        let mut bytes = serde_json::to_vec(&Value::Object(map)).unwrap_or_else(|_| {
            serde_json::to_vec(&json!({
                "ts": ts,
                "level": meta.level().as_str(),
                "target": meta.target(),
                "pid": self.pid,
                "message": "log serialization fallback"
            }))
            .unwrap_or_default()
        });
        if bytes.len() + 1 > self.max_entry_bytes {
            let budget = self.max_entry_bytes.saturating_sub(192).max(32);
            let summary = visitor
                .message
                .as_deref()
                .map(|m| clip_utf8(m, budget))
                .unwrap_or_else(|| "entry truncated".into());
            bytes = serde_json::to_vec(&json!({
                "ts": ts,
                "level": meta.level().as_str(),
                "target": meta.target(),
                "pid": self.pid,
                "truncated": true,
                "message": summary,
            }))
            .unwrap_or_default();
        }
        bytes.push(b'\n');
        bytes
    }
}

impl Subscriber for BoundedSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.level_enabled(metadata.level())
    }

    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if self.level_enabled(metadata.level()) {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed);
        let mut visitor = JsonVisitor::default();
        span.record(&mut visitor);
        if let Ok(mut spans) = self.spans.lock() {
            // Guard against leaked span handles in pathological callers.
            if spans.len() < 16_384 {
                spans.insert(
                    id,
                    SpanData {
                        name: span.metadata().name(),
                        fields: visitor.fields,
                    },
                );
            }
        }
        Id::from_u64(id)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut visitor = JsonVisitor::default();
        values.record(&mut visitor);
        if let Ok(mut spans) = self.spans.lock()
            && let Some(entry) = spans.get_mut(&span.into_u64())
        {
            entry.fields.extend(visitor.fields);
        }
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let flush_now = *event.metadata().level() <= Level::WARN;
        let bytes = self.serialize_event(event);
        self.writer.try_enqueue(bytes, flush_now);
    }

    fn enter(&self, span: &Id) {
        let raw = span.into_u64();
        SPAN_STACK.with(|stack| stack.borrow_mut().push(raw));
    }

    fn exit(&self, span: &Id) {
        let raw = span.into_u64();
        SPAN_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|id| *id == raw) {
                stack.remove(pos);
            }
        });
    }

    fn try_close(&self, id: Id) -> bool {
        if let Ok(mut spans) = self.spans.lock() {
            spans.remove(&id.into_u64());
        }
        true
    }
}

impl Drop for BoundedSubscriber {
    fn drop(&mut self) {
        self.writer.flush();
    }
}

/// Initialize the global `tracing` subscriber and panic hook once per process.
pub fn init_global(config: LogConfig, component: &'static str) -> Result<Arc<RotatingWriter>> {
    if let Some(existing) = GLOBAL_LOGGER.get() {
        return Ok(Arc::clone(existing));
    }
    let writer = Arc::new(RotatingWriter::open(config)?);
    let subscriber = BoundedSubscriber::new(Arc::clone(&writer));
    // Ignore error if tests already installed a subscriber; keep writer available.
    let _ = tracing::subscriber::set_global_default(subscriber);
    let _ = GLOBAL_LOGGER.set(Arc::clone(&writer));
    install_panic_hook(component);
    Ok(writer)
}

/// Install a panic hook that emits a structured `ERROR` log and flushes the global sink.
pub fn install_panic_hook(component: &'static str) {
    PANIC_HOOK_INSTALLED.get_or_init(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".into());
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".into()
            };
            let backtrace = std::backtrace::Backtrace::force_capture().to_string();
            tracing::error!(
                target: "panic",
                component = component,
                location = %location,
                backtrace = %clip_utf8(&backtrace, 3072),
                "process panicked: {}",
                redact_secrets(&payload)
            );
            if let Some(writer) = GLOBAL_LOGGER.get() {
                writer.flush();
            }
            previous(info);
        }));
    });
}

/// Record an early daemon bootstrap failure before the global subscriber is active.
pub fn write_bootstrap_error(state_dir: &Path, message: &str) {
    let logs_dir = state_dir.join("logs");
    let Ok(writer) = RotatingWriter::open(LogConfig {
        dir: logs_dir,
        file_name: "bootstrap.log".into(),
        max_file_bytes: 256 * 1024,
        max_files: 2,
        max_entry_bytes: 4096,
        mirror_stderr: false,
        min_level: Level::ERROR,
    }) else {
        return;
    };
    let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut line = serde_json::to_vec(&json!({
        "ts": ts,
        "level": "ERROR",
        "target": "bootstrap",
        "pid": std::process::id(),
        "message": clip_utf8(&redact_secrets(message), 3072),
    }))
    .unwrap_or_default();
    line.push(b'\n');
    let _ = writer.write_line(&line, true);
}

/// Truncate `text` to at most `max_bytes` UTF-8 bytes, appending `...` when clipped.
pub fn clip_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let suffix = "...";
    if max_bytes <= suffix.len() {
        let mut end = max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - suffix.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&text[..end]);
    out.push_str(suffix);
    out
}

/// Mask common bearer tokens, API keys, URL userinfo credentials, and secret assignments.
pub fn redact_secrets(input: &str) -> String {
    let url_masked = mask_url_userinfo(input);
    let bearer_masked = mask_case_insensitive_prefix(&url_masked, "bearer ");
    let sk_masked = mask_token_prefix(&bearer_masked, "sk-", 10);
    mask_sensitive_assignments(&sk_masked)
}

fn mask_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_sep) = rest.find("://") {
        let after_scheme = scheme_sep + 3;
        out.push_str(&rest[..after_scheme]);
        rest = &rest[after_scheme..];
        let authority_end = rest
            .find(['/', '?', '#', ' ', '\t', '\n', '\r', '"', '\''])
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[redacted]@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &rest[authority_end..];
    }
    out.push_str(rest);
    out
}

fn mask_case_insensitive_prefix(input: &str, prefix_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(prefix_lower) {
        let start = cursor + rel;
        let value_start = start + prefix_lower.len();
        out.push_str(&input[cursor..value_start]);
        let rest = &input[value_start..];
        let trimmed_ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let token_rest = &rest[trimmed_ws..];
        let token_len = token_rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']'))
            .unwrap_or(token_rest.len());
        if token_len > 0 {
            out.push_str("[redacted]");
        }
        cursor = value_start + trimmed_ws + token_len;
    }
    out.push_str(&input[cursor..]);
    out
}

fn mask_token_prefix(input: &str, prefix: &str, min_tail: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        let prev_ok = pos == 0
            || !rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        let tail_len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if prev_ok && tail_len >= min_tail {
            out.push_str("[redacted]");
            rest = &after[tail_len..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn mask_sensitive_assignments(input: &str) -> String {
    const KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "access_token",
        "auth_token",
        "secret_key",
        "client_secret",
        "password",
        "passwd",
        "ssh_password",
        "credential",
        "token",
        "secret",
    ];
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap_or('\0');
        let boundary = i == 0
            || !input[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if boundary {
            let mut matched = None;
            for key in KEYS {
                if lower[i..].starts_with(key) {
                    let after_key = i + key.len();
                    let mut j = after_key;
                    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'"' | b'\'') {
                        j += 1;
                    }
                    if j < bytes.len() && matches!(bytes[j], b'=' | b':') {
                        // Avoid masking Rust/log module paths like `target::module`.
                        if bytes[j] == b':' && j + 1 < bytes.len() && bytes[j + 1] == b':' {
                            continue;
                        }
                        matched = Some((after_key, j + 1));
                        break;
                    }
                }
            }
            if let Some((after_key, sep_end)) = matched {
                out.push_str(&input[i..sep_end]);
                let mut v = sep_end;
                while v < bytes.len() && matches!(bytes[v], b' ' | b'\t') {
                    out.push(bytes[v] as char);
                    v += 1;
                }
                if v < bytes.len() && matches!(bytes[v], b'"' | b'\'') {
                    let quote = bytes[v];
                    out.push(quote as char);
                    v += 1;
                    let start_val = v;
                    while v < bytes.len() && bytes[v] != quote {
                        if bytes[v] == b'\\' && v + 1 < bytes.len() {
                            v += 2;
                        } else {
                            v += 1;
                        }
                    }
                    if v > start_val {
                        out.push_str("[redacted]");
                    }
                    if v < bytes.len() && bytes[v] == quote {
                        out.push(quote as char);
                        v += 1;
                    }
                    i = v;
                    continue;
                }
                let val_len = input[v..]
                    .find(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}' | '&')
                    })
                    .unwrap_or(input.len() - v);
                if val_len > 0 {
                    out.push_str("[redacted]");
                    i = v + val_len;
                    continue;
                }
                i = after_key;
                continue;
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Bounded ring buffer capturing the tail of a child process's `stderr` stream.
#[derive(Clone, Default)]
pub struct StderrTail {
    buf: Arc<Mutex<VecDeque<u8>>>,
    capacity: usize,
}

impl StderrTail {
    /// Spawn a background reader draining `stderr` while keeping at most `capacity` tail bytes.
    pub fn spawn(mut stderr: tokio::process::ChildStderr, capacity: usize) -> Self {
        let cap = capacity.max(256);
        let buf = Arc::new(Mutex::new(VecDeque::with_capacity(cap.min(16 * 1024))));
        let shared = Arc::clone(&buf);
        tokio::spawn(async move {
            let mut chunk = [0u8; 2048];
            while let Ok(n) = stderr.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let mut guard = match shared.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let slice = if n > cap {
                    &chunk[n - cap..n]
                } else {
                    &chunk[..n]
                };
                let overflow = (guard.len() + slice.len()).saturating_sub(cap);
                if overflow > 0 {
                    let drop_len = overflow.min(guard.len());
                    guard.drain(..drop_len);
                }
                guard.extend(slice.iter().copied());
            }
        });
        Self { buf, capacity: cap }
    }

    /// Return the captured `stderr` tail as a trimmed, secret-redacted UTF-8 string.
    pub fn snapshot_redacted(&self) -> String {
        let bytes: Vec<u8> = match self.buf.lock() {
            Ok(g) => g.iter().copied().collect(),
            Err(p) => p.into_inner().iter().copied().collect(),
        };
        if bytes.is_empty() {
            return String::new();
        }
        let text = String::from_utf8_lossy(&bytes);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        clip_utf8(&redact_secrets(trimmed), self.capacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size_and_enforces_strict_total_file_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        // Leave a stale overflow archive to verify startup sweeping.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.log.9"), b"stale").unwrap();

        let writer = Arc::new(
            RotatingWriter::open(LogConfig {
                dir: dir.clone(),
                file_name: "server.log".into(),
                max_file_bytes: 1536,
                max_files: 3,
                max_entry_bytes: 512,
                mirror_stderr: false,
                min_level: Level::INFO,
            })
            .unwrap(),
        );
        assert!(!dir.join("server.log.9").exists());

        let subscriber = BoundedSubscriber::new(Arc::clone(&writer));
        tracing::subscriber::with_default(subscriber, || {
            for idx in 0..40 {
                let span = tracing::info_span!("rpc", session_id = "sess-1", seq = idx);
                let _guard = span.enter();
                tracing::error!(
                    method = "send",
                    "simulated failure payload {}",
                    "x".repeat(120)
                );
            }
        });

        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            assert!(
                meta.len() <= 1536,
                "file {} exceeded cap: {}",
                entry.path().display(),
                meta.len()
            );
            total_bytes += meta.len();
            files.push(entry.file_name().to_string_lossy().into_owned());
        }
        files.sort();
        assert_eq!(files, vec!["server.log", "server.log.1", "server.log.2"]);
        assert!(total_bytes <= 1536 * 3);

        // Verify valid JSON-lines output and span field propagation.
        let latest = std::fs::read_to_string(dir.join("server.log")).unwrap();
        for line in latest.lines() {
            let parsed: Value = serde_json::from_str(line).unwrap();
            assert_eq!(parsed["level"], "ERROR");
            assert_eq!(parsed["session_id"], "sess-1");
            assert_eq!(parsed["method"], "send");
            assert_eq!(parsed["span"], "rpc");
        }
    }

    #[test]
    fn truncates_oversized_entries_into_valid_json() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        let writer = Arc::new(
            RotatingWriter::open(LogConfig {
                dir: dir.clone(),
                file_name: "desktop.log".into(),
                max_file_bytes: 8192,
                max_files: 2,
                max_entry_bytes: 400,
                mirror_stderr: false,
                min_level: Level::WARN,
            })
            .unwrap(),
        );
        let subscriber = BoundedSubscriber::new(writer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("filtered out info line");
            tracing::error!("oversized message: {}", "中a".repeat(600));
        });
        let content = std::fs::read_to_string(dir.join("desktop.log")).unwrap();
        let lines: Vec<_> = content.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() < 400);
        let parsed: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["level"], "ERROR");
    }

    #[test]
    fn redacts_tokens_urls_and_secret_assignments() {
        let raw = "Authorization: Bearer secret-jwt-12345 url=https://alice:hunter2@proxy.internal:8080/v1 key=sk-abcdefghijklmnopqrstuvwxyz1234 password=\"my-ssh-pass\" target::module";
        let masked = redact_secrets(raw);
        assert!(!masked.contains("secret-jwt-12345"), "{masked}");
        assert!(!masked.contains("alice:hunter2"), "{masked}");
        assert!(!masked.contains("sk-abcdef"), "{masked}");
        assert!(!masked.contains("my-ssh-pass"), "{masked}");
        assert!(
            masked.contains("https://[redacted]@proxy.internal:8080/v1"),
            "{masked}"
        );
        assert!(masked.contains("target::module"), "{masked}");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_log_directory_and_enforces_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("symlink-logs");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(RotatingWriter::open(LogConfig::new(&link, "server.log")).is_err());

        let valid = tmp.path().join("private-logs");
        let writer = RotatingWriter::open(LogConfig::new(&valid, "server.log")).unwrap();
        writer.write_line(b"{\"ok\":true}\n", true).unwrap();
        let dir_mode = std::fs::metadata(&valid).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(valid.join("server.log"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_tail_retains_bounded_redacted_output() {
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg("printf 'prefix-%0400d\\nssh error Bearer super-secret-token\\n' 0 >&2")
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let tail = StderrTail::spawn(child.stderr.take().unwrap(), 256);
        let _ = child.wait().await.unwrap();
        // Give the background reader a moment to drain EOF.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let captured = tail.snapshot_redacted();
        assert!(captured.len() <= 256);
        assert!(captured.contains("ssh error"));
        assert!(!captured.contains("super-secret-token"));
    }
}
