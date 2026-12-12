//! Durable pre-request worktree baselines with deadline-bound capture. Read-only inspection never
//! changes the user's index, refs or files. Shared-directory attribution is temporal.
use crate::{
    files,
    managed_recovery::ManagedRecoveryExclusions,
    snapshot_storage::{self, Contents, Object, SnapshotCancelled},
    store::now,
};
use anyhow::{Context, Result, bail};
use continue_protocol::{ChangeSummary, TaskChange};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(unix)]
#[path = "task_changes/unix.rs"]
mod backend;
#[cfg(windows)]
#[path = "task_changes/windows.rs"]
mod backend;

pub const UNDO_SUPPORTED: bool = backend::UNDO_SUPPORTED;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Identity {
    Unix((u64, u64)),
    Windows { windows_v1: WindowsIdentity },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WindowsIdentity {
    pub(crate) volume: u64,
    pub(crate) file_id: [u8; 16],
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WindowsFile {
    identity: WindowsIdentity,
    security: String,
    attributes: u32,
}
#[cfg(windows)]
struct CapturedFile {
    bytes: Contents,
    mode: Option<u32>,
    windows: Option<WindowsFile>,
    undo_unavailable: Option<String>,
}
use std::{
    collections::BTreeMap,
    io::Read as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt};
// Only the wire preview is capped; captured files and statistics are complete.
const DIFF_PREVIEW_LIMIT: usize = 512 * 1024;

async fn read_chunks(mut input: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let count = input.read(&mut chunk).await?;
        if count == 0 {
            return Ok(bytes);
        }
        bytes.try_reserve(count).context("无法分配文件快照内存")?;
        bytes.extend_from_slice(&chunk[..count]);
        tokio::task::yield_now().await;
    }
}

async fn git_paths(
    root: &Path,
    excluded: Option<&Path>,
    target_path: Option<&str>,
) -> Result<Vec<u8>> {
    let mut command = crate::agent_environment::command("git");
    command.args([
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "ls-files",
        "--full-name",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--exclude=.venv/",
        "--exclude=venv/",
        "--exclude=__pycache__/",
        "--exclude=dist/",
    ]);
    if let Some(relative) = excluded
        .and_then(|path| path.strip_prefix(root).ok())
        .filter(|path| !path.as_os_str().is_empty())
    {
        let mut pattern = String::from("--exclude=/");
        for c in latte_work_platform::paths::relative_text(relative)?.chars() {
            if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern.push('/');
        command.arg(pattern);
    }
    let mut child = command
        .args(["--", target_path.unwrap_or(".")])
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("git stdout missing")?;
    let mut stderr = child
        .stderr
        .take()
        .context("git stderr missing")?
        .take(8193);
    let (paths, ()) = tokio::try_join!(read_chunks(stdout), async {
        let mut errors = Vec::new();
        stderr.read_to_end(&mut errors).await?;
        anyhow::ensure!(errors.len() <= 8192, "Git 错误信息超出读取上限");
        Ok::<_, anyhow::Error>(())
    })?;
    anyhow::ensure!(child.wait().await?.success(), "无法枚举项目文件");
    Ok(paths)
}
fn no_symlink_ancestors(root: &Path, relative: &Path) -> Result<()> {
    let mut path = root.to_path_buf();
    if latte_work_platform::fs::is_link(&path.symlink_metadata()?) {
        bail!("拒绝采集符号链接目录");
    }
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            bail!("路径必须位于项目目录内");
        }
        path.push(component);
        if latte_work_platform::fs::is_link(&path.symlink_metadata()?) {
            bail!("拒绝采集符号链接路径");
        }
    }
    Ok(())
}
fn if_present<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
fn inventory_directory(root: &Path, path: &Path) -> Result<Option<std::fs::ReadDir>> {
    if_present(
        no_symlink_ancestors(root, path.strip_prefix(root)?).and_then(|()| Ok(path.read_dir()?)),
    )
}
fn inventory_entry_metadata(
    root: &Path,
    canonical_root: &Path,
    entry: &std::fs::DirEntry,
) -> Result<Option<std::fs::Metadata>> {
    let path = entry.path();
    if_present((|| {
        let metadata = path.symlink_metadata()?;
        if !latte_work_platform::fs::is_link(&metadata) {
            no_symlink_ancestors(root, path.strip_prefix(root)?)?;
            anyhow::ensure!(
                path.canonicalize()?.starts_with(canonical_root),
                "拒绝访问指向项目外部的路径"
            );
        }
        Ok(metadata)
    })())
}
fn decode_git_paths(
    bytes: &[u8],
    prefix: &str,
    root: &Path,
    excluded: Option<&Path>,
) -> (Vec<String>, bool) {
    let mut paths = Vec::new();
    let mut partial = false;
    for raw in bytes.split(|b| *b == 0).filter(|raw| !raw.is_empty()) {
        match std::str::from_utf8(raw) {
            Ok(path) => {
                if let Some(path) = path.strip_prefix(prefix)
                    && !excluded.is_some_and(|excluded| root.join(path).starts_with(excluded))
                {
                    paths.push(path.to_owned());
                }
            }
            Err(_) => partial = true,
        }
    }
    (paths, partial)
}
#[cfg(test)]
async fn inventory(root: &Path) -> Result<(Vec<String>, bool)> {
    inventory_with(root, None, &ManagedRecoveryExclusions::empty()).await
}
async fn inventory_with(
    root: &Path,
    excluded: Option<&Path>,
    exclusions: &ManagedRecoveryExclusions,
) -> Result<(Vec<String>, bool)> {
    let canonical = root.canonicalize()?;
    let (inside, truncated) = match files::git(root, &["rev-parse", "--is-inside-work-tree"]).await
    {
        Ok(result) => result,
        Err(error) if error.is::<files::NotGitRepository>() => (String::new(), false),
        Err(error) => return Err(error),
    };
    if inside.trim() == "true" && !truncated {
        let ((prefix, a), paths) = tokio::try_join!(
            files::git(root, &["rev-parse", "--show-prefix"]),
            git_paths(&canonical, excluded, None),
        )?;
        let (paths, partial) =
            decode_git_paths(&paths, prefix.trim_end_matches('\n'), &canonical, excluded);
        let mut visible = Vec::new();
        for path in paths {
            // Retain the link entry so capture marks it partial without reading it.
            let link = root
                .join(&path)
                .symlink_metadata()
                .is_ok_and(|metadata| latte_work_platform::fs::is_link(&metadata));
            if link || !exclusions.contains(root, &path)? {
                visible.push(path);
            }
        }
        return Ok((visible, a || partial));
    }
    let root = root.to_owned();
    let excluded = excluded.map(Path::to_owned);
    let exclusions = exclusions.clone();
    tokio::task::spawn_blocking(move || {
        ordinary_inventory(&root, &canonical, excluded.as_deref(), &exclusions)
    })
    .await?
}
fn ordinary_inventory(
    root: &Path,
    canonical_root: &Path,
    excluded: Option<&Path>,
    exclusions: &ManagedRecoveryExclusions,
) -> Result<(Vec<String>, bool)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    let mut directories = vec![root.to_path_buf()];
    let mut paths = Vec::new();
    let mut truncated = false;
    while let Some(directory) = directories.pop() {
        if let Some(path) = if_present(directory.canonicalize().map_err(Into::into))? {
            if excluded.is_some_and(|excluded| path.starts_with(excluded)) {
                continue;
            }
        } else {
            continue;
        }
        anyhow::ensure!(std::time::Instant::now() < deadline, "读取任务变更基线超时");
        let Some(entries) = inventory_directory(root, &directory)? else {
            continue;
        };
        for entry in entries {
            anyhow::ensure!(std::time::Instant::now() < deadline, "读取任务变更基线超时");
            let Some(entry) = if_present(entry.map_err(Into::into))? else {
                continue;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                truncated = true;
                continue;
            };
            if matches!(
                name,
                ".git"
                    | "node_modules"
                    | "target"
                    | ".DS_Store"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | "dist"
            ) {
                continue;
            }
            let relative =
                latte_work_platform::paths::relative_text(entry.path().strip_prefix(root)?)?;
            let Some(kind) = inventory_entry_metadata(root, canonical_root, &entry)? else {
                continue;
            };
            if latte_work_platform::fs::is_link(&kind) {
                truncated = true;
                continue;
            }
            if exclusions.contains(root, &relative)? {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() {
                paths.push(relative);
            } else {
                truncated = true;
            }
        }
    }
    paths.sort();
    Ok((paths, truncated))
}
fn is_excluded_ordinary_component(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | ".DS_Store"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "dist"
    )
}

async fn path_eligible_in_snapshot(
    root: &Path,
    canonical_root: &Path,
    path: &str,
    excluded: Option<&Path>,
    exclusions: &ManagedRecoveryExclusions,
) -> Result<bool> {
    validate_path(path)?;
    if excluded.is_some_and(|ex| canonical_root.join(path).starts_with(ex))
        || exclusions.contains(root, path)?
    {
        return Ok(false);
    }
    let (inside, truncated) = match files::git(root, &["rev-parse", "--is-inside-work-tree"]).await
    {
        Ok(result) => result,
        Err(error) if error.is::<files::NotGitRepository>() => (String::new(), false),
        Err(error) => return Err(error),
    };
    if inside.trim() == "true" && !truncated {
        let ((prefix, _), raw) = tokio::try_join!(
            files::git(root, &["rev-parse", "--show-prefix"]),
            git_paths(canonical_root, excluded, Some(path)),
        )?;
        let (paths, _) = decode_git_paths(
            &raw,
            prefix.trim_end_matches('\n'),
            canonical_root,
            excluded,
        );
        return Ok(paths.iter().any(|candidate| candidate == path));
    }
    for component in Path::new(path).components() {
        let std::path::Component::Normal(part) = component else {
            return Ok(false);
        };
        let Some(name) = part.to_str() else {
            return Ok(false);
        };
        if is_excluded_ordinary_component(name) {
            return Ok(false);
        }
    }
    let target = root.join(path);
    if target.symlink_metadata().is_ok() {
        no_symlink_ancestors(root, Path::new(path))?;
        files::resolve(root, path)?;
    }
    Ok(true)
}

const BINARY_SNIFF_BYTES: usize = 8000;
const MAX_DIFF_LINES: usize = 2_000_000;
const MAX_MYERS_DISTANCE: usize = 4096;

struct StreamedFileSummary {
    size: u64,
    sha256: String,
    is_binary: bool,
    line_count: u32,
    line_hashes: Option<Vec<u64>>,
}

struct LineDigestAccumulator {
    size: u64,
    sha: sha2::Sha256,
    binary_checked: usize,
    is_binary: bool,
    line_count: u32,
    line_hashes: Option<Vec<u64>>,
    cur_hash: u64,
    cur_len: u64,
}

impl LineDigestAccumulator {
    fn new(collect_lines: bool) -> Self {
        use sha2::Digest;
        Self {
            size: 0,
            sha: sha2::Sha256::new(),
            binary_checked: 0,
            is_binary: false,
            line_count: 0,
            line_hashes: collect_lines.then(Vec::new),
            cur_hash: 0xcbf29ce484222325,
            cur_len: 0,
        }
    }

    fn update(&mut self, chunk: &[u8]) {
        use sha2::Digest;
        if chunk.is_empty() {
            return;
        }
        self.size = self.size.saturating_add(chunk.len() as u64);
        self.sha.update(chunk);
        if !self.is_binary && self.binary_checked < BINARY_SNIFF_BYTES {
            let inspect = chunk.len().min(BINARY_SNIFF_BYTES - self.binary_checked);
            if chunk[..inspect].contains(&0) {
                self.is_binary = true;
                self.line_hashes = None;
            }
            self.binary_checked += inspect;
        }
        if self.is_binary {
            return;
        }
        for &byte in chunk {
            self.cur_hash ^= u64::from(byte);
            self.cur_hash = self.cur_hash.wrapping_mul(0x100000001b3);
            self.cur_len = self.cur_len.saturating_add(1);
            if byte == b'\n' {
                self.finish_line();
            }
        }
    }

    fn finish_line(&mut self) {
        self.line_count = self.line_count.saturating_add(1);
        let finalized = self.cur_hash ^ self.cur_len.rotate_left(17);
        if let Some(hashes) = self.line_hashes.as_mut() {
            if hashes.len() < MAX_DIFF_LINES {
                hashes.push(finalized);
            } else {
                self.line_hashes = None;
            }
        }
        self.cur_hash = 0xcbf29ce484222325;
        self.cur_len = 0;
    }

    fn finish(mut self) -> StreamedFileSummary {
        use sha2::Digest;
        if !self.is_binary && self.cur_len > 0 {
            self.finish_line();
        }
        StreamedFileSummary {
            size: self.size,
            sha256: format!("{:x}", self.sha.finalize()),
            is_binary: self.is_binary,
            line_count: self.line_count,
            line_hashes: self.line_hashes,
        }
    }
}

fn stream_contents_summary(
    contents: &Contents,
    collect_lines: bool,
) -> Result<StreamedFileSummary> {
    let mut acc = LineDigestAccumulator::new(collect_lines);
    contents.stream_chunks(|chunk| {
        acc.update(chunk);
        Ok(())
    })?;
    Ok(acc.finish())
}

fn stream_std_file_summary(
    mut file: std::fs::File,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(),
) -> Result<StreamedFileSummary> {
    const PROGRESS_CHUNK_STRIDE: usize = 16; // 1 MiB per heartbeat
    let mut acc = LineDigestAccumulator::new(false);
    let mut chunk = [0u8; 64 * 1024];
    let mut chunks_read = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SnapshotCancelled.into());
        }
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        acc.update(&chunk[..n]);
        chunks_read += 1;
        if chunks_read.is_multiple_of(PROGRESS_CHUNK_STRIDE) {
            on_progress();
        }
    }
    Ok(acc.finish())
}

#[cfg(unix)]
fn read_std_file_cancelable(
    mut file: std::fs::File,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(),
) -> Result<Vec<u8>> {
    const PROGRESS_CHUNK_STRIDE: usize = 16;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    let mut chunks_read = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SnapshotCancelled.into());
        }
        let count = file.read(&mut chunk)?;
        if count == 0 {
            return Ok(bytes);
        }
        bytes.try_reserve(count).context("无法分配文件快照内存")?;
        bytes.extend_from_slice(&chunk[..count]);
        chunks_read += 1;
        if chunks_read.is_multiple_of(PROGRESS_CHUNK_STRIDE) {
            on_progress();
        }
    }
}

fn open_regular_nofollow(target: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(target)
    }
    #[cfg(windows)]
    {
        latte_work_platform::fs::open_regular_file(target)
    }
}

fn is_symlink_open_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(nix::libc::ELOOP)
    }
    #[cfg(windows)]
    {
        error.kind() == std::io::ErrorKind::InvalidInput
    }
}

struct ParallelScanConfig {
    workers: usize,
    stall_timeout: Duration,
    total_cap: Duration,
    external_cancel: Option<Arc<AtomicBool>>,
    label: &'static str,
    timeout_message: &'static str,
    stall_message: &'static str,
}

async fn run_parallel_scan<T, F>(
    total: usize,
    cfg: ParallelScanConfig,
    worker_fn: F,
) -> Result<Vec<T>>
where
    T: Send + 'static,
    F: Fn(
            usize,
            &mut std::collections::HashMap<PathBuf, bool>,
            &AtomicBool,
            &dyn Fn(),
        ) -> Result<T>
        + Send
        + Sync
        + 'static,
{
    if total == 0 {
        return Ok(Vec::new());
    }
    let started = std::time::Instant::now();
    let cancel = Arc::new(AtomicBool::new(false));
    let completed = Arc::new(AtomicUsize::new(0));
    let last_progress_ms = Arc::new(AtomicU64::new(0));
    let next_idx = Arc::new(AtomicUsize::new(0));
    let worker_fn = Arc::new(worker_fn);
    let worker_count = cfg.workers.clamp(1, 8).min(total);
    let done_notify = Arc::new(tokio::sync::Notify::new());
    let active_workers = Arc::new(AtomicUsize::new(worker_count));

    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let cancel_ref = Arc::clone(&cancel);
        let completed_ref = Arc::clone(&completed);
        let progress_ref = Arc::clone(&last_progress_ms);
        let next_ref = Arc::clone(&next_idx);
        let fn_ref = Arc::clone(&worker_fn);
        let active_ref = Arc::clone(&active_workers);
        let notify_ref = Arc::clone(&done_notify);
        handles.push(tokio::task::spawn_blocking(move || {
            let mut checked_dirs = std::collections::HashMap::new();
            let mut local: Vec<(usize, T)> = Vec::new();
            let mark_progress = || {
                let now_ms = started.elapsed().as_millis() as u64;
                progress_ref.fetch_max(now_ms, Ordering::Release);
            };
            let outcome: Result<Vec<(usize, T)>> = (|| {
                loop {
                    if cancel_ref.load(Ordering::Acquire) {
                        return Err(SnapshotCancelled.into());
                    }
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let item = fn_ref(idx, &mut checked_dirs, &cancel_ref, &mark_progress)?;
                    local.push((idx, item));
                    completed_ref.fetch_add(1, Ordering::Relaxed);
                    mark_progress();
                }
                Ok(local)
            })();
            if outcome.is_err() {
                cancel_ref.store(true, Ordering::Release);
            }
            if active_ref.fetch_sub(1, Ordering::AcqRel) == 1 {
                notify_ref.notify_one();
            }
            outcome
        }));
    }

    let stall_ms = cfg.stall_timeout.as_millis() as u64;
    let poll_interval = Duration::from_millis(40);
    loop {
        if active_workers.load(Ordering::Acquire) == 0 {
            break;
        }
        if cfg
            .external_cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
        {
            cancel.store(true, Ordering::Release);
            tracing::info!(
                target: "continue_server::snapshot",
                label = cfg.label,
                duration_ms = started.elapsed().as_millis() as u64,
                completed_files = completed.load(Ordering::Relaxed),
                total_files = total,
                "workspace snapshot scan cancelled by caller"
            );
            return Err(SnapshotCancelled.into());
        }
        let elapsed = started.elapsed();
        let now_ms = elapsed.as_millis() as u64;
        if elapsed >= cfg.total_cap {
            cancel.store(true, Ordering::Release);
            tracing::error!(
                target: "continue_server::snapshot",
                label = cfg.label,
                duration_ms = now_ms,
                completed_files = completed.load(Ordering::Relaxed),
                total_files = total,
                max_ms = cfg.total_cap.as_millis() as u64,
                "workspace snapshot scan exceeded total cap"
            );
            bail!("{}", cfg.timeout_message);
        }
        let last_ms = last_progress_ms.load(Ordering::Acquire);
        if now_ms.saturating_sub(last_ms) >= stall_ms {
            cancel.store(true, Ordering::Release);
            tracing::error!(
                target: "continue_server::snapshot",
                label = cfg.label,
                duration_ms = now_ms,
                completed_files = completed.load(Ordering::Relaxed),
                total_files = total,
                stall_ms = stall_ms,
                "workspace snapshot scan stalled with zero file progress"
            );
            bail!("{}", cfg.stall_message);
        }
        tokio::select! {
            _ = done_notify.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }

    let mut ordered: Vec<Option<T>> = (0..total).map(|_| None).collect();
    let mut first_real_error: Option<anyhow::Error> = None;
    let mut saw_cancel = false;
    for handle in handles {
        match handle.await {
            Ok(Ok(batch)) => {
                for (idx, value) in batch {
                    ordered[idx] = Some(value);
                }
            }
            Ok(Err(error)) => {
                if error.chain().any(|cause| cause.is::<SnapshotCancelled>()) {
                    saw_cancel = true;
                } else if first_real_error.is_none() {
                    first_real_error = Some(error);
                }
            }
            Err(join_err) => {
                if first_real_error.is_none() {
                    first_real_error =
                        Some(anyhow::Error::from(join_err).context("快照扫描线程异常退出"));
                }
            }
        }
    }
    if cfg
        .external_cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Acquire))
    {
        return Err(SnapshotCancelled.into());
    }
    if let Some(error) = first_real_error {
        return Err(error);
    }
    if saw_cancel {
        return Err(SnapshotCancelled.into());
    }
    ordered
        .into_iter()
        .map(|slot| slot.context("快照扫描结果缺失"))
        .collect()
}

async fn inventory_cancelable(
    root: &Path,
    excluded: Option<&Path>,
    exclusions: &ManagedRecoveryExclusions,
    budget: Duration,
    external_cancel: Option<&Arc<AtomicBool>>,
) -> Result<(Vec<String>, bool)> {
    if external_cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(SnapshotCancelled.into());
    }
    let deadline = tokio::time::Instant::now() + budget;
    let inv_fut = inventory_with(root, excluded, exclusions);
    tokio::pin!(inv_fut);
    loop {
        if external_cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(SnapshotCancelled.into());
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("枚举工作区文件超时");
        }
        let step = remaining.min(Duration::from_millis(50));
        tokio::select! {
            res = &mut inv_fut => return res,
            _ = tokio::time::sleep(step) => {}
        }
    }
}

async fn stream_disk_file_summary(
    mut file: tokio::fs::File,
    collect_lines: bool,
) -> Result<StreamedFileSummary> {
    let mut acc = LineDigestAccumulator::new(collect_lines);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        acc.update(&chunk[..n]);
        tokio::task::yield_now().await;
    }
    Ok(acc.finish())
}

fn myers_bounded(a: &[u64], b: &[u64], max_d: usize) -> Option<(usize, usize)> {
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > max_d {
        return None;
    }
    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 1];
    for d in 0..=max_d {
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                let added = (d + m).saturating_sub(n) / 2;
                let removed = (d + n).saturating_sub(m) / 2;
                return Some((added, removed));
            }
            k += 2;
        }
    }
    None
}

fn patience_anchors(
    a: &[u64],
    counts_a: &std::collections::HashMap<u64, (u32, usize)>,
    counts_b: &std::collections::HashMap<u64, (u32, usize)>,
) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (ia, &h) in a.iter().enumerate() {
        if let (Some(&(1, _)), Some(&(1, ib))) = (counts_a.get(&h), counts_b.get(&h)) {
            pairs.push((ia, ib));
        }
    }
    if pairs.is_empty() {
        return Vec::new();
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (idx, &(_, ib)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&tail_idx| pairs[tail_idx].1 < ib);
        if pos > 0 {
            prev[idx] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(idx);
        } else {
            tails[pos] = idx;
        }
    }
    let mut out = Vec::with_capacity(tails.len());
    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        out.push(pairs[idx]);
        cur = prev[idx];
    }
    out.reverse();
    out
}

const MAX_MIDDLE_SNAKE_SUM: usize = 16_384;
const MAX_MINIMAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DIFF_WORK_SPLITS: usize = 2_048;

fn downsample_positions(positions: Vec<usize>, limit: usize) -> Vec<usize> {
    if positions.len() <= limit || limit < 2 {
        return positions;
    }
    let total = positions.len();
    let mut out = Vec::with_capacity(limit);
    // Always retain both endpoints (`0` and `total - 1`) so shifted periodic blocks
    // align at their exact boundaries instead of leaving a partial-period overhang.
    for i in 0..limit {
        let idx = if i + 1 == limit {
            total - 1
        } else {
            i * (total - 1) / (limit - 1)
        };
        if out.last().copied() != Some(positions[idx]) {
            out.push(positions[idx]);
        }
    }
    out
}

fn patience_coverage(a: &[u64], b: &[u64], anchors: &[(usize, usize)]) -> usize {
    if anchors.is_empty() {
        return 0;
    }
    let mut covered = 0usize;
    let mut prev_a = 0usize;
    let mut prev_b = 0usize;
    for &(ia, ib) in anchors {
        if ia < prev_a || ib < prev_b {
            continue;
        }
        let mut lo_a = ia;
        let mut lo_b = ib;
        while lo_a > prev_a && lo_b > prev_b && a[lo_a - 1] == b[lo_b - 1] {
            lo_a -= 1;
            lo_b -= 1;
        }
        let mut hi_a = ia + 1;
        let mut hi_b = ib + 1;
        while hi_a < a.len() && hi_b < b.len() && a[hi_a] == b[hi_b] {
            hi_a += 1;
            hi_b += 1;
        }
        covered = covered.saturating_add(hi_a - lo_a);
        prev_a = hi_a;
        prev_b = hi_b;
    }
    covered.min(a.len()).min(b.len())
}

fn overlap_len(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> usize {
    let lo = a_start.max(b_start);
    let hi = a_start
        .saturating_add(a_len)
        .min(b_start.saturating_add(b_len));
    hi.saturating_sub(lo)
}

#[derive(Clone, Copy)]
struct DiffRun {
    lo_a: usize,
    lo_b: usize,
    len: usize,
}

struct DiffRunChain {
    runs: Vec<DiffRun>,
    weight: usize,
}

fn histogram_best_chain(
    a: &[u64],
    b: &[u64],
    counts_a: &std::collections::HashMap<u64, (u32, usize)>,
    counts_b: &std::collections::HashMap<u64, (u32, usize)>,
) -> Option<DiffRunChain> {
    const POSITION_SAMPLES: usize = 64;
    const MAX_POSITIONS_PER_HASH: usize = 32;
    const MIN_RUN_LEN: usize = 16;
    const MAX_RUNS_PER_HASH: usize = 16;
    const MAX_CHAIN_RUNS: usize = 128;
    const MAX_HASH_EXPAND_STEPS: usize = 250_000;
    const MAX_TOTAL_EXPAND_STEPS: usize = 4_000_000;

    let n = a.len();
    let m = b.len();
    let mut rare: Vec<(u32, u64)> = Vec::new();
    for (&h, &(ca, _)) in counts_a {
        if let Some(&(cb, _)) = counts_b.get(&h) {
            let score = ca.saturating_add(cb);
            rare.push((score, h));
        }
    }
    if rare.is_empty() {
        return None;
    }
    let inspect = rare.len().min(8);
    rare.select_nth_unstable(inspect - 1);
    rare.truncate(inspect);
    rare.sort_unstable();

    // Combine lowest-frequency shared hashes with evenly-spaced position samples across `a`
    // so every large reordered/repeated block is discovered even when unique decoy lines
    // occupy every low-frequency slot.
    let mut candidate_hashes: Vec<(u32, u64)> = Vec::with_capacity(inspect + POSITION_SAMPLES);
    let mut seen: std::collections::HashSet<u64> =
        std::collections::HashSet::with_capacity(inspect + POSITION_SAMPLES + 8);
    for (score, h) in rare {
        if seen.insert(h) {
            candidate_hashes.push((score, h));
        }
    }
    if n > 0 {
        let sample_count = n.min(POSITION_SAMPLES);
        for i in 0..sample_count {
            let idx = if sample_count == 1 {
                0
            } else {
                i * (n - 1) / (sample_count - 1)
            };
            let h = a[idx];
            if let (Some(&(ca, _)), Some(&(cb, _))) = (counts_a.get(&h), counts_b.get(&h))
                && seen.insert(h)
            {
                candidate_hashes.push((ca.saturating_add(cb), h));
            }
        }
    }
    // Expand rarer block-specific hashes before file-wide separators.
    candidate_hashes.sort_unstable();

    let mut map_a: std::collections::HashMap<u64, Vec<usize>> =
        std::collections::HashMap::with_capacity(candidate_hashes.len());
    let mut map_b: std::collections::HashMap<u64, Vec<usize>> =
        std::collections::HashMap::with_capacity(candidate_hashes.len());
    for (i, &h) in a.iter().enumerate() {
        if seen.contains(&h) {
            map_a.entry(h).or_default().push(i);
        }
    }
    for (i, &h) in b.iter().enumerate() {
        if seen.contains(&h) {
            map_b.entry(h).or_default().push(i);
        }
    }

    let mut discovered: std::collections::HashMap<isize, Vec<(usize, usize)>> =
        std::collections::HashMap::new();
    let mut all_runs: Vec<DiffRun> = Vec::new();
    let mut total_steps = 0usize;

    for (_, pivot_hash) in candidate_hashes {
        if total_steps >= MAX_TOTAL_EXPAND_STEPS {
            break;
        }
        let Some(raw_a) = map_a.remove(&pivot_hash) else {
            continue;
        };
        let Some(raw_b) = map_b.remove(&pivot_hash) else {
            continue;
        };
        let pos_a = downsample_positions(raw_a, MAX_POSITIONS_PER_HASH);
        let pos_b = downsample_positions(raw_b, MAX_POSITIONS_PER_HASH);
        let mut hash_runs: Vec<DiffRun> = Vec::new();
        let mut hash_steps = 0usize;

        'outer: for &pa in &pos_a {
            for &pb in &pos_b {
                if hash_steps >= MAX_HASH_EXPAND_STEPS || total_steps >= MAX_TOTAL_EXPAND_STEPS {
                    break 'outer;
                }
                let diag = pa as isize - pb as isize;
                if let Some(intervals) = discovered.get(&diag)
                    && intervals.iter().any(|&(lo, hi)| pa >= lo && pa < hi)
                {
                    continue;
                }
                let mut lo_a = pa;
                let mut lo_b = pb;
                while lo_a > 0 && lo_b > 0 && a[lo_a - 1] == b[lo_b - 1] {
                    lo_a -= 1;
                    lo_b -= 1;
                }
                let mut hi_a = pa + 1;
                let mut hi_b = pb + 1;
                while hi_a < n && hi_b < m && a[hi_a] == b[hi_b] {
                    hi_a += 1;
                    hi_b += 1;
                }
                let run_len = hi_a - lo_a;
                hash_steps = hash_steps.saturating_add(run_len);
                total_steps = total_steps.saturating_add(run_len);
                discovered.entry(diag).or_default().push((lo_a, hi_a));
                if run_len >= MIN_RUN_LEN {
                    hash_runs.push(DiffRun {
                        lo_a,
                        lo_b,
                        len: run_len,
                    });
                }
            }
        }

        // Deduplicate shifted diagonals within a periodic block so one large block
        // cannot crowd out smaller blocks in the global chain DP.
        hash_runs.sort_unstable_by(|x, y| {
            y.len
                .cmp(&x.len)
                .then(x.lo_a.cmp(&y.lo_a))
                .then(x.lo_b.cmp(&y.lo_b))
        });
        let mut kept_for_hash: Vec<DiffRun> = Vec::new();
        for run in hash_runs {
            if kept_for_hash.len() >= MAX_RUNS_PER_HASH {
                break;
            }
            let shadowed = kept_for_hash.iter().any(|kept| {
                overlap_len(run.lo_a, run.len, kept.lo_a, kept.len) * 2 >= run.len
                    && overlap_len(run.lo_b, run.len, kept.lo_b, kept.len) * 2 >= run.len
            });
            if !shadowed {
                kept_for_hash.push(run);
            }
        }
        all_runs.extend(kept_for_hash);
    }

    if all_runs.is_empty() {
        return None;
    }

    all_runs.sort_unstable_by(|x, y| {
        y.len
            .cmp(&x.len)
            .then(x.lo_a.cmp(&y.lo_a))
            .then(x.lo_b.cmp(&y.lo_b))
    });
    let mut runs: Vec<DiffRun> = Vec::with_capacity(all_runs.len().min(MAX_CHAIN_RUNS));
    for run in all_runs {
        if runs.len() >= MAX_CHAIN_RUNS {
            break;
        }
        let shadowed = runs.iter().any(|kept| {
            overlap_len(run.lo_a, run.len, kept.lo_a, kept.len) * 4 >= run.len * 3
                && overlap_len(run.lo_b, run.len, kept.lo_b, kept.len) * 4 >= run.len * 3
        });
        if !shadowed {
            runs.push(run);
        }
    }
    if runs.is_empty() {
        return None;
    }

    // Solve exact maximum-weight non-overlapping increasing chain DP over candidate runs
    // so multi-block reorders (e.g. [A, B, C, D] -> [B, D, C, A]) select the highest-weight
    // combination of blocks rather than greedily anchoring on one slightly larger block.
    runs.sort_unstable_by(|x, y| {
        x.lo_a
            .cmp(&y.lo_a)
            .then(x.lo_b.cmp(&y.lo_b))
            .then(y.len.cmp(&x.len))
    });
    let k = runs.len();
    let run_skew = |run: DiffRun| -> u128 {
        let mid_a = (run.lo_a + run.len / 2) as u128;
        let mid_b = (run.lo_b + run.len / 2) as u128;
        (mid_a * m as u128).abs_diff(mid_b * n as u128)
    };
    let mut dp_weight: Vec<usize> = vec![0; k];
    let mut dp_skew: Vec<u128> = vec![0; k];
    let mut prev: Vec<Option<usize>> = vec![None; k];
    let mut best_end = 0usize;

    for i in 0..k {
        let skew_i = run_skew(runs[i]);
        let mut best_w = runs[i].len;
        let mut best_s = skew_i;
        let mut best_p = None;
        for j in 0..i {
            if runs[j].lo_a + runs[j].len <= runs[i].lo_a
                && runs[j].lo_b + runs[j].len <= runs[i].lo_b
            {
                let cand_w = dp_weight[j].saturating_add(runs[i].len);
                let cand_s = dp_skew[j].saturating_add(skew_i);
                if cand_w > best_w || (cand_w == best_w && cand_s < best_s) {
                    best_w = cand_w;
                    best_s = cand_s;
                    best_p = Some(j);
                }
            }
        }
        dp_weight[i] = best_w;
        dp_skew[i] = best_s;
        prev[i] = best_p;
        if best_w > dp_weight[best_end]
            || (best_w == dp_weight[best_end] && best_s < dp_skew[best_end])
        {
            best_end = i;
        }
    }

    let total_weight = dp_weight[best_end];
    if total_weight < MIN_RUN_LEN {
        return None;
    }
    let mut chain = Vec::new();
    let mut cur = Some(best_end);
    while let Some(idx) = cur {
        chain.push(runs[idx]);
        cur = prev[idx];
    }
    chain.reverse();
    Some(DiffRunChain {
        runs: chain,
        weight: total_weight,
    })
}

/// Linear-space Myers (1986) middle-snake divide point for exact LCS splitting.
fn myers_middle_snake(a: &[u64], b: &[u64]) -> Option<(usize, usize, usize, usize)> {
    const NEG_INF: isize = isize::MIN / 4;
    let n = a.len();
    let m = b.len();
    if n == 0 || m == 0 {
        return None;
    }
    let n_i = n as isize;
    let m_i = m as isize;
    let delta = n_i - m_i;
    let odd = (delta & 1) != 0;
    let max_d = (n + m).div_ceil(2);
    let offset = max_d as isize + 1;
    let size = 2 * max_d + 3;
    let mut vf = vec![NEG_INF; size];
    let mut vb = vec![NEG_INF; size];

    let mut x0_init = 0usize;
    while x0_init < n && x0_init < m && a[x0_init] == b[x0_init] {
        x0_init += 1;
    }
    vf[offset as usize] = x0_init as isize;
    if x0_init == n && x0_init == m {
        return Some((0, 0, n, m));
    }

    let mut u0_init = 0usize;
    while u0_init < n && u0_init < m && a[n - 1 - u0_init] == b[m - 1 - u0_init] {
        u0_init += 1;
    }
    vb[offset as usize] = u0_init as isize;
    if !odd && delta == 0 && vf[offset as usize] + vb[offset as usize] >= n_i {
        return Some((n - u0_init, m - u0_init, n, m));
    }

    for d in 1..=max_d {
        let d_i = d as isize;

        // Forward sweep on diagonal k = x - y.
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let from_down = if k < d_i && vf[idx + 1] >= 0 && vf[idx + 1] - k <= m_i {
                vf[idx + 1]
            } else {
                NEG_INF
            };
            let from_right = if k > -d_i && vf[idx - 1] >= 0 && vf[idx - 1] < n_i {
                vf[idx - 1] + 1
            } else {
                NEG_INF
            };
            let mut x = from_down.max(from_right);
            if x < 0 {
                vf[idx] = NEG_INF;
                k += 2;
                continue;
            }
            let mut y = x - k;
            let x_start = x;
            let y_start = y;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            vf[idx] = x;
            if odd && k >= delta - (d_i - 1) && k <= delta + (d_i - 1) {
                let c = delta - k;
                let rev_idx = (c + offset) as usize;
                if vb[rev_idx] >= 0 && x + vb[rev_idx] >= n_i {
                    let sx = x_start as usize;
                    let sy = y_start as usize;
                    let ex = x as usize;
                    let ey = y as usize;
                    if sx + sy < n + m && (ex > 0 || ey > 0) {
                        return Some((sx, sy, ex, ey));
                    }
                }
            }
            k += 2;
        }

        // Backward sweep on reverse diagonal c = u - v (u = n - x, v = m - y).
        let mut c = -d_i;
        while c <= d_i {
            let rev_idx = (c + offset) as usize;
            let from_up = if c < d_i && vb[rev_idx + 1] >= 0 && vb[rev_idx + 1] - c <= m_i {
                vb[rev_idx + 1]
            } else {
                NEG_INF
            };
            let from_left = if c > -d_i && vb[rev_idx - 1] >= 0 && vb[rev_idx - 1] < n_i {
                vb[rev_idx - 1] + 1
            } else {
                NEG_INF
            };
            let mut u = from_up.max(from_left);
            if u < 0 {
                vb[rev_idx] = NEG_INF;
                c += 2;
                continue;
            }
            let mut v = u - c;
            let u_start = u;
            let v_start = v;
            while (u as usize) < n
                && (v as usize) < m
                && a[n - 1 - u as usize] == b[m - 1 - v as usize]
            {
                u += 1;
                v += 1;
            }
            vb[rev_idx] = u;
            if !odd && c >= delta - d_i && c <= delta + d_i {
                let k_fwd = delta - c;
                let fwd_idx = (k_fwd + offset) as usize;
                if vf[fwd_idx] >= 0 && vf[fwd_idx] + u >= n_i {
                    let sx = (n_i - u) as usize;
                    let sy = (m_i - v) as usize;
                    let ex = (n_i - u_start) as usize;
                    let ey = (m_i - v_start) as usize;
                    if sx + sy < n + m && (ex > 0 || ey > 0) {
                        return Some((sx, sy, ex, ey));
                    }
                }
            }
            c += 2;
        }
    }
    None
}

enum DiffWork<'a> {
    Borrowed(&'a [u64], &'a [u64]),
    Owned(Vec<u64>, Vec<u64>),
}

impl DiffWork<'_> {
    fn slices(&self) -> (&[u64], &[u64]) {
        match self {
            Self::Borrowed(a, b) => (a, b),
            Self::Owned(a, b) => (a.as_slice(), b.as_slice()),
        }
    }
}

fn trim_common_ends<'a>(old: &'a [u64], new: &'a [u64]) -> (&'a [u64], &'a [u64]) {
    let mut start = 0usize;
    let min_len = old.len().min(new.len());
    while start < min_len && old[start] == new[start] {
        start += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > start && new_end > start && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    (&old[start..old_end], &new[start..new_end])
}

fn strip_disjoint_slices(
    a: &[u64],
    b: &[u64],
    counts_a: &std::collections::HashMap<u64, (u32, usize)>,
    counts_b: &std::collections::HashMap<u64, (u32, usize)>,
) -> Option<(Vec<u64>, Vec<u64>)> {
    let has_disjoint_a = counts_a.keys().any(|h| !counts_b.contains_key(h));
    let has_disjoint_b = counts_b.keys().any(|h| !counts_a.contains_key(h));
    if !has_disjoint_a && !has_disjoint_b {
        return None;
    }
    let shared_a = a
        .iter()
        .copied()
        .filter(|h| counts_b.contains_key(h))
        .collect();
    let shared_b = b
        .iter()
        .copied()
        .filter(|h| counts_a.contains_key(h))
        .collect();
    Some((shared_a, shared_b))
}

fn is_within_exact_myers_budget(old: &[u64], new: &[u64]) -> bool {
    let (a0, b0) = trim_common_ends(old, new);
    if a0.is_empty() || b0.is_empty() || a0.len() + b0.len() <= MAX_MIDDLE_SNAKE_SUM {
        return true;
    }
    if myers_bounded(a0, b0, MAX_MYERS_DISTANCE).is_some() {
        return true;
    }
    let mut counts_a: std::collections::HashMap<u64, (u32, usize)> =
        std::collections::HashMap::with_capacity(a0.len().min(65_536));
    for (i, &h) in a0.iter().enumerate() {
        counts_a
            .entry(h)
            .and_modify(|(c, _)| *c = c.saturating_add(1))
            .or_insert((1, i));
    }
    let mut counts_b: std::collections::HashMap<u64, (u32, usize)> =
        std::collections::HashMap::with_capacity(b0.len().min(65_536));
    for (i, &h) in b0.iter().enumerate() {
        counts_b
            .entry(h)
            .and_modify(|(c, _)| *c = c.saturating_add(1))
            .or_insert((1, i));
    }
    let Some((shared_a, shared_b)) = strip_disjoint_slices(a0, b0, &counts_a, &counts_b) else {
        return false;
    };
    let (core_a, core_b) = trim_common_ends(&shared_a, &shared_b);
    core_a.is_empty()
        || core_b.is_empty()
        || core_a.len() + core_b.len() <= MAX_MIDDLE_SNAKE_SUM
        || myers_bounded(core_a, core_b, MAX_MYERS_DISTANCE).is_some()
}

/// Compute provably globally-minimal LCS `(added, removed)` counts whenever the
/// reduced diff fits within the shared exact-Myers budget (matching `git diff --minimal`).
/// Returns `None` when the file pair exceeds that budget so both summary and patch
/// delegate to standard `git diff --no-index` with identical flags.
fn try_exact_myers_counts(old: &[u64], new: &[u64]) -> Option<(u32, u32)> {
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let (a0, b0) = trim_common_ends(old, new);
    if a0.is_empty() {
        return Some((u32::try_from(b0.len()).unwrap_or(u32::MAX), 0));
    }
    if b0.is_empty() {
        return Some((0, u32::try_from(a0.len()).unwrap_or(u32::MAX)));
    }
    if let Some((add, rem)) = myers_bounded(a0, b0, (a0.len() + b0.len()).min(MAX_MYERS_DISTANCE)) {
        return Some((
            u32::try_from(add).unwrap_or(u32::MAX),
            u32::try_from(rem).unwrap_or(u32::MAX),
        ));
    }
    let mut counts_a: std::collections::HashMap<u64, (u32, usize)> =
        std::collections::HashMap::with_capacity(a0.len().min(65_536));
    for (i, &h) in a0.iter().enumerate() {
        counts_a
            .entry(h)
            .and_modify(|(c, _)| *c = c.saturating_add(1))
            .or_insert((1, i));
    }
    let mut counts_b: std::collections::HashMap<u64, (u32, usize)> =
        std::collections::HashMap::with_capacity(b0.len().min(65_536));
    for (i, &h) in b0.iter().enumerate() {
        counts_b
            .entry(h)
            .and_modify(|(c, _)| *c = c.saturating_add(1))
            .or_insert((1, i));
    }
    let reduced_owned = strip_disjoint_slices(a0, b0, &counts_a, &counts_b);
    let (core_a, core_b) = if let Some((ref shared_a, ref shared_b)) = reduced_owned {
        total_removed = total_removed.saturating_add(a0.len().saturating_sub(shared_a.len()));
        total_added = total_added.saturating_add(b0.len().saturating_sub(shared_b.len()));
        trim_common_ends(shared_a, shared_b)
    } else {
        (a0, b0)
    };
    if core_a.is_empty() {
        total_added = total_added.saturating_add(core_b.len());
        return Some((
            u32::try_from(total_added).unwrap_or(u32::MAX),
            u32::try_from(total_removed).unwrap_or(u32::MAX),
        ));
    }
    if core_b.is_empty() {
        total_removed = total_removed.saturating_add(core_a.len());
        return Some((
            u32::try_from(total_added).unwrap_or(u32::MAX),
            u32::try_from(total_removed).unwrap_or(u32::MAX),
        ));
    }
    if let Some((add, rem)) = myers_bounded(
        core_a,
        core_b,
        (core_a.len() + core_b.len()).min(MAX_MYERS_DISTANCE),
    ) {
        total_added = total_added.saturating_add(add);
        total_removed = total_removed.saturating_add(rem);
        return Some((
            u32::try_from(total_added).unwrap_or(u32::MAX),
            u32::try_from(total_removed).unwrap_or(u32::MAX),
        ));
    }
    if core_a.len() + core_b.len() > MAX_MIDDLE_SNAKE_SUM {
        return None;
    }
    let mut stack: Vec<DiffWork<'_>> = vec![DiffWork::Borrowed(core_a, core_b)];
    while let Some(item) = stack.pop() {
        let (a_raw, b_raw) = item.slices();
        let (a, b) = trim_common_ends(a_raw, b_raw);
        let n = a.len();
        let m = b.len();
        if n == 0 {
            total_added = total_added.saturating_add(m);
            continue;
        }
        if m == 0 {
            total_removed = total_removed.saturating_add(n);
            continue;
        }
        if let Some((add, rem)) = myers_bounded(a, b, (n + m).min(MAX_MYERS_DISTANCE)) {
            total_added = total_added.saturating_add(add);
            total_removed = total_removed.saturating_add(rem);
            continue;
        }
        let (sx, sy, ex, ey) = myers_middle_snake(a, b)?;
        if ex < n || ey < m {
            stack.push(DiffWork::Owned(a[ex..].to_vec(), b[ey..].to_vec()));
        }
        if sx > 0 || sy > 0 {
            stack.push(DiffWork::Owned(a[..sx].to_vec(), b[..sy].to_vec()));
        }
    }
    Some((
        u32::try_from(total_added).unwrap_or(u32::MAX),
        u32::try_from(total_removed).unwrap_or(u32::MAX),
    ))
}

fn try_exact_pair_line_stats(
    old: &StreamedFileSummary,
    new: &StreamedFileSummary,
) -> Option<(Option<u32>, Option<u32>)> {
    if old.is_binary || new.is_binary {
        return Some((None, None));
    }
    if old.size.saturating_add(new.size) > MAX_MINIMAL_BYTES {
        return None;
    }
    let (Some(oh), Some(nh)) = (&old.line_hashes, &new.line_hashes) else {
        return None;
    };
    let (a, r) = try_exact_myers_counts(oh, nh)?;
    Some((Some(a), Some(r)))
}

fn parse_git_numstat(output: &str) -> Result<(Option<u32>, Option<u32>)> {
    if output.is_empty() {
        return Ok((Some(0), Some(0)));
    }
    let mut parts = output.split('\t');
    let added_raw = parts.next().context("missing numstat added column")?;
    let removed_raw = parts.next().context("missing numstat removed column")?;
    if added_raw == "-" || removed_raw == "-" {
        return Ok((None, None));
    }
    let added = added_raw
        .parse::<u64>()
        .context("invalid numstat added count")?;
    let removed = removed_raw
        .parse::<u64>()
        .context("invalid numstat removed count")?;
    Ok((
        Some(u32::try_from(added).unwrap_or(u32::MAX)),
        Some(u32::try_from(removed).unwrap_or(u32::MAX)),
    ))
}

async fn git_numstat_contents_and_file(
    old: &Contents,
    new_target: &Path,
) -> Result<(Option<u32>, Option<u32>)> {
    let temp = tempfile::tempdir()?;
    let before = temp.path().join("before");
    let after = temp.path().join("after");
    let old_clone = old.clone();
    let before_write = before.clone();
    tokio::task::spawn_blocking(move || old_clone.write_to(&before_write))
        .await
        .context("写入旧文件临时快照失败")??;
    let mut src = tokio::fs::File::open(new_target).await?;
    let mut dst = tokio::fs::File::create(&after).await?;
    tokio::io::copy(&mut src, &mut dst).await?;
    drop(dst);
    let (out, _) = no_index_with_mode(&before, &after, true, false).await?;
    parse_git_numstat(&out)
}

async fn git_numstat_contents_pair(
    old: &Contents,
    new: &Contents,
) -> Result<(Option<u32>, Option<u32>)> {
    let temp = tempfile::tempdir()?;
    let before = temp.path().join("before");
    let after = temp.path().join("after");
    let old_clone = old.clone();
    let new_clone = new.clone();
    let before_write = before.clone();
    let after_write = after.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        old_clone.write_to(&before_write)?;
        new_clone.write_to(&after_write)?;
        Ok(())
    })
    .await
    .context("写入文件临时快照失败")??;
    let (out, _) = no_index_with_mode(&before, &after, true, false).await?;
    parse_git_numstat(&out)
}

fn diff_counts_with_distance(old: &[u64], new: &[u64], max_myers: usize) -> (usize, usize) {
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut stack: Vec<DiffWork<'_>> = vec![DiffWork::Borrowed(old, new)];
    let mut splits = 0usize;

    while let Some(item) = stack.pop() {
        let (a_raw, b_raw) = item.slices();
        let (a, b) = trim_common_ends(a_raw, b_raw);
        let n = a.len();
        let m = b.len();
        if n == 0 {
            total_added = total_added.saturating_add(m);
            continue;
        }
        if m == 0 {
            total_removed = total_removed.saturating_add(n);
            continue;
        }
        let max_d = (n + m).min(max_myers);
        if let Some((add, rem)) = myers_bounded(a, b, max_d) {
            total_added = total_added.saturating_add(add);
            total_removed = total_removed.saturating_add(rem);
            continue;
        }

        // Large edit (> max_myers): first build frequency tables and strip lines that
        // exist only on one side. Because disjoint lines can never participate in any
        // common subsequence, stripping them preserves the exact LCS length while
        // immediately aligning repeated unchanged separators/blocks.
        let mut counts_a: std::collections::HashMap<u64, (u32, usize)> =
            std::collections::HashMap::with_capacity(n.min(65_536));
        for (i, &h) in a.iter().enumerate() {
            counts_a
                .entry(h)
                .and_modify(|(c, _)| *c = c.saturating_add(1))
                .or_insert((1, i));
        }
        let mut counts_b: std::collections::HashMap<u64, (u32, usize)> =
            std::collections::HashMap::with_capacity(m.min(65_536));
        for (i, &h) in b.iter().enumerate() {
            counts_b
                .entry(h)
                .and_modify(|(c, _)| *c = c.saturating_add(1))
                .or_insert((1, i));
        }

        if let Some((shared_a, shared_b)) = strip_disjoint_slices(a, b, &counts_a, &counts_b) {
            total_removed = total_removed.saturating_add(n.saturating_sub(shared_a.len()));
            total_added = total_added.saturating_add(m.saturating_sub(shared_b.len()));
            if !shared_a.is_empty() && !shared_b.is_empty() {
                stack.push(DiffWork::Owned(shared_a, shared_b));
            } else {
                total_removed = total_removed.saturating_add(shared_a.len());
                total_added = total_added.saturating_add(shared_b.len());
            }
            continue;
        }

        // At this point every line hash in `a` and `b` appears on both sides.
        // Prefer exact linear-space Myers middle-snake for all subproblems within budget
        // so multi-block reorders, unique dividers, and repeated separators always match
        // the globally optimal LCS (`git diff --no-index`).
        if n + m <= MAX_MIDDLE_SNAKE_SUM
            && let Some((sx, sy, ex, ey)) = myers_middle_snake(a, b)
        {
            if ex < n || ey < m {
                stack.push(DiffWork::Owned(a[ex..].to_vec(), b[ey..].to_vec()));
            }
            if sx > 0 || sy > 0 {
                stack.push(DiffWork::Owned(a[..sx].to_vec(), b[..sy].to_vec()));
            }
            continue;
        }

        // Gigantic slice (> MAX_MIDDLE_SNAKE_SUM): compare the Patience unique-line
        // backbone against the maximum-weight non-overlapping chain of contiguous
        // shared blocks so neither a small unique divider nor a single greedy block
        // can override a higher-weight multi-block alignment.
        if splits < MAX_DIFF_WORK_SPLITS {
            let anchors = patience_anchors(a, &counts_a, &counts_b);
            let patience_cov = patience_coverage(a, b, &anchors);
            let hist_chain = histogram_best_chain(a, b, &counts_a, &counts_b);
            if let Some(chain) = hist_chain
                && chain.weight > patience_cov
            {
                splits = splits.saturating_add(1);
                let mut subproblems: Vec<(Vec<u64>, Vec<u64>)> =
                    Vec::with_capacity(chain.runs.len() + 1);
                let mut cur_a = 0usize;
                let mut cur_b = 0usize;
                for run in chain.runs {
                    if run.lo_a > cur_a || run.lo_b > cur_b {
                        subproblems
                            .push((a[cur_a..run.lo_a].to_vec(), b[cur_b..run.lo_b].to_vec()));
                    }
                    cur_a = run.lo_a + run.len;
                    cur_b = run.lo_b + run.len;
                }
                if cur_a < n || cur_b < m {
                    subproblems.push((a[cur_a..].to_vec(), b[cur_b..].to_vec()));
                }
                for (sa, sb) in subproblems.into_iter().rev() {
                    stack.push(DiffWork::Owned(sa, sb));
                }
                continue;
            }

            if !anchors.is_empty() {
                splits = splits.saturating_add(1);
                let mut subproblems: Vec<(Vec<u64>, Vec<u64>)> =
                    Vec::with_capacity(anchors.len() + 1);
                let mut cur_a = 0usize;
                let mut cur_b = 0usize;
                for (ia, ib) in anchors {
                    if ia > cur_a || ib > cur_b {
                        subproblems.push((a[cur_a..ia].to_vec(), b[cur_b..ib].to_vec()));
                    }
                    cur_a = ia + 1;
                    cur_b = ib + 1;
                }
                if cur_a < n || cur_b < m {
                    subproblems.push((a[cur_a..].to_vec(), b[cur_b..].to_vec()));
                }
                for (sa, sb) in subproblems.into_iter().rev() {
                    stack.push(DiffWork::Owned(sa, sb));
                }
                continue;
            }

            // Gigantic repeated-pattern slice with no unique lines or >=16-line blocks:
            // bisect proportionally so subproblems converge geometrically into exact Myers.
            if n >= 2 && m >= 2 {
                splits = splits.saturating_add(1);
                let mid_a = n / 2;
                let mid_b = m / 2;
                stack.push(DiffWork::Owned(a[mid_a..].to_vec(), b[mid_b..].to_vec()));
                stack.push(DiffWork::Owned(a[..mid_a].to_vec(), b[..mid_b].to_vec()));
                continue;
            }
        }

        total_added = total_added.saturating_add(m);
        total_removed = total_removed.saturating_add(n);
    }

    (total_added, total_removed)
}

fn myers_diff_counts(old: &[u64], new: &[u64]) -> (u32, u32) {
    let (added, removed) = diff_counts_with_distance(old, new, MAX_MYERS_DISTANCE);
    (
        u32::try_from(added).unwrap_or(u32::MAX),
        u32::try_from(removed).unwrap_or(u32::MAX),
    )
}

fn compute_line_stats(
    old: Option<&StreamedFileSummary>,
    new: Option<&StreamedFileSummary>,
) -> (Option<u32>, Option<u32>) {
    match (old, new) {
        (None, Some(n)) => {
            if n.is_binary {
                (None, None)
            } else {
                (Some(n.line_count), Some(0))
            }
        }
        (Some(o), None) => {
            if o.is_binary {
                (None, None)
            } else {
                (Some(0), Some(o.line_count))
            }
        }
        (Some(o), Some(n)) => {
            if o.is_binary || n.is_binary {
                return (None, None);
            }
            match (&o.line_hashes, &n.line_hashes) {
                (Some(oh), Some(nh)) => {
                    let (a, r) = myers_diff_counts(oh, nh);
                    (Some(a), Some(r))
                }
                _ => (Some(n.line_count), Some(o.line_count)),
            }
        }
        (None, None) => (Some(0), Some(0)),
    }
}

fn verify_contained_regular_parent(
    root: &Path,
    canonical_root: &Path,
    relative: &str,
    checked_dirs: &mut std::collections::HashMap<PathBuf, bool>,
) -> Result<bool> {
    validate_path(relative)?;
    let rel_path = Path::new(relative);
    if let Some(parent) = rel_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let mut cur = PathBuf::new();
        for component in parent.components() {
            if !matches!(component, std::path::Component::Normal(_)) {
                bail!("路径必须位于项目目录内");
            }
            cur.push(component);
            if let Some(&ok) = checked_dirs.get(&cur) {
                if !ok {
                    return Ok(false);
                }
                continue;
            }
            let candidate = root.join(&cur);
            let meta = match candidate.symlink_metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    checked_dirs.insert(cur, false);
                    return Ok(false);
                }
                Err(err) => return Err(err.into()),
            };
            if latte_work_platform::fs::is_link(&meta) || !meta.is_dir() {
                checked_dirs.insert(cur, false);
                bail!("拒绝访问指向项目外部的路径");
            }
            let resolved = match candidate.canonicalize() {
                Ok(resolved) => resolved,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    checked_dirs.insert(cur, false);
                    return Ok(false);
                }
                Err(err) => return Err(err.into()),
            };
            if !resolved.starts_with(canonical_root) {
                checked_dirs.insert(cur, false);
                bail!("拒绝访问指向项目外部的路径");
            }
            checked_dirs.insert(cur.clone(), true);
        }
    }
    Ok(true)
}

#[derive(Clone, Serialize, Deserialize)]
struct DeltaManifestRef {
    base: Object,
    patch: Object,
}

#[derive(Serialize, Deserialize)]
struct SnapshotDelta {
    at: f64,
    root_identity: Option<Identity>,
    upserted_files: BTreeMap<String, Option<Contents>>,
    deleted_files: Vec<String>,
    upserted_modes: BTreeMap<String, u32>,
    deleted_modes: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    upserted_windows_files: BTreeMap<String, WindowsFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deleted_windows_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo_unavailable: Option<String>,
    truncated: bool,
    unavailable: Option<String>,
}

pub(crate) const WINDOWS_NON_GIT_UNDO: &str =
    "Windows 普通目录支持变更快照和差异；撤销需要同卷 NTFS Git 恢复目录";
pub(crate) const LEGACY_WINDOWS_UNDO_REASON: &str =
    "此旧版普通目录快照未完整评估 Windows 撤销条件，无法验证；请手动核对";

#[cfg(windows)]
pub(crate) async fn windows_undo_git_dir(root: &Path) -> Result<Option<std::path::PathBuf>> {
    let (git_dir, truncated) = match files::git(root, &["rev-parse", "--absolute-git-dir"]).await {
        Ok(result) => result,
        Err(error) if error.is::<files::NotGitRepository>() => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if truncated {
        bail!("Git 目录路径超出限制");
    }
    let git_dir = git_dir.strip_suffix('\n').unwrap_or(&git_dir);
    let git_dir = git_dir.strip_suffix('\r').unwrap_or(git_dir);
    Ok(Some(std::path::PathBuf::from(git_dir)))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: f64,
    #[serde(default)]
    root_identity: Option<Identity>,
    files: BTreeMap<String, Option<Contents>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta_manifest: Option<DeltaManifestRef>,
    #[serde(skip)]
    storage: Option<PathBuf>,
    #[serde(default)]
    modes: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    windows_files_v1: BTreeMap<String, WindowsFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo_unavailable: Option<String>,
    pub truncated: bool,
    pub unavailable: Option<String>,
}
impl Snapshot {
    pub async fn ensure_same_root(&self, root: &Path) -> Result<()> {
        let snapshot = self.clone();
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let loaded = snapshot.materialized()?;
            if let Some(error) = &loaded.unavailable {
                bail!("{error}");
            }
            if let Some(expected) = loaded.root_identity
                && expected != backend::identity(&root)?
            {
                bail!("项目目录已改变，无法确认本轮变更");
            }
            Ok(())
        })
        .await?
    }
    pub async fn image_chunk(
        &self,
        path: &str,
        offset: u64,
    ) -> Result<Option<continue_protocol::ImagePreviewChunk>> {
        validate_path(path)?;
        let snapshot = self.clone();
        let snapshot = tokio::task::spawn_blocking(move || snapshot.materialized()).await??;
        if let Some(error) = &snapshot.unavailable {
            bail!("{error}");
        }
        match snapshot.files.get(path) {
            Some(Some(contents)) => contents.image_chunk(offset).await.map(Some),
            Some(None) => bail!("此文件的快照内容不可用"),
            None if snapshot.truncated => bail!("快照不完整，无法确认此文件版本"),
            None => Ok(None),
        }
    }
    pub fn unavailable(message: String) -> Self {
        Self {
            at: now(),
            root_identity: None,
            files: BTreeMap::new(),
            manifest: None,
            delta_manifest: None,
            storage: None,
            modes: BTreeMap::new(),
            windows_files_v1: BTreeMap::new(),
            undo_unavailable: None,
            truncated: false,
            unavailable: Some(message),
        }
    }
    pub fn migrate_legacy(mut self, storage: &Path) -> Result<Self> {
        self.attach(storage);
        if self.manifest.is_some() || self.delta_manifest.is_some() {
            self.materialized()?;
            return Ok(self);
        }
        for contents in self.files.values_mut().flatten() {
            if let Contents::Legacy(bytes) = contents {
                *contents = Contents::Object(snapshot_storage::save_bytes(storage, bytes)?);
            }
        }
        self.persist()
    }
    pub fn referenced_objects(&self, keys: &mut std::collections::HashSet<String>) -> Result<()> {
        if let Some(manifest) = &self.manifest {
            keys.insert(manifest.key().to_owned());
        }
        if let Some(delta) = &self.delta_manifest {
            keys.insert(delta.base.key().to_owned());
            keys.insert(delta.patch.key().to_owned());
        }
        for contents in self.materialized()?.files.values().flatten() {
            if let Some(object) = contents.object() {
                keys.insert(object.key().to_owned());
            }
        }
        Ok(())
    }
    pub fn attach(&mut self, storage: &Path) {
        self.storage = Some(storage.to_owned());
        if let Some(object) = &mut self.manifest {
            object.attach(storage)
        }
        if let Some(delta) = &mut self.delta_manifest {
            delta.base.attach(storage);
            delta.patch.attach(storage);
        }
        for contents in self.files.values_mut().flatten() {
            contents.attach(storage)
        }
    }
    fn materialized(&self) -> Result<Self> {
        if let Some(delta) = &self.delta_manifest {
            let mut result: Self = delta.base.read()?;
            let patch: SnapshotDelta = delta.patch.read()?;
            for key in patch.deleted_files {
                result.files.remove(&key);
            }
            for (key, value) in patch.upserted_files {
                result.files.insert(key, value);
            }
            for key in patch.deleted_modes {
                result.modes.remove(&key);
            }
            for (key, mode) in patch.upserted_modes {
                result.modes.insert(key, mode);
            }
            for key in patch.deleted_windows_files {
                result.windows_files_v1.remove(&key);
            }
            for (key, meta) in patch.upserted_windows_files {
                result.windows_files_v1.insert(key, meta);
            }
            result.at = patch.at;
            result.root_identity = patch.root_identity;
            result.undo_unavailable = patch.undo_unavailable;
            result.truncated = patch.truncated;
            result.unavailable = patch.unavailable;
            result.manifest = None;
            result.delta_manifest = None;
            if let Some(storage) = &self.storage {
                result.attach(storage);
            }
            return Ok(result);
        }
        let Some(manifest) = &self.manifest else {
            return Ok(self.clone());
        };
        let mut result: Self = manifest.read()?;
        if let Some(storage) = &self.storage {
            result.attach(storage)
        }
        result.manifest = None;
        result.delta_manifest = None;
        Ok(result)
    }
    fn persist(mut self) -> Result<Self> {
        if self.manifest.is_some() || self.delta_manifest.is_some() {
            return Ok(self);
        }
        if let Some(storage) = &self.storage {
            let object = snapshot_storage::save_json(storage, &self)?;
            self.files.clear();
            self.modes.clear();
            self.windows_files_v1.clear();
            self.manifest = Some(object);
            // Older daemons ignore the new object reference. Leave an explicit
            // unavailable marker and no root identity so they cannot infer an
            // empty baseline or admit an undo after a binary downgrade.
            self.unavailable = Some("快照使用独立存储，请使用新版 Server 读取。".into());
            self.root_identity = None;
        }
        Ok(self)
    }
    fn persist_with_base(mut self, base: Option<&Self>) -> Result<Self> {
        if self.manifest.is_some() || self.delta_manifest.is_some() {
            return Ok(self);
        }
        if let Some(storage) = &self.storage
            && let Some(base_snap) = base
            && let Some(base_obj) = &base_snap.manifest
            && let Ok(base_loaded) = base_snap.materialized()
            && base_loaded.unavailable.is_none()
            && base_loaded.root_identity == self.root_identity
        {
            let mut upserted_files = BTreeMap::new();
            let mut deleted_files = Vec::new();
            for (path, cur_val) in &self.files {
                if base_loaded.files.get(path) != Some(cur_val) {
                    upserted_files.insert(path.clone(), cur_val.clone());
                }
            }
            for path in base_loaded.files.keys() {
                if !self.files.contains_key(path) {
                    deleted_files.push(path.clone());
                }
            }
            let mut upserted_modes = BTreeMap::new();
            let mut deleted_modes = Vec::new();
            for (path, &mode) in &self.modes {
                if base_loaded.modes.get(path) != Some(&mode) {
                    upserted_modes.insert(path.clone(), mode);
                }
            }
            for path in base_loaded.modes.keys() {
                if !self.modes.contains_key(path) {
                    deleted_modes.push(path.clone());
                }
            }
            let mut upserted_windows_files = BTreeMap::new();
            let mut deleted_windows_files = Vec::new();
            for (path, meta) in &self.windows_files_v1 {
                if base_loaded.windows_files_v1.get(path) != Some(meta) {
                    upserted_windows_files.insert(path.clone(), meta.clone());
                }
            }
            for path in base_loaded.windows_files_v1.keys() {
                if !self.windows_files_v1.contains_key(path) {
                    deleted_windows_files.push(path.clone());
                }
            }
            // Only emit a DeltaManifest when it touches fewer entries than a full tree.
            if upserted_files.len().saturating_add(deleted_files.len()) * 2
                <= base_loaded.files.len()
            {
                let delta = SnapshotDelta {
                    at: self.at,
                    root_identity: self.root_identity.clone(),
                    upserted_files,
                    deleted_files,
                    upserted_modes,
                    deleted_modes,
                    upserted_windows_files,
                    deleted_windows_files,
                    undo_unavailable: self.undo_unavailable.clone(),
                    truncated: self.truncated,
                    unavailable: self.unavailable.clone(),
                };
                let patch = snapshot_storage::save_json(storage, &delta)?;
                let mut base_ref = base_obj.clone();
                base_ref.attach(storage);
                self.files.clear();
                self.modes.clear();
                self.windows_files_v1.clear();
                self.delta_manifest = Some(DeltaManifestRef {
                    base: base_ref,
                    patch,
                });
                self.unavailable = Some("快照使用独立存储，请使用新版 Server 读取。".into());
                self.root_identity = None;
                return Ok(self);
            }
        }
        self.persist()
    }
    #[cfg(test)]
    pub async fn capture_stored(
        root: &Path,
        storage: &Path,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<Self> {
        Self::capture_core(root, Some(storage), true, None, exclusions, None).await
    }
    #[cfg(test)]
    pub async fn capture_stored_with_base(
        root: &Path,
        storage: &Path,
        base: Option<&Self>,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<Self> {
        Self::capture_core(root, Some(storage), true, base, exclusions, None).await
    }
    pub async fn capture_stored_with_base_cancelable(
        root: &Path,
        storage: &Path,
        base: Option<&Self>,
        exclusions: &ManagedRecoveryExclusions,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self> {
        Self::capture_core(root, Some(storage), true, base, exclusions, cancel).await
    }
    pub async fn capture_ephemeral_stored(
        root: &Path,
        storage: &Path,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<Self> {
        Self::capture_core(root, Some(storage), false, None, exclusions, None).await
    }
    #[cfg(test)]
    pub async fn capture(root: &Path) -> Result<Self> {
        Self::capture_core(
            root,
            None,
            false,
            None,
            &ManagedRecoveryExclusions::empty(),
            None,
        )
        .await
    }
    #[cfg(all(test, windows))]
    pub async fn capture_excluding(
        root: &Path,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<Self> {
        Self::capture_core(root, None, false, None, exclusions, None).await
    }
    async fn capture_core(
        root: &Path,
        storage: Option<&Path>,
        persist_manifest: bool,
        base_for_delta: Option<&Self>,
        exclusions: &ManagedRecoveryExclusions,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self> {
        enum CapturedEntry {
            Missing,
            Truncated,
            File {
                mode: Option<u32>,
                bytes: Contents,
                inserted: bool,
                cache_hit: bool,
                #[cfg(windows)]
                windows: Option<WindowsFile>,
                #[cfg(windows)]
                undo_unavailable: Option<String>,
            },
        }
        let policy = crate::timeouts::current();
        let capture_started = std::time::Instant::now();
        let total_cap = policy.snapshot_max;
        let captured: Result<(Self, usize, usize, usize)> = async {
            // Git keeps its tracked/ignored-file semantics. Ordinary directories
            // use a symlink-free inventory. Both retain every readable file.
            let excluded = storage.and_then(Path::parent);
            let canonical_root = root.canonicalize()?;
            anyhow::ensure!(
                !excluded.is_some_and(|state| canonical_root.starts_with(state)),
                "项目目录位于 Server 状态目录内，无法安全采集文件快照"
            );
            let (raw_paths, inventory_truncated) = inventory_cancelable(
                root,
                excluded,
                exclusions,
                policy.snapshot_inventory.min(total_cap),
                external_cancel.as_ref(),
            )
            .await?;
            let mut seen = std::collections::HashSet::with_capacity(raw_paths.len());
            let unique_paths: Vec<String> = raw_paths
                .into_iter()
                .filter(|p| seen.insert(p.clone()))
                .collect();
            let scanned_files = unique_paths.len();
            let mut snapshot = Self {
                at: now(),
                root_identity: Some(backend::identity(root)?),
                files: BTreeMap::new(),
                manifest: None,
                delta_manifest: None,
                storage: storage.map(Path::to_owned),
                modes: BTreeMap::new(),
                windows_files_v1: BTreeMap::new(),
                undo_unavailable: None,
                truncated: inventory_truncated,
                unavailable: None,
            };

            let remaining_cap = total_cap.saturating_sub(capture_started.elapsed());
            if remaining_cap.is_zero() {
                bail!("读取任务变更基线超时");
            }
            let root_owned = root.to_owned();
            let canonical_owned = canonical_root.clone();
            #[cfg(unix)]
            let storage_owned = storage.map(Path::to_owned);
            #[cfg(windows)]
            let directory = storage
                .map(latte_work_platform::fs::PrivateDir::prepare)
                .transpose()?
                .map(Arc::new);
            let paths_arc = Arc::new(unique_paths);
            let worker_paths = Arc::clone(&paths_arc);

            let entries = run_parallel_scan(
                scanned_files,
                ParallelScanConfig {
                    workers: policy.snapshot_workers,
                    stall_timeout: policy.snapshot_stall,
                    total_cap: remaining_cap,
                    external_cancel: external_cancel.clone(),
                    label: "capture_core",
                    timeout_message: "读取任务变更基线超时",
                    stall_message: "读取任务变更基线停滞超时",
                },
                move |idx, checked_dirs, cancel, on_progress| {
                    let path = worker_paths[idx].as_str();
                    validate_path(path)?;
                    let target = root_owned.join(path);
                    let metadata = match target.symlink_metadata() {
                        Ok(metadata) => metadata,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            return Ok(CapturedEntry::Missing);
                        }
                        Err(error) => return Err(error.into()),
                    };
                    if latte_work_platform::fs::is_link(&metadata) {
                        return Ok(CapturedEntry::Truncated);
                    }
                    if !verify_contained_regular_parent(
                        &root_owned,
                        &canonical_owned,
                        path,
                        checked_dirs,
                    )? {
                        return Ok(CapturedEntry::Missing);
                    }
                    if !metadata.is_file() {
                        return Ok(CapturedEntry::Truncated);
                    }
                    #[cfg(unix)]
                    {
                        // Authoritative Undo baselines always verify actual content bytes
                        // (never trusting mtime/size alone against same-size in-place edits).
                        let file = match open_regular_nofollow(&target) {
                            Ok(f) => f,
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                return Ok(CapturedEntry::Missing);
                            }
                            Err(err) if is_symlink_open_error(&err) => {
                                return Ok(CapturedEntry::Truncated);
                            }
                            Err(err) => return Err(err.into()),
                        };
                        let fmeta = file.metadata()?;
                        if !fmeta.is_file() {
                            return Ok(CapturedEntry::Truncated);
                        }
                        let (bytes, inserted, cache_hit) = if let Some(storage_dir) = &storage_owned
                        {
                            let (object, inserted) =
                                snapshot_storage::save_std_file_batched_cancelable(
                                    storage_dir,
                                    file,
                                    cancel,
                                    &on_progress,
                                )?;
                            (Contents::Object(object), inserted, !inserted)
                        } else {
                            let raw = read_std_file_cancelable(file, cancel, on_progress)?;
                            (Contents::Legacy(raw), false, false)
                        };
                        Ok(CapturedEntry::File {
                            mode: Some(fmeta.mode()),
                            bytes,
                            inserted,
                            cache_hit,
                        })
                    }
                    #[cfg(windows)]
                    {
                        if cancel.load(Ordering::Acquire) {
                            return Err(SnapshotCancelled.into());
                        }
                        let Some(captured) = if_present(backend::capture_file(
                            &root_owned,
                            path,
                            directory.as_deref(),
                        ))?
                        else {
                            return Ok(CapturedEntry::Missing);
                        };
                        on_progress();
                        Ok(CapturedEntry::File {
                            mode: captured.mode,
                            bytes: captured.bytes,
                            inserted: false,
                            cache_hit: false,
                            windows: captured.windows,
                            undo_unavailable: captured.undo_unavailable,
                        })
                    }
                },
            )
            .await?;

            let mut cache_hits = 0usize;
            let mut new_objects = 0usize;
            let mut any_dir_sync_needed = false;
            for (path, entry) in paths_arc.iter().zip(entries) {
                match entry {
                    CapturedEntry::Missing => {
                        snapshot.files.insert(path.clone(), None);
                    }
                    CapturedEntry::Truncated => {
                        snapshot.truncated = true;
                    }
                    CapturedEntry::File {
                        mode,
                        bytes,
                        inserted,
                        cache_hit,
                        #[cfg(windows)]
                        windows,
                        #[cfg(windows)]
                        undo_unavailable,
                    } => {
                        if inserted {
                            new_objects += 1;
                            any_dir_sync_needed = true;
                        }
                        if cache_hit {
                            cache_hits += 1;
                        }
                        if let Some(mode) = mode {
                            snapshot.modes.insert(path.clone(), mode);
                        }
                        #[cfg(windows)]
                        {
                            if let Some(reason) = undo_unavailable {
                                snapshot.undo_unavailable.get_or_insert(reason);
                            }
                            if let Some(metadata) = windows {
                                snapshot.windows_files_v1.insert(path.clone(), metadata);
                            }
                        }
                        snapshot.files.insert(path.clone(), Some(bytes));
                    }
                }
            }

            if external_cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Acquire))
            {
                return Err(SnapshotCancelled.into());
            }
            if snapshot.root_identity != Some(backend::identity(root)?) {
                bail!("项目目录在采集时已改变，请核对工作区");
            }
            let finalize_budget = total_cap
                .saturating_sub(capture_started.elapsed())
                .max(Duration::from_secs(2));
            let persisted = tokio::time::timeout(finalize_budget, async {
                if let Some(storage_dir) = storage
                    && any_dir_sync_needed
                {
                    let dir_owned = storage_dir.to_owned();
                    tokio::task::spawn_blocking(move || snapshot_storage::sync_dir(&dir_owned))
                        .await
                        .context("同步快照目录失败")??;
                }
                let out = if persist_manifest {
                    let base_clone = base_for_delta.cloned();
                    tokio::task::spawn_blocking(move || {
                        snapshot.persist_with_base(base_clone.as_ref())
                    })
                    .await
                    .context("保存快照对象失败")??
                } else {
                    snapshot
                };
                Ok::<_, anyhow::Error>(out)
            })
            .await
            .map_err(|_| anyhow::anyhow!("读取任务变更基线超时"))??;
            Ok((persisted, scanned_files, cache_hits, new_objects))
        }
        .await;
        let elapsed_ms = capture_started.elapsed().as_millis() as u64;
        match captured {
            Ok((snapshot, scanned_files, cache_hits, new_objects)) => {
                if elapsed_ms >= 1_000 {
                    tracing::warn!(
                        target: "continue_server::snapshot",
                        duration_ms = elapsed_ms,
                        scanned_files = scanned_files,
                        cache_hits = cache_hits,
                        new_objects = new_objects,
                        workers = policy.snapshot_workers,
                        stored = storage.is_some(),
                        "slow workspace snapshot capture"
                    );
                }
                Ok(snapshot)
            }
            Err(err) => {
                if !err.is::<SnapshotCancelled>() {
                    tracing::error!(
                        target: "continue_server::snapshot",
                        duration_ms = elapsed_ms,
                        workers = policy.snapshot_workers,
                        stall_ms = policy.snapshot_stall.as_millis() as u64,
                        max_ms = total_cap.as_millis() as u64,
                        stored = storage.is_some(),
                        "workspace snapshot capture failed: {err:#}"
                    );
                }
                Err(err)
            }
        }
    }
    pub async fn summary(
        &self,
        root: &Path,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<ChangeSummary> {
        enum ScannedLive {
            NotInCurrent,
            PresentMissing,
            Truncated,
            File(StreamedFileSummary),
        }
        if self.manifest.is_none() && self.delta_manifest.is_none() && self.unavailable.is_some() {
            return Ok(self.empty_summary());
        }
        let baseline_clone = self.clone();
        let before = tokio::task::spawn_blocking(move || baseline_clone.materialized())
            .await
            .context("读取快照基线失败")??;
        if before.unavailable.is_some() {
            return Ok(before.empty_summary());
        }
        let excluded = self.storage.as_deref().and_then(Path::parent);
        let canonical_root = root.canonicalize()?;
        anyhow::ensure!(
            !excluded.is_some_and(|state| canonical_root.starts_with(state)),
            "项目目录位于 Server 状态目录内，无法安全采集文件快照"
        );
        if before.root_identity.is_some() && before.root_identity != Some(backend::identity(root)?)
        {
            bail!("项目目录已改变，无法确认本轮变更");
        }
        let policy = crate::timeouts::current();
        let summary_started = std::time::Instant::now();
        let sync_cap = policy.snapshot_sync_max;
        let outcome: Result<ChangeSummary> = async {
            let (current_list, mut current_truncated) = inventory_cancelable(
                root,
                excluded,
                exclusions,
                policy.snapshot_inventory.min(sync_cap),
                None,
            )
            .await?;
            let current_set: std::collections::BTreeSet<String> =
                current_list.into_iter().collect();
            let mut all_paths: Vec<String> = before
                .files
                .keys()
                .chain(current_set.iter())
                .cloned()
                .collect();
            all_paths.sort();
            all_paths.dedup();

            // Pass 1: bounded parallel hash/size/line scan over live workspace files.
            let remaining_cap = sync_cap.saturating_sub(summary_started.elapsed());
            if remaining_cap.is_zero() {
                bail!("读取任务变更摘要超时");
            }
            let current_flags: Vec<bool> =
                all_paths.iter().map(|p| current_set.contains(p)).collect();
            let paths_arc = Arc::new(all_paths);
            let flags_arc = Arc::new(current_flags);
            let root_owned = root.to_owned();
            let canonical_owned = canonical_root.clone();
            let w_paths = Arc::clone(&paths_arc);
            let w_flags = Arc::clone(&flags_arc);
            let scanned = run_parallel_scan(
                paths_arc.len(),
                ParallelScanConfig {
                    workers: policy.snapshot_workers,
                    stall_timeout: policy.snapshot_stall,
                    total_cap: remaining_cap,
                    external_cancel: None,
                    label: "summary_pass1",
                    timeout_message: "读取任务变更摘要超时",
                    stall_message: "读取任务变更摘要停滞超时",
                },
                move |idx, checked_dirs, cancel, on_progress| {
                    if !w_flags[idx] {
                        return Ok(ScannedLive::NotInCurrent);
                    }
                    let path = w_paths[idx].as_str();
                    let target = root_owned.join(path);
                    match target.symlink_metadata() {
                        Ok(meta) => {
                            if latte_work_platform::fs::is_link(&meta) || !meta.is_file() {
                                return Ok(ScannedLive::Truncated);
                            }
                            if verify_contained_regular_parent(
                                &root_owned,
                                &canonical_owned,
                                path,
                                checked_dirs,
                            )? {
                                match open_regular_nofollow(&target) {
                                    Ok(file) => {
                                        if !file.metadata()?.is_file() {
                                            return Ok(ScannedLive::Truncated);
                                        }
                                        let sum =
                                            stream_std_file_summary(file, cancel, on_progress)?;
                                        Ok(ScannedLive::File(sum))
                                    }
                                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                        Ok(ScannedLive::PresentMissing)
                                    }
                                    Err(err) if is_symlink_open_error(&err) => {
                                        Ok(ScannedLive::Truncated)
                                    }
                                    Err(err) => Err(err.into()),
                                }
                            } else {
                                Ok(ScannedLive::PresentMissing)
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            Ok(ScannedLive::PresentMissing)
                        }
                        Err(err) => Err(err.into()),
                    }
                },
            )
            .await?;

            let pass2_remaining = sync_cap
                .saturating_sub(summary_started.elapsed())
                .max(Duration::from_secs(2));
            tokio::time::timeout(pass2_remaining, async {
                let mut result = before.empty_summary();
                let mut rev_digests: Vec<String> = Vec::new();

                for (path, scan) in paths_arc.iter().zip(scanned) {
                    let path = path.clone();
                    let old = before.files.get(&path).and_then(Option::as_ref);
                    let (live_summary, present_in_current) = match scan {
                        ScannedLive::NotInCurrent => (None, false),
                        ScannedLive::PresentMissing => (None, true),
                        ScannedLive::Truncated => {
                            current_truncated = true;
                            continue;
                        }
                        ScannedLive::File(sum) => (Some(sum), true),
                    };

                    match (old, live_summary.as_ref()) {
                        (None, None) => continue,
                        (Some(old_contents), Some(new_sum))
                            if old_contents.len() as u64 == new_sum.size
                                && old_contents.digest() == new_sum.sha256 =>
                        {
                            continue;
                        }
                        (Some(_), None) if !present_in_current && current_truncated => {
                            result.truncated = true;
                            continue;
                        }
                        (None, Some(_))
                            if !before.files.contains_key(&path) && before.truncated =>
                        {
                            result.truncated = true;
                            continue;
                        }
                        (Some(old_contents), Some(new_sum)) => {
                            let (added, removed, old_sha) = if new_sum.is_binary {
                                (None, None, old_contents.digest())
                            } else {
                                let old_clone = old_contents.clone();
                                let old_sum = tokio::task::spawn_blocking(move || {
                                    stream_contents_summary(&old_clone, true)
                                })
                                .await??;
                                if old_sum.is_binary {
                                    (None, None, old_sum.sha256)
                                } else {
                                    let target = root.join(&path);
                                    let new_with_lines = if let Some(file) = if_present(
                                        tokio::fs::File::open(&target).await.map_err(Into::into),
                                    )? {
                                        stream_disk_file_summary(file, true).await?
                                    } else {
                                        stream_disk_file_summary(
                                            tokio::fs::File::open(&target).await?,
                                            true,
                                        )
                                        .await?
                                    };
                                    let (a, r) = if let Some(exact) =
                                        try_exact_pair_line_stats(&old_sum, &new_with_lines)
                                    {
                                        exact
                                    } else {
                                        match git_numstat_contents_and_file(old_contents, &target)
                                            .await
                                        {
                                            Ok(stats) => stats,
                                            Err(_) => compute_line_stats(
                                                Some(&old_sum),
                                                Some(&new_with_lines),
                                            ),
                                        }
                                    };
                                    (a, r, old_sum.sha256)
                                }
                            };
                            match (added, removed) {
                                (Some(a), Some(r)) => {
                                    result.added = result.added.saturating_add(a);
                                    result.removed = result.removed.saturating_add(r);
                                }
                                _ => result.binary_files = result.binary_files.saturating_add(1),
                            }
                            rev_digests.push(format!("{}:{}", old_sha, new_sum.sha256));
                            result.entries.push(TaskChange {
                                path,
                                status: "M".into(),
                                added,
                                removed,
                                // Live workspace entries compare against mutable disk state and
                                // must never advertise an immutable diff cache key.
                                diff_key: None,
                            });
                        }
                        (None, Some(new_sum)) => {
                            let (added, removed) = compute_line_stats(None, Some(new_sum));
                            match (added, removed) {
                                (Some(a), Some(r)) => {
                                    result.added = result.added.saturating_add(a);
                                    result.removed = result.removed.saturating_add(r);
                                }
                                _ => result.binary_files = result.binary_files.saturating_add(1),
                            }
                            rev_digests.push(format!(":{}", new_sum.sha256));
                            result.entries.push(TaskChange {
                                path,
                                status: "A".into(),
                                added,
                                removed,
                                diff_key: None,
                            });
                        }
                        (Some(old_contents), None) => {
                            let old_clone = old_contents.clone();
                            let old_sum = tokio::task::spawn_blocking(move || {
                                stream_contents_summary(&old_clone, false)
                            })
                            .await??;
                            let (added, removed) = compute_line_stats(Some(&old_sum), None);
                            match (added, removed) {
                                (Some(a), Some(r)) => {
                                    result.added = result.added.saturating_add(a);
                                    result.removed = result.removed.saturating_add(r);
                                }
                                _ => result.binary_files = result.binary_files.saturating_add(1),
                            }
                            rev_digests.push(format!("{}:", old_sum.sha256));
                            result.entries.push(TaskChange {
                                path,
                                status: "D".into(),
                                added,
                                removed,
                                diff_key: None,
                            });
                        }
                    }
                }
                if before.root_identity.is_some()
                    && before.root_identity != Some(backend::identity(root)?)
                {
                    bail!("项目目录在采集时已改变，请核对工作区");
                }
                result.truncated |= current_truncated;
                result.rev = Some(compute_summary_rev_with_digests(&result, &rev_digests));
                Ok::<_, anyhow::Error>(result)
            })
            .await
            .map_err(|_| anyhow::anyhow!("读取任务变更摘要超时"))?
        }
        .await;
        match outcome {
            Ok(summary) => {
                let elapsed_ms = summary_started.elapsed().as_millis() as u64;
                if elapsed_ms >= 1_000 {
                    tracing::warn!(
                        target: "continue_server::snapshot",
                        duration_ms = elapsed_ms,
                        changed_files = summary.entries.len(),
                        workers = policy.snapshot_workers,
                        "slow read-only streaming change summary"
                    );
                }
                Ok(summary)
            }
            Err(err) => Err(err),
        }
    }
    async fn compare_loaded(&self, current: &Self) -> Result<ChangeSummary> {
        if self.root_identity.is_some()
            && current.root_identity.is_some()
            && self.root_identity != current.root_identity
        {
            bail!("项目目录已改变，无法确认本轮变更");
        }
        let mut result = self.empty_summary();
        result.truncated |= current.truncated;
        if self.unavailable.is_some() || current.unavailable.is_some() {
            result.unavailable = self
                .unavailable
                .clone()
                .or_else(|| current.unavailable.clone());
            return Ok(result);
        }
        let mut paths: Vec<_> = self
            .files
            .keys()
            .chain(current.files.keys())
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        for path in paths {
            let old = self.files.get(&path).and_then(Option::as_ref);
            let new = current.files.get(&path).and_then(Option::as_ref);
            if old == new {
                continue;
            }
            // Missing from a bounded snapshot is unknown, never a fabricated deletion.
            if (old.is_some() && !current.files.contains_key(&path) && current.truncated)
                || (new.is_some() && !self.files.contains_key(&path) && self.truncated)
            {
                result.truncated = true;
                continue;
            }
            let both_present = old.is_some() && new.is_some();
            let old_sum = old
                .map(|c| stream_contents_summary(c, both_present))
                .transpose()?;
            let new_sum = new
                .map(|c| stream_contents_summary(c, both_present))
                .transpose()?;
            let (added, removed) = match (old, new, old_sum.as_ref(), new_sum.as_ref()) {
                (Some(old_c), Some(new_c), Some(os), Some(ns)) => {
                    if let Some(exact) = try_exact_pair_line_stats(os, ns) {
                        exact
                    } else {
                        match git_numstat_contents_pair(old_c, new_c).await {
                            Ok(stats) => stats,
                            Err(_) => compute_line_stats(Some(os), Some(ns)),
                        }
                    }
                }
                _ => compute_line_stats(old_sum.as_ref(), new_sum.as_ref()),
            };
            match (added, removed) {
                (Some(a), Some(r)) => {
                    result.added = result.added.saturating_add(a);
                    result.removed = result.removed.saturating_add(r);
                }
                _ => result.binary_files = result.binary_files.saturating_add(1),
            }
            let diff_key = Some(format!(
                "frozen:{}:{}:{}",
                path,
                old_sum.as_ref().map(|s| s.sha256.as_str()).unwrap_or(""),
                new_sum.as_ref().map(|s| s.sha256.as_str()).unwrap_or("")
            ));
            result.entries.push(TaskChange {
                path,
                status: if old.is_none() {
                    "A"
                } else if new.is_none() {
                    "D"
                } else {
                    "M"
                }
                .into(),
                added,
                removed,
                diff_key,
            });
        }
        result.rev = Some(compute_summary_rev(&result));
        Ok(result)
    }
    fn empty_summary(&self) -> ChangeSummary {
        ChangeSummary {
            total_files: None,
            next_offset: None,
            offset: None,
            entries: vec![],
            added: 0,
            removed: 0,
            binary_files: 0,
            truncated: self.truncated,
            baseline_at: Some(self.at),
            unavailable: self.unavailable.clone(),
            rev: None,
            unchanged: None,
        }
    }
    pub async fn patch(
        &self,
        root: &Path,
        path: &str,
        exclusions: &ManagedRecoveryExclusions,
    ) -> Result<(String, bool)> {
        validate_path(path)?;
        let baseline_clone = self.clone();
        let before = tokio::task::spawn_blocking(move || baseline_clone.materialized())
            .await
            .context("读取快照基线失败")??;
        if let Some(error) = &before.unavailable {
            bail!("{error}");
        }
        let excluded = self.storage.as_deref().and_then(Path::parent);
        let canonical_root = root.canonicalize()?;
        anyhow::ensure!(
            !excluded.is_some_and(|state| canonical_root.starts_with(state)),
            "项目目录位于 Server 状态目录内，无法安全采集文件快照"
        );
        let root_identity = backend::identity(root)?;
        if before.root_identity.is_some() && before.root_identity != Some(root_identity.clone()) {
            bail!("项目目录已改变，无法确认本轮变更");
        }
        let mut single_current = Self {
            at: now(),
            root_identity: Some(root_identity),
            files: BTreeMap::new(),
            manifest: None,
            delta_manifest: None,
            storage: None,
            modes: BTreeMap::new(),
            windows_files_v1: BTreeMap::new(),
            undo_unavailable: None,
            truncated: false,
            unavailable: None,
        };
        // Enforce the exact snapshot inclusion rules (.gitignore, excluded dirs,
        // nested subprojects, and state-dir exclusions) before reading live bytes.
        let eligible =
            path_eligible_in_snapshot(root, &canonical_root, path, excluded, exclusions).await?;
        if eligible {
            let target = root.join(path);
            let mut checked_dirs = std::collections::HashMap::new();
            match target.symlink_metadata() {
                Ok(meta)
                    if !latte_work_platform::fs::is_link(&meta)
                        && meta.is_file()
                        && verify_contained_regular_parent(
                            root,
                            &canonical_root,
                            path,
                            &mut checked_dirs,
                        )? =>
                {
                    if let Some(file) =
                        if_present(tokio::fs::File::open(&target).await.map_err(Into::into))?
                    {
                        let live_bytes = Contents::Legacy(read_chunks(file).await?);
                        single_current
                            .files
                            .insert(path.to_owned(), Some(live_bytes));
                        #[cfg(unix)]
                        single_current.modes.insert(path.to_owned(), meta.mode());
                    } else {
                        single_current.files.insert(path.to_owned(), None);
                    }
                }
                Ok(_) => {
                    single_current.truncated = true;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    single_current.files.insert(path.to_owned(), None);
                }
                Err(err) => return Err(err.into()),
            }
        }
        before.patch_between(&single_current, path).await
    }
    pub async fn patch_between(&self, current: &Self, path: &str) -> Result<(String, bool)> {
        let before = self.clone();
        let after = current.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(async move {
                before
                    .materialized()?
                    .patch_loaded(&after.materialized()?, &path)
                    .await
            })
        })
        .await
        .context("读取快照差异失败")?
    }
    async fn patch_loaded(&self, current: &Self, path: &str) -> Result<(String, bool)> {
        validate_path(path)?;
        if self.root_identity.is_some()
            && current.root_identity.is_some()
            && self.root_identity != current.root_identity
        {
            bail!("项目目录已改变，无法确认本轮变更");
        }
        if let Some(error) = self.unavailable.as_ref().or(current.unavailable.as_ref()) {
            bail!("{error}");
        }
        let old = self.files.get(path).and_then(Option::as_ref);
        let new = current.files.get(path).and_then(Option::as_ref);
        if old == new
            || (old.is_some() && !current.files.contains_key(path) && current.truncated)
            || (new.is_some() && !self.files.contains_key(path) && self.truncated)
        {
            bail!("文件不属于本轮已记录的变更");
        }
        let temp = tempfile::tempdir()?;
        let before = temp.path().join("before");
        let after = temp.path().join("after");
        if let Some(bytes) = old {
            bytes.write_to(&before)?;
        }
        if let Some(bytes) = new {
            bytes.write_to(&after)?;
        }
        let old_path = if old.is_some() {
            before.as_path()
        } else {
            Path::new("/dev/null")
        };
        let new_path = if new.is_some() {
            after.as_path()
        } else {
            Path::new("/dev/null")
        };
        let (patch, truncated) = no_index(old_path, new_path, false).await?;
        Ok((
            patch_labels(&patch, path, old.is_some(), new.is_some()),
            truncated,
        ))
    }
}
fn patch_labels(patch: &str, path: &str, old: bool, new: bool) -> String {
    fn label(prefix: &str, path: &str) -> String {
        let value = format!("{prefix}/{path}");
        if value
            .bytes()
            .any(|b| !b.is_ascii_graphic() || matches!(b, b'"' | b'\\'))
        {
            crate::git_review::quote_path(&value)
        } else {
            value
        }
    }
    let a = label("a", path);
    let b = label("b", path);
    let old_label = if old { a.as_str() } else { "/dev/null" };
    let new_label = if new { b.as_str() } else { "/dev/null" };
    let mut in_hunk = false;
    patch
        .split_inclusive('\n')
        .map(|line| {
            if line.starts_with("@@") {
                in_hunk = true;
            }
            if !in_hunk {
                if line.starts_with("diff --git ") {
                    return format!("diff --git {a} {b}\n");
                }
                if line.starts_with("--- ") {
                    return format!("--- {old_label}\n");
                }
                if line.starts_with("+++ ") {
                    return format!("+++ {new_label}\n");
                }
                if line.starts_with("Binary files ") {
                    return format!("Binary files {old_label} and {new_label} differ\n");
                }
            }
            line.to_owned()
        })
        .collect()
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    latte_work_platform::paths::relative(Path::new(path))?;
    if path.is_empty()
        || Path::new(path).is_absolute()
        || Path::new(path)
            .components()
            .any(|p| !matches!(p, std::path::Component::Normal(_)))
    {
        bail!("路径必须位于项目目录内");
    }
    Ok(())
}
/// Retain only changed bytes after completion; historical previews never read live files.
#[derive(Clone, Serialize, Deserialize)]
pub struct FrozenTurn {
    #[serde(default)]
    undo_assessed_v1: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    full_summary: Option<SummaryData>,
    pub changes: continue_protocol::TurnChanges,
    before: Snapshot,
    after: Snapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_undo_recovery_v1: Option<UndoRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_undo_recovery_v2: Option<ManagedUndoRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_undo_recovery_v3: Option<Object>,
}
#[derive(Serialize, Deserialize)]
struct RecoveryIntents {
    windows_undo_recovery_v1: Option<UndoRecovery>,
    windows_undo_recovery_v2: Option<ManagedUndoRecovery>,
}
#[derive(Clone, Serialize, Deserialize)]
struct UndoRecovery {
    attempt_id: String,
    project_root: std::path::PathBuf,
    project_identity: WindowsIdentity,
    git_dir: std::path::PathBuf,
    git_identity: WindowsIdentity,
    recovery_dir: std::path::PathBuf,
    recovery_identity: WindowsIdentity,
    entries: Vec<UndoRecoveryEntry>,
}
#[derive(Clone, Serialize, Deserialize)]
struct ManagedUndoRecovery {
    kind: String,
    version: u32,
    attempt_id: String,
    store: crate::managed_recovery::Registration,
    recovery_dir: std::path::PathBuf,
    recovery_identity: WindowsIdentity,
    entries: Vec<UndoRecoveryEntry>,
}
#[derive(Clone, Serialize, Deserialize)]
struct UndoRecoveryEntry {
    path: String,
    source_identity: Option<WindowsIdentity>,
    recovery_name: Option<String>,
    operation: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum SummaryData {
    Object(Object),
    Inline(Box<ChangeSummary>),
}
impl SummaryData {
    fn read(&self) -> Result<ChangeSummary> {
        match self {
            Self::Object(o) => o.read(),
            Self::Inline(s) => Ok((**s).clone()),
        }
    }
}
fn compute_summary_rev(summary: &ChangeSummary) -> String {
    compute_summary_rev_with_digests(summary, &[])
}

fn compute_summary_rev_with_digests(summary: &ChangeSummary, digests: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(summary.added.to_le_bytes());
    hasher.update(summary.removed.to_le_bytes());
    hasher.update(summary.binary_files.to_le_bytes());
    hasher.update([u8::from(summary.truncated)]);
    if let Some(unavail) = &summary.unavailable {
        hasher.update(unavail.as_bytes());
    }
    for (idx, entry) in summary.entries.iter().enumerate() {
        hasher.update(entry.path.as_bytes());
        hasher.update([0]);
        hasher.update(entry.status.as_bytes());
        hasher.update([0]);
        if let Some(dk) = &entry.diff_key {
            hasher.update(dk.as_bytes());
        } else if let Some(digest) = digests.get(idx) {
            hasher.update(digest.as_bytes());
        }
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// Presentation pages are independent of complete capture and undo state.
pub fn summary_page(summary: &ChangeSummary, offset: u32) -> Result<ChangeSummary> {
    let offset = offset as usize;
    anyhow::ensure!(offset <= summary.entries.len(), "文件列表游标无效");
    let mut result = ChangeSummary {
        entries: Vec::new(),
        total_files: None,
        next_offset: None,
        offset: None,
        added: summary.added,
        removed: summary.removed,
        binary_files: summary.binary_files,
        truncated: summary.truncated,
        baseline_at: summary.baseline_at,
        unavailable: summary.unavailable.clone(),
        rev: summary.rev.clone(),
        unchanged: None,
    };
    let mut bytes = 0;
    for entry in summary.entries.iter().skip(offset).take(64) {
        let size = serde_json::to_vec(entry)?.len();
        anyhow::ensure!(size <= 64 * 1024, "文件路径超出展示范围");
        if bytes + size > 64 * 1024 {
            break;
        }
        result.entries.push(entry.clone());
        bytes += size;
    }
    let end = offset + result.entries.len();
    if offset > 0 || end < summary.entries.len() {
        result.total_files = Some(u32::try_from(summary.entries.len())?);
        result.offset = Some(offset as u32);
        result.next_offset = if end < summary.entries.len() {
            Some(u32::try_from(end)?)
        } else {
            None
        };
    }
    Ok(result)
}
impl FrozenTurn {
    pub async fn image_chunk(
        &self,
        path: &str,
        before: bool,
        offset: u64,
    ) -> Result<Option<continue_protocol::ImagePreviewChunk>> {
        validate_path(path)?;
        let page = self.page_for_async(None, Some(path)).await?;
        let entry = page
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .context("文件不属于此轮已记录的变更")?;
        if (before && entry.status == "A") || (!before && entry.status == "D") {
            return Ok(None);
        }
        // Frozen snapshots retain only changed paths. Never fall back to live files.
        let snapshot = if before { &self.before } else { &self.after };
        snapshot.image_chunk(path, offset).await
    }
    pub async fn freeze(
        request_id: String,
        before: Snapshot,
        after: Snapshot,
        interrupted: bool,
        background_pending: bool,
    ) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(Self::freeze_inner(
                request_id,
                before,
                after,
                interrupted,
                background_pending,
            ))
        })
        .await
        .context("保存本轮快照失败")?
    }
    async fn freeze_inner(
        request_id: String,
        mut before: Snapshot,
        mut after: Snapshot,
        interrupted: bool,
        background_pending: bool,
    ) -> Result<Self> {
        before = before.materialized()?;
        after = after.materialized()?;
        let summary = before.compare_loaded(&after).await?;
        let undo_unavailable = backend::undo_reason(&before, &after);
        let paths: std::collections::HashSet<_> =
            summary.entries.iter().map(|e| e.path.as_str()).collect();
        before.files.retain(|path, _| paths.contains(path.as_str()));
        after.files.retain(|path, _| paths.contains(path.as_str()));
        before
            .modes
            .retain(|path, _| before.files.contains_key(path));
        after.modes.retain(|path, _| after.files.contains_key(path));
        before
            .windows_files_v1
            .retain(|path, _| before.files.contains_key(path));
        after
            .windows_files_v1
            .retain(|path, _| after.files.contains_key(path));
        let page = summary_page(&summary, 0)?;
        let full_summary = if page.next_offset.is_some() {
            Some(if let Some(storage) = &before.storage {
                SummaryData::Object(snapshot_storage::save_json(storage, &summary)?)
            } else {
                SummaryData::Inline(Box::new(summary))
            })
        } else {
            None
        };
        Ok(Self {
            undo_assessed_v1: true,
            full_summary,
            changes: continue_protocol::TurnChanges {
                request_id,
                summary: page,
                interrupted,
                background_pending,
                undo: continue_protocol::TurnUndoStatus::Ready,
                undo_unavailable,
            },
            before: before.persist()?,
            after: after.persist()?,
            windows_undo_recovery_v1: None,
            windows_undo_recovery_v2: None,
            windows_undo_recovery_v3: None,
        })
    }
    pub async fn page_for_async(
        &self,
        offset: Option<u32>,
        path: Option<&str>,
    ) -> Result<ChangeSummary> {
        let turn = self.clone();
        let path = path.map(str::to_owned);
        tokio::task::spawn_blocking(move || turn.page_for(offset, path.as_deref()))
            .await
            .context("读取文件分页失败")?
    }
    pub async fn check_undo(self, root: PathBuf, restore: bool) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            if restore {
                bail!("Restore requires admission-owned prepared Undo");
            } else {
                self.validate_undo(&root)?;
            }
            Ok(self)
        })
        .await
        .context("核对撤销快照失败")?
    }
    pub fn page_for(&self, offset: Option<u32>, path: Option<&str>) -> Result<ChangeSummary> {
        let full = if let Some(summary) = &self.full_summary {
            summary.read()?
        } else {
            self.changes.summary.clone()
        };
        let offset = if let Some(offset) = offset {
            offset
        } else if let Some(path) = path {
            let index = full
                .entries
                .iter()
                .position(|entry| entry.path == path)
                .unwrap_or(0);
            let start = (index / 64) * 64;
            let first = summary_page(&full, u32::try_from(start)?)?;
            u32::try_from(if first.entries.iter().any(|entry| entry.path == path) {
                start
            } else {
                index
            })?
        } else {
            0
        };
        summary_page(&full, offset)
    }
    pub fn migrate_legacy(mut self, storage: &Path) -> Result<Self> {
        self.attach(storage);
        self.before = self.before.migrate_legacy(storage)?;
        self.after = self.after.migrate_legacy(storage)?;
        let full = if let Some(summary) = &self.full_summary {
            summary.read()?
        } else {
            self.changes.summary.clone()
        };
        self.changes.summary = summary_page(&full, 0)?;
        self.full_summary = if self.changes.summary.next_offset.is_some() {
            Some(SummaryData::Object(snapshot_storage::save_json(
                storage, &full,
            )?))
        } else {
            None
        };
        self.persist_recovery_intent()?;
        Ok(self)
    }
    pub fn referenced_objects(&self, keys: &mut std::collections::HashSet<String>) -> Result<()> {
        self.before.referenced_objects(keys)?;
        self.after.referenced_objects(keys)?;
        if let Some(SummaryData::Object(object)) = &self.full_summary {
            keys.insert(object.key().to_owned());
        }
        if let Some(object) = &self.windows_undo_recovery_v3 {
            let _: RecoveryIntents = object.read()?;
            keys.insert(object.key().to_owned());
        }
        Ok(())
    }
    pub fn attach(&mut self, storage: &Path) {
        if let Some(SummaryData::Object(o)) = &mut self.full_summary {
            o.attach(storage)
        }
        if let Some(object) = &mut self.windows_undo_recovery_v3 {
            object.attach(storage);
        }
        self.before.attach(storage);
        self.after.attach(storage);
    }
    fn persist_recovery_intent(&mut self) -> Result<()> {
        if self.windows_undo_recovery_v1.is_none() && self.windows_undo_recovery_v2.is_none() {
            return Ok(());
        }
        if snapshot_storage::small_json(self).is_ok() {
            return Ok(());
        }
        let storage = self
            .before
            .storage
            .as_deref()
            .context("Undo recovery storage missing")?;
        let object = snapshot_storage::save_json(
            storage,
            &RecoveryIntents {
                windows_undo_recovery_v1: self.windows_undo_recovery_v1.clone(),
                windows_undo_recovery_v2: self.windows_undo_recovery_v2.clone(),
            },
        )?;
        self.windows_undo_recovery_v1 = None;
        self.windows_undo_recovery_v2 = None;
        self.windows_undo_recovery_v3 = Some(object);
        snapshot_storage::small_json(self)?;
        Ok(())
    }
    fn materialized(&self) -> Result<Self> {
        let recovery = if let Some(object) = &self.windows_undo_recovery_v3 {
            anyhow::ensure!(
                self.windows_undo_recovery_v1.is_none() && self.windows_undo_recovery_v2.is_none(),
                "Conflicting Windows Undo recovery intents"
            );
            object.read::<RecoveryIntents>()?
        } else {
            RecoveryIntents {
                windows_undo_recovery_v1: self.windows_undo_recovery_v1.clone(),
                windows_undo_recovery_v2: self.windows_undo_recovery_v2.clone(),
            }
        };
        Ok(Self {
            undo_assessed_v1: self.undo_assessed_v1,
            full_summary: self.full_summary.clone(),
            changes: {
                let mut changes = self.changes.clone();
                if let Some(full) = &self.full_summary {
                    changes.summary = full.read()?;
                }
                changes
            },
            before: self.before.materialized()?,
            after: self.after.materialized()?,
            windows_undo_recovery_v1: recovery.windows_undo_recovery_v1,
            windows_undo_recovery_v2: recovery.windows_undo_recovery_v2,
            windows_undo_recovery_v3: None,
        })
    }
    pub fn validate_undo(&self, root: &Path) -> Result<()> {
        self.materialized()?.validate_undo_loaded(root)
    }
    fn validate_undo_loaded(&self, root: &Path) -> Result<()> {
        backend::require_undo()?;
        if self.windows_undo_recovery_v1.is_some() && self.windows_undo_recovery_v2.is_some() {
            bail!("Conflicting Windows Undo recovery intents");
        }
        if let Some(reason) = self
            .changes
            .undo_unavailable
            .clone()
            .or_else(|| backend::undo_reason(&self.before, &self.after))
        {
            bail!("{reason}");
        }
        if self.changes.undo != continue_protocol::TurnUndoStatus::Ready
            || self.changes.summary.truncated
            || self.changes.summary.unavailable.is_some()
            || self.changes.background_pending
            || self.changes.summary.entries.is_empty()
        {
            bail!("此轮变更无法安全撤销，请查看工作区并手动核对");
        }
        if latte_work_platform::fs::is_link(&root.symlink_metadata()?)
            || self.before.root_identity != Some(backend::identity(root)?)
            || self.after.root_identity != self.before.root_identity
        {
            bail!("项目目录已改变，无法安全撤销");
        }
        for entry in &self.changes.summary.entries {
            backend::validate_before(&self.before, &entry.path)?;
            self.verify_current(root, &entry.path)?;
        }
        Ok(())
    }
    fn verify_current(&self, root: &Path, path: &str) -> Result<()> {
        if self.before.root_identity != Some(backend::identity(root)?)
            || latte_work_platform::fs::is_link(&root.symlink_metadata()?)
        {
            bail!("项目目录已改变，无法安全撤销");
        }
        validate_path(path)?;
        let mut target = root.to_path_buf();
        let mut components = Path::new(path).components().peekable();
        while let Some(component) = components.next() {
            if component.as_os_str() == ".git" {
                bail!("不能撤销 Git 内部文件");
            }
            target.push(component);
            match target.symlink_metadata() {
                Ok(meta) if latte_work_platform::fs::is_link(&meta) => {
                    bail!("文件路径已变为符号链接：{path}")
                }
                Ok(meta) if components.peek().is_some() && !meta.is_dir() => {
                    bail!("文件所在目录已改变：{path}")
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && components.peek().is_none() => {}
                Err(error) => return Err(error.into()),
                _ => {}
            }
        }
        backend::verify_current(self, root, path)
    }
    pub fn refresh_undo_availability(&mut self) {
        if (self.windows_undo_recovery_v1.is_some() && self.windows_undo_recovery_v2.is_some())
            || (self.windows_undo_recovery_v3.is_some()
                && (self.windows_undo_recovery_v1.is_some()
                    || self.windows_undo_recovery_v2.is_some()))
        {
            self.changes.undo_unavailable =
                Some("Conflicting Windows Undo recovery intents".into());
            return;
        }
        if self.changes.undo_unavailable.as_deref() == Some(WINDOWS_NON_GIT_UNDO) {
            self.changes.undo_unavailable = Some(LEGACY_WINDOWS_UNDO_REASON.into());
        } else if self.changes.undo_unavailable.is_none() {
            let reason = || -> Result<Option<String>> {
                let before = self.before.materialized()?;
                let after = self.after.materialized()?;
                for snapshot in [&before, &after] {
                    if matches!(snapshot.root_identity, Some(Identity::Windows { .. }))
                        && snapshot.files.iter().any(|(p, bytes)| {
                            bytes.is_some() && !snapshot.windows_files_v1.contains_key(p)
                        })
                    {
                        return Ok(Some(
                            "此历史快照缺少 Windows 文件权限元数据，不能撤销".into(),
                        ));
                    }
                }
                Ok(backend::undo_reason(&before, &after))
            };
            self.changes.undo_unavailable =
                reason().unwrap_or_else(|_| Some("无法验证历史快照，不能撤销".into()));
        }
    }
    /// The caller transfers admission to its blocking worker before invoking this.
    pub fn prepare_undo_blocking(
        &self,
        root: &Path,
        database: &crate::runtime::Database,
        #[cfg(windows)] git_dir: Option<&Path>,
    ) -> Result<PreparedUndo> {
        let loaded = self.materialized()?;
        let turn = &loaded;
        let exclusions = ManagedRecoveryExclusions::load(database, root)?;
        for entry in &turn.changes.summary.entries {
            exclusions.require_visible(root, &entry.path)?;
        }
        turn.validate_undo_loaded(root)?;
        #[cfg(windows)]
        let files = backend::prepare_registered(turn, root, git_dir, database)?;
        #[cfg(unix)]
        let files = {
            let _ = database;
            backend::prepare(turn, root)?
        };
        Ok(PreparedUndo {
            turn: loaded,
            root: root.to_owned(),
            files,
            exclusions,
        })
    }
    #[cfg(test)]
    pub async fn prepare_undo(&self, root: &Path) -> Result<PreparedUndo> {
        #[cfg(windows)]
        let git_dir = windows_undo_git_dir(root).await?;
        let loaded = self.materialized()?;
        let turn = &loaded;
        turn.validate_undo_loaded(root)?;
        #[cfg(windows)]
        let files = if let Some(git_dir) = git_dir {
            backend::prepare(turn, root, &git_dir)?
        } else {
            let state = tempfile::tempdir()?;
            let database = std::sync::Arc::new(std::sync::Mutex::new(crate::store::Store::open(
                &state.path().join("state.sqlite"),
            )?));
            backend::prepare_registered(turn, root, None, &database)?
        };
        #[cfg(unix)]
        let files = backend::prepare(turn, root)?;
        Ok(PreparedUndo {
            turn: loaded,
            root: root.to_owned(),
            files,
            exclusions: ManagedRecoveryExclusions::empty(),
        })
    }
    #[cfg(test)]
    pub async fn restore(&self, root: &Path) -> Result<()> {
        self.prepare_undo(root).await?.restore().map(drop)
    }
    pub async fn patch(&self, path: &str) -> Result<(String, bool)> {
        let turn = self.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(turn.patch_inner(&path))
        })
        .await
        .context("读取本轮差异失败")?
    }
    async fn patch_inner(&self, path: &str) -> Result<(String, bool)> {
        // The summary was computed before compaction. Retained bytes are sufficient
        // to compare exactly these paths; original partial flags remain on the summary.
        validate_path(path)?;
        if !self
            .full_summary
            .as_ref()
            .map(SummaryData::read)
            .transpose()?
            .unwrap_or_else(|| self.changes.summary.clone())
            .entries
            .iter()
            .any(|e| e.path == path)
        {
            bail!("文件不属于本轮已记录的变更");
        }
        let mut before = self.before.materialized()?;
        let mut after = self.after.materialized()?;
        before.truncated = false;
        after.truncated = false;
        before.patch_loaded(&after, path).await
    }
}
fn restore_checkpoint(_completed: usize) -> Result<()> {
    #[cfg(feature = "test-fixture")]
    if _completed == 1
        && let Some(path) = std::env::var_os("LATTE_WORK_TEST_UNDO_BARRIER")
    {
        let path = std::path::PathBuf::from(path);
        std::fs::write(path.join("ready"), b"first file published")?;
        if path.join("fail").exists() {
            bail!("fixture: restoration failed after first file");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !path.join("release").exists() {
            if std::time::Instant::now() >= deadline {
                bail!("fixture: restoration barrier timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}
#[cfg(windows)]
pub(crate) fn undo_phase_checkpoint(_phase: &str) -> Result<()> {
    #[cfg(feature = "test-fixture")]
    if let Some(path) = std::env::var_os(format!(
        "LATTE_WORK_TEST_UNDO_{}",
        _phase.to_ascii_uppercase()
    )) {
        let path = std::path::PathBuf::from(path);
        std::fs::write(path.join("ready"), _phase)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !path.join("release").exists() {
            if std::time::Instant::now() >= deadline {
                bail!("fixture: {_phase} barrier timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}
pub struct PreparedUndo {
    turn: FrozenTurn,
    root: std::path::PathBuf,
    files: backend::Prepared,
    exclusions: ManagedRecoveryExclusions,
}
impl PreparedUndo {
    pub fn record_intent(&self, turn: &mut FrozenTurn) -> Result<()> {
        #[cfg(windows)]
        {
            if let Some(store) = &self.files.managed {
                let intent = &self.files.intent;
                turn.windows_undo_recovery_v2 = Some(ManagedUndoRecovery {
                    kind: "managed_project".into(),
                    version: 2,
                    attempt_id: intent.attempt_id.clone(),
                    store: store.clone(),
                    recovery_dir: intent.recovery_dir.clone(),
                    recovery_identity: intent.recovery_identity.clone(),
                    entries: intent.entries.clone(),
                });
            } else {
                turn.windows_undo_recovery_v1 = Some(self.files.intent.clone());
            }
            turn.persist_recovery_intent()?;
        }
        #[cfg(unix)]
        let _ = turn;
        Ok(())
    }
    /// Caller persists Unknown before applying; preparation only created staging files.
    pub fn restore(self) -> Result<RestoredUndo> {
        Ok(RestoredUndo {
            _guards: backend::restore(self.files, &self.turn, &self.root)?,
            _exclusions: self.exclusions,
        })
    }
}
/// Owned file/directory guards are released only after the result transaction commits.
pub struct RestoredUndo {
    _guards: backend::Restored,
    _exclusions: ManagedRecoveryExclusions,
}
async fn within_minimal_diff_budget(before: &Path, after: &Path) -> bool {
    let Ok(meta_a) = tokio::fs::metadata(before).await else {
        return false;
    };
    let Ok(meta_b) = tokio::fs::metadata(after).await else {
        return false;
    };
    if meta_a.len().saturating_add(meta_b.len()) > MAX_MINIMAL_BYTES {
        return false;
    }
    let Ok(file_a) = tokio::fs::File::open(before).await else {
        return false;
    };
    let Ok(file_b) = tokio::fs::File::open(after).await else {
        return false;
    };
    let Ok((sum_a, sum_b)) = tokio::try_join!(
        stream_disk_file_summary(file_a, true),
        stream_disk_file_summary(file_b, true),
    ) else {
        return false;
    };
    if sum_a.is_binary || sum_b.is_binary {
        return false;
    }
    let (Some(lines_a), Some(lines_b)) =
        (sum_a.line_hashes.as_deref(), sum_b.line_hashes.as_deref())
    else {
        return false;
    };
    // Share the exact same Myers budget predicate as `try_exact_pair_line_stats`
    // so summary counts and expanded patches never diverge across any threshold.
    is_within_exact_myers_budget(lines_a, lines_b)
}

async fn no_index(before: &Path, after: &Path, stats: bool) -> Result<(String, bool)> {
    let use_minimal = within_minimal_diff_budget(before, after).await;
    no_index_with_mode(before, after, stats, use_minimal).await
}

async fn no_index_with_mode(
    before: &Path,
    after: &Path,
    stats: bool,
    use_minimal: bool,
) -> Result<(String, bool)> {
    let mut command = crate::agent_environment::command("git");
    command.args([
        "diff",
        "--no-index",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
    ]);
    // Align patch generation with the exact LCS summary budget so reordered repeated
    // blocks never diverge from summary line counts due to libxdiff's greedy cutoff.
    if use_minimal {
        command.arg("--minimal");
    }
    if stats {
        command.args(["--numstat", "-z"]);
    }
    let empty_config = tempfile::NamedTempFile::new()?;
    let mut child = command
        .arg("--")
        .arg(before)
        .arg(after)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", empty_config.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("git stdout missing")?;
    let mut bytes = tokio::time::timeout(crate::timeouts::current().snapshot_inventory, async {
        if stats {
            read_chunks(stdout).await
        } else {
            let mut bytes = Vec::new();
            stdout
                .take((DIFF_PREVIEW_LIMIT + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            Ok(bytes)
        }
    })
    .await??;
    let truncated = !stats && bytes.len() > DIFF_PREVIEW_LIMIT;
    if truncated {
        child.kill().await?;
    } else {
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await??;
        if !matches!(status.code(), Some(0 | 1)) {
            bail!("无法比较任务文件");
        }
    }
    if truncated {
        bytes.truncate(DIFF_PREVIEW_LIMIT);
    }
    Ok((String::from_utf8_lossy(&bytes).into(), truncated))
}
pub async fn workspace_summary(
    root: &Path,
    exclusions: &ManagedRecoveryExclusions,
) -> Result<ChangeSummary> {
    let (entries, truncated) = files::changes_excluding(root, exclusions).await?;
    let mut result = ChangeSummary {
        total_files: None,
        next_offset: None,
        offset: None,
        entries: vec![],
        added: 0,
        removed: 0,
        binary_files: 0,
        truncated,
        baseline_at: None,
        unavailable: None,
        rev: None,
        unchanged: None,
    };
    // Count the net HEAD-to-worktree diff once, including both staged and unstaged
    // edits. An unborn repository has no HEAD, so compare against its empty index.
    let veto = files::private_rename_paths(root, exclusions).await?;
    let options = [
        "--relative",
        "--numstat",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--",
        ".",
    ];
    let diff = |revision: Option<&'static str>| {
        let mut args = vec!["diff"];
        args.extend(revision);
        args.extend(options);
        async move { files::git(root, &args).await }
    };
    let stats = match diff(Some("HEAD")).await {
        Ok(stats) => vec![stats],
        Err(_) => {
            files::git(root, &["rev-parse", "--is-inside-work-tree"]).await?;
            vec![diff(Some("--cached")).await?, diff(None).await?]
        }
    };
    for (stats, partial) in stats {
        result.truncated |= partial;
        let complete = stats.rfind('\0').map_or("", |end| &stats[..=end]);
        let mut records = complete.split_terminator('\0');
        while let Some(record) = records.next() {
            let mut columns = record.splitn(3, '\t');
            let added = columns.next().context("Invalid Git numstat record")?;
            let removed = columns.next().context("Invalid Git numstat record")?;
            let path = columns.next().context("Missing Git numstat path")?;
            // A renamed or copied file has an empty path followed by its two NUL-delimited endpoints.
            let (path, previous) = if path.is_empty() {
                let (Some(old), Some(new)) = (records.next(), records.next()) else {
                    result.truncated = true;
                    break;
                };
                (new, Some(old))
            } else {
                (path, None)
            };
            let hidden = |path: &str| -> Result<bool> {
                Ok(veto.contains(path) || exclusions.contains(root, path)?)
            };
            if hidden(path)? || previous.map(hidden).transpose()?.unwrap_or(false) {
                continue;
            }
            if (added, removed) == ("-", "-") {
                result.binary_files += 1;
            } else {
                result.added += added.parse::<u32>()?;
                result.removed += removed.parse::<u32>()?;
            }
        }
    }
    for (index, entry) in entries.into_iter().enumerate() {
        if index >= 128 {
            result.truncated = true;
            break;
        }
        if entry.section == continue_protocol::ChangeSection::Untracked {
            match files::read(root, &entry.path).await {
                Ok((text, partial)) => {
                    result.added += text.lines().count() as u32;
                    result.truncated |= partial;
                }
                Err(_) => result.binary_files += 1,
            }
        }
        if !result.entries.iter().any(|e| e.path == entry.path) {
            result.entries.push(TaskChange {
                path: entry.path,
                status: entry.status,
                added: None,
                removed: None,
                diff_key: None,
            });
        }
    }
    result.rev = Some(compute_summary_rev(&result));
    Ok(result)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn object_backed_paged_turn_checks_and_restores_every_file() {
        let project = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let root = project.path();
        repository(root);
        let storage = snapshot_storage::prepare(&state.path().join("objects")).unwrap();
        for index in 0..70 {
            std::fs::write(root.join(format!("file-{index:03}.txt")), "before\n").unwrap();
        }
        let exclusions = ManagedRecoveryExclusions::empty();
        let before = Snapshot::capture_stored(root, &storage, &exclusions)
            .await
            .unwrap();
        #[cfg(windows)]
        let expected_security = before.materialized().unwrap().windows_files_v1;
        for index in 0..70 {
            let bytes = if index == 69 {
                "after\n".repeat(100_000)
            } else {
                "after\n".into()
            };
            std::fs::write(root.join(format!("file-{index:03}.txt")), bytes).unwrap();
        }
        let after = Snapshot::capture_stored(root, &storage, &exclusions)
            .await
            .unwrap();
        let turn = FrozenTurn::freeze("paged".into(), before, after, false, false)
            .await
            .unwrap();
        assert_eq!(turn.changes.summary.entries.len(), 64);
        assert_eq!(turn.changes.summary.total_files, Some(70));
        let saved = snapshot_storage::small_json(&turn).unwrap();
        let mut turn: FrozenTurn = serde_json::from_str(&saved).unwrap();
        turn.attach(&storage);
        let page = turn.page_for(Some(64), None).unwrap();
        assert_eq!(page.entries.len(), 6);
        assert!(
            turn.patch("file-069.txt")
                .await
                .unwrap()
                .0
                .contains("-before")
        );
        turn.validate_undo(root).unwrap();
        std::fs::write(root.join("file-069.txt"), "external").unwrap();
        assert!(turn.validate_undo(root).is_err());
        std::fs::write(root.join("file-069.txt"), "after\n".repeat(100_000)).unwrap();
        turn.restore(root).await.unwrap();
        for index in 0..70 {
            assert_eq!(
                std::fs::read(root.join(format!("file-{index:03}.txt"))).unwrap(),
                b"before\n"
            );
            #[cfg(windows)]
            {
                let path = format!("file-{index:03}.txt");
                let actual = latte_work_platform::fs::project::project_metadata(
                    &std::fs::File::open(root.join(&path)).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    actual.security, expected_security[&path].security,
                    "restored ACL differs for {path}"
                );
                assert_eq!(
                    actual.attributes, expected_security[&path].attributes,
                    "restored attributes differ for {path}"
                );
            }
        }
    }
    #[tokio::test]
    async fn frozen_image_versions_use_saved_objects_after_live_changes_and_reopen() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let storage = snapshot_storage::prepare(&state.path().join("objects")).unwrap();
        let old = b"\x89PNG\r\n\x1a\nold\0";
        let new = b"\x89PNG\r\n\x1a\nnew\0";
        std::fs::write(root.path().join("edit.png"), old).unwrap();
        std::fs::write(root.path().join("delete.png"), old).unwrap();
        let before = Snapshot::capture_stored(
            root.path(),
            &storage,
            &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
        )
        .await
        .unwrap();
        std::fs::write(root.path().join("edit.png"), new).unwrap();
        std::fs::write(root.path().join("add.png"), new).unwrap();
        std::fs::remove_file(root.path().join("delete.png")).unwrap();
        let after = Snapshot::capture_stored(
            root.path(),
            &storage,
            &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
        )
        .await
        .unwrap();
        let turn = FrozenTurn::freeze("request".into(), before, after, false, true)
            .await
            .unwrap();
        let mut turn: FrozenTurn =
            serde_json::from_str(&serde_json::to_string(&turn).unwrap()).unwrap();
        turn.attach(&storage);
        std::fs::write(root.path().join("edit.png"), "later live changes").unwrap();
        std::fs::remove_file(root.path().join("add.png")).unwrap();
        for (before, expected) in [(true, old), (false, new)] {
            let image = turn
                .image_chunk("edit.png", before, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(image.data, expected);
            assert_eq!(image.mime_type, "image/png");
            assert_eq!(image.sha256.as_deref(), Some(image.version.as_str()));
        }
        assert!(
            turn.image_chunk("add.png", true, 0)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            turn.image_chunk("delete.png", false, 0)
                .await
                .unwrap()
                .is_none()
        );
        for path in ["../edit.png", "unknown.png"] {
            assert!(turn.image_chunk(path, false, 0).await.is_err());
        }
        assert!(turn.image_chunk("edit.png", false, 1000).await.is_err());
    }
    use super::*;
    #[test]
    fn snapshot_identity_preserves_legacy_unix_and_full_windows_ids() {
        let legacy = serde_json::json!({"at":0.0,"root_identity":[1,2],"files":{},"modes":{},"truncated":false,"unavailable":null});
        let snapshot: Snapshot = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(snapshot).unwrap(), legacy);
        let native = serde_json::json!({"at":0.0,"root_identity":{"windows_v1":{"volume":7,"file_id":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}},"files":{},"modes":{},"truncated":false,"unavailable":null});
        let snapshot: Snapshot = serde_json::from_value(native.clone()).unwrap();
        assert_eq!(serde_json::to_value(snapshot).unwrap(), native);
    }

    #[test]
    fn patch_header_rewrite_preserves_content_and_quotes_unusual_paths() {
        let patch = "diff --git a/C:/tmp/before b/C:/tmp/after\n--- a/C:/tmp/before\n+++ b/C:/tmp/after\n@@ -1 +1 @@\n--- content\n+++ content\n";
        let rewritten = patch_labels(patch, "a\nb.txt", true, true);
        assert!(rewritten.contains("--- \"a/a\\012b.txt\"\n"));
        assert!(rewritten.ends_with("@@ -1 +1 @@\n--- content\n+++ content\n"));
        assert!(!rewritten.contains("C:/tmp"));
    }

    #[tokio::test]
    async fn added_and_deleted_file_previews_use_git_null_path_on_each_host() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        let before = Snapshot::capture(dir.path()).await.unwrap();
        std::fs::remove_file(dir.path().join("delete.txt")).unwrap();
        std::fs::write(dir.path().join("new.txt"), "new content\n").unwrap();
        let after = Snapshot::capture(dir.path()).await.unwrap();
        assert!(
            before
                .patch_between(&after, "delete.txt")
                .await
                .unwrap()
                .0
                .contains("+++ /dev/null")
        );
        assert!(
            before
                .patch_between(&after, "new.txt")
                .await
                .unwrap()
                .0
                .contains("--- /dev/null")
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_legacy_snapshot_is_refused_before_any_restore() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        let before = Snapshot::capture(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("dirty.txt"), "changed\n").unwrap();
        let after = Snapshot::capture(dir.path()).await.unwrap();
        let mut frozen = FrozenTurn::freeze("r".into(), before, after, false, false)
            .await
            .unwrap();
        frozen.validate_undo(dir.path()).unwrap();
        frozen.before.windows_files_v1.clear();
        frozen.after.windows_files_v1.clear();
        assert!(
            frozen
                .validate_undo(dir.path())
                .unwrap_err()
                .to_string()
                .contains("Windows")
        );
        assert!(frozen.restore(dir.path()).await.is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dirty.txt")).unwrap(),
            "changed\n"
        );
    }

    pub(super) fn git(root: &Path, args: &[&str]) {
        assert!(
            std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    pub(super) fn repository(root: &Path) {
        git(root, &["init", "-q"]);
        git(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("dirty.txt"), "original\n").unwrap();
        std::fs::write(root.join("delete.txt"), "gone\n").unwrap();
        std::fs::write(root.join("binary.dat"), [0, 1, 2]).unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-qm",
                "baseline",
            ],
        );
    }
    #[tokio::test]
    async fn runtime_state_is_excluded_and_old_daemons_see_explicit_unknown_metadata() {
        for git_project in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            if git_project {
                repository(dir.path());
            }
            std::fs::write(dir.path().join("source.txt"), "source").unwrap();
            let state = dir.path().join(".state");
            std::fs::create_dir(&state).unwrap();
            let storage = snapshot_storage::prepare(&state.join("objects")).unwrap();
            std::fs::File::create(state.join("state.sqlite"))
                .unwrap()
                .set_len(16 * 1024 * 1024)
                .unwrap();
            let snapshot = Snapshot::capture_stored(
                dir.path(),
                &storage,
                &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
            )
            .await
            .unwrap();
            let loaded = snapshot.materialized().unwrap();
            assert!(loaded.unavailable.is_none());
            assert!(loaded.files.contains_key("source.txt"));
            assert!(loaded.files.keys().all(|path| !path.starts_with(".state/")));
            assert_eq!(loaded.files.len(), if git_project { 4 } else { 1 });
            let metadata: serde_json::Value =
                serde_json::from_str(&serde_json::to_string(&snapshot).unwrap()).unwrap();
            assert!(metadata["root_identity"].is_null());
            assert!(metadata["unavailable"].as_str().unwrap().contains("新版"));
            assert_eq!(metadata["files"].as_object().unwrap().len(), 0);
            assert!(
                Snapshot::capture_stored(
                    &state,
                    &storage,
                    &crate::managed_recovery::ManagedRecoveryExclusions::empty()
                )
                .await
                .is_err()
            );
        }
    }
    #[test]
    fn twenty_thousand_files_are_complete_on_disk_and_bounded_on_every_wire_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = snapshot_storage::prepare(&dir.path().join("objects")).unwrap();
        let full = ChangeSummary {
            entries: (0..20_000)
                .map(|n| TaskChange {
                    path: format!("src/{n:05}-{}.txt", "a".repeat(180)),
                    status: "A".into(),
                    added: Some(1),
                    removed: Some(0),
                    diff_key: None,
                })
                .collect(),
            total_files: None,
            next_offset: None,
            offset: None,
            added: 20_000,
            removed: 0,
            binary_files: 0,
            truncated: false,
            baseline_at: Some(1.0),
            unavailable: None,
            rev: None,
            unchanged: None,
        };
        assert!(serde_json::to_vec(&full).unwrap().len() > continue_protocol::MAX_FRAME);
        let object = snapshot_storage::save_json(&root, &full).unwrap();
        let turn = FrozenTurn {
            undo_assessed_v1: false,
            full_summary: Some(SummaryData::Object(object)),
            changes: continue_protocol::TurnChanges {
                request_id: "many".into(),
                summary: summary_page(&full, 0).unwrap(),
                interrupted: false,
                background_pending: false,
                undo: continue_protocol::TurnUndoStatus::Ready,
                undo_unavailable: None,
            },
            before: Snapshot::unavailable("fixture".into()),
            after: Snapshot::unavailable("fixture".into()),
            windows_undo_recovery_v1: None,
            windows_undo_recovery_v2: None,
            windows_undo_recovery_v3: None,
        };
        let data = snapshot_storage::small_json(&turn).unwrap();
        assert!(data.len() < snapshot_storage::RECORD_LIMIT);
        let mut turn: FrozenTurn = serde_json::from_str(&data).unwrap();
        turn.attach(&root);
        assert_eq!(turn.changes.summary.total_files, Some(20_000));
        assert!(!turn.changes.summary.truncated);
        let mut offset = 0;
        let mut count = 0;
        loop {
            let page = summary_page(&full, offset).unwrap();
            assert!(page.entries.len() <= 64);
            assert!(serde_json::to_vec(&page).unwrap().len() < 128 * 1024);
            assert_eq!(page.entries[0].path, full.entries[count].path);
            count += page.entries.len();
            match page.next_offset {
                Some(next) => {
                    assert!(next > offset);
                    offset = next;
                }
                None => break,
            }
        }
        assert_eq!(count, full.entries.len());
        let last = turn
            .page_for(None, Some(&full.entries.last().unwrap().path))
            .unwrap();
        assert_eq!(last.entries.len(), 32);
        assert_eq!(last.offset, Some(19_968));
        assert_eq!(
            last.entries.last().unwrap().path,
            full.entries.last().unwrap().path
        );
        assert!(last.next_offset.is_none());
        assert_eq!(
            turn.page_for(Some(64), None).unwrap().entries[0].path,
            full.entries[64].path
        );
        assert!(turn.page_for(Some(20_001), None).is_err());
        assert_eq!(
            turn.page_for(None, Some("no-longer-changed.txt"))
                .unwrap()
                .offset,
            Some(0)
        );
    }
    #[test]
    fn invalid_utf8_git_paths_are_partial_without_discarding_valid_paths() {
        let (paths, partial) = decode_git_paths(
            b"sub/good.txt\0sub/bad-\xff\0sub/other.txt\0",
            "sub/",
            Path::new("/fixture"),
            None,
        );
        assert_eq!(paths, ["good.txt", "other.txt"]);
        assert!(partial);
    }
    #[tokio::test]
    async fn generated_untracked_files_stay_excluded_without_losing_tracked_files() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        std::fs::create_dir(dir.path().join(".venv")).unwrap();
        std::fs::write(dir.path().join(".venv/untracked.py"), "generated").unwrap();
        std::fs::write(dir.path().join(".venv/tracked.py"), "tracked").unwrap();
        git(dir.path(), &["add", ".venv/tracked.py"]);
        let before = Snapshot::capture(dir.path()).await.unwrap();
        assert!(!before.truncated);
        assert!(before.unavailable.is_none());
        assert!(before.files.contains_key(".venv/tracked.py"));
        assert!(!before.files.contains_key(".venv/untracked.py"));
        std::fs::write(dir.path().join("dirty.txt"), "actual change\n").unwrap();
        let summary = before
            .summary(
                dir.path(),
                &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
            )
            .await
            .unwrap();
        assert!(summary.unavailable.is_none());
        assert_eq!(summary.entries.len(), 1);
        assert_eq!(summary.entries[0].path, "dirty.txt");
    }
    #[tokio::test]
    async fn ordinary_directory_freezes_real_edits_additions_and_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/edit.txt"), "before\n").unwrap();
        std::fs::write(root.join("delete.txt"), "remove\n").unwrap();
        let before = Snapshot::capture(root).await.unwrap();
        assert!(
            before
                .summary(root, &ManagedRecoveryExclusions::empty())
                .await
                .unwrap()
                .entries
                .is_empty()
        );
        std::fs::write(root.join("nested/edit.txt"), "after\nextra\n").unwrap();
        std::fs::remove_file(root.join("delete.txt")).unwrap();
        std::fs::write(root.join("new.txt"), "created\n").unwrap();
        let after = Snapshot::capture(root).await.unwrap();
        let turn = FrozenTurn::freeze("r1".into(), before, after, false, false)
            .await
            .unwrap();
        assert_eq!(turn.changes.summary.entries.len(), 3);
        assert_eq!(
            (turn.changes.summary.added, turn.changes.summary.removed),
            (3, 2)
        );
        assert!(!turn.changes.summary.truncated);
        assert!(turn.changes.summary.unavailable.is_none());
        let turn: FrozenTurn =
            serde_json::from_str(&serde_json::to_string(&turn).unwrap()).unwrap();
        let (patch, _) = turn.patch("nested/edit.txt").await.unwrap();
        assert!(patch.contains("-before") && patch.contains("+extra"));
        std::fs::write(root.join("nested/edit.txt"), "external\n").unwrap();
        assert_eq!(turn.patch("nested/edit.txt").await.unwrap().0, patch);
        assert!(turn.validate_undo(root).is_err());
        std::fs::write(root.join("nested/edit.txt"), "after\nextra\n").unwrap();
        #[cfg(unix)]
        {
            turn.restore(root).await.unwrap();
            assert_eq!(
                std::fs::read_to_string(root.join("nested/edit.txt")).unwrap(),
                "before\n"
            );
            assert!(root.join("delete.txt").exists());
            assert!(!root.join("new.txt").exists());
        }
        #[cfg(windows)]
        {
            assert!(turn.changes.undo_unavailable.is_none());
            let state = tempfile::tempdir().unwrap();
            let database = std::sync::Arc::new(std::sync::Mutex::new(
                crate::store::Store::open(&state.path().join("store.sqlite")).unwrap(),
            ));
            let prepared = turn.prepare_undo_blocking(root, &database, None).unwrap();
            let mut persisted = turn.clone();
            prepared.record_intent(&mut persisted).unwrap();
            assert!(persisted.windows_undo_recovery_v2.is_some());
            assert!(persisted.windows_undo_recovery_v1.is_none());
            let restored = prepared.restore().unwrap();
            assert_eq!(
                std::fs::read(root.join("nested/edit.txt")).unwrap(),
                b"before\n"
            );
            assert_eq!(std::fs::read(root.join("delete.txt")).unwrap(), b"remove\n");
            assert!(!root.join("new.txt").exists());
            assert_eq!(turn.patch("nested/edit.txt").await.unwrap().0, patch);
            drop(restored);
            let context = ManagedRecoveryExclusions::load(&database, root).unwrap();
            let after_undo = Snapshot::capture_excluding(root, &context).await.unwrap();
            assert!(
                after_undo
                    .files
                    .keys()
                    .all(|path| !path.starts_with(".latte-work-undo"))
            );
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn ordinary_inventory_keeps_large_files_without_following_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        std::fs::write(external.path().join("private.txt"), "private").unwrap();
        std::os::unix::fs::symlink(external.path(), dir.path().join("outside")).unwrap();
        std::fs::create_dir(dir.path().join("node_modules")).unwrap();
        std::fs::write(dir.path().join("node_modules/skip.txt"), "skip").unwrap();
        std::fs::write(dir.path().join("large.txt"), vec![0; 512 * 1024 + 1]).unwrap();
        let before = Snapshot::capture(dir.path()).await.unwrap();
        assert!(before.truncated, "symlink is still excluded");
        assert_eq!(before.files.len(), 1);
        assert_eq!(
            before.files["large.txt"].as_ref().unwrap().len(),
            512 * 1024 + 1
        );
        assert!(
            before
                .summary(
                    dir.path(),
                    &crate::managed_recovery::ManagedRecoveryExclusions::empty()
                )
                .await
                .unwrap()
                .entries
                .is_empty()
        );
    }
    #[tokio::test]
    async fn snapshots_exceed_previous_file_count_total_bytes_and_inventory_limits() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..1001 {
            std::fs::write(dir.path().join(format!("file-{n}.txt")), "before\n").unwrap();
        }
        for n in 0..5001 {
            std::fs::create_dir(dir.path().join(format!("dir-{n}"))).unwrap();
        }
        let large = "before\n".repeat(180_000);
        for n in 0..8 {
            std::fs::write(dir.path().join(format!("large-{n}.txt")), &large).unwrap();
        }
        let before = Snapshot::capture(dir.path()).await.unwrap();
        assert!(!before.truncated);
        assert_eq!(before.files.len(), 1009);
        std::fs::write(dir.path().join("file-1000.txt"), "after\n").unwrap();
        std::fs::write(dir.path().join("large-7.txt"), format!("{large}after\n")).unwrap();
        let after = Snapshot::capture(dir.path()).await.unwrap();
        let turn = FrozenTurn::freeze("large".into(), before, after, false, false)
            .await
            .unwrap();
        assert!(!turn.changes.summary.truncated);
        assert_eq!(turn.changes.summary.entries.len(), 2);
        assert_eq!(
            (turn.changes.summary.added, turn.changes.summary.removed),
            (2, 1)
        );
        let turn: FrozenTurn =
            serde_json::from_str(&serde_json::to_string(&turn).unwrap()).unwrap();
        assert!(
            turn.patch("large-7.txt")
                .await
                .unwrap()
                .0
                .contains("+after")
        );
        turn.validate_undo(dir.path()).unwrap();
        // Compare same-sized changed contents in chunks, even above the old cap.
        let expected = std::fs::read(dir.path().join("large-7.txt")).unwrap();
        let mut changed = expected.clone();
        changed[0] = b'X';
        std::fs::write(dir.path().join("large-7.txt"), changed).unwrap();
        assert!(turn.validate_undo(dir.path()).is_err());
        std::fs::write(dir.path().join("large-7.txt"), expected).unwrap();
        turn.restore(dir.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("large-7.txt")).unwrap(),
            large
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("file-1000.txt")).unwrap(),
            "before\n"
        );
    }
    #[tokio::test]
    async fn git_inventory_does_not_truncate_the_file_list_at_the_preview_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        for n in 0..2300 {
            std::fs::write(
                dir.path().join(format!("{n:04}-{}.txt", "a".repeat(230))),
                "content",
            )
            .unwrap();
        }
        let snapshot = Snapshot::capture(dir.path()).await.unwrap();
        assert!(!snapshot.truncated);
        assert_eq!(snapshot.files.len(), 2303);
    }
    #[tokio::test]
    async fn ordinary_inventory_skips_entries_and_queued_directories_deleted_after_enumeration() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gone.txt"), "gone").unwrap();
        let entry = dir.path().read_dir().unwrap().next().unwrap().unwrap();
        std::fs::remove_file(entry.path()).unwrap();
        assert!(
            inventory_entry_metadata(dir.path(), &dir.path().canonicalize().unwrap(), &entry)
                .unwrap()
                .is_none()
        );
        let queued = dir.path().join("queued");
        std::fs::create_dir(&queued).unwrap();
        std::fs::remove_dir(&queued).unwrap();
        assert!(inventory_directory(dir.path(), &queued).unwrap().is_none());
        std::fs::write(dir.path().join("kept.txt"), "kept").unwrap();
        assert_eq!(
            inventory(dir.path()).await.unwrap(),
            (vec!["kept.txt".into()], false)
        );
        // Disappearance is the only ignored error; permission and path-boundary
        // failures must never be turned into a complete, empty inventory.
        assert!(
            if_present::<()>(Err(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            )
            .into()))
            .is_err()
        );
    }
    #[tokio::test]
    async fn task_counts_exclude_existing_dirty_files_survive_serialization_and_do_not_modify_index()
     {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        repository(root);
        std::fs::write(root.join("dirty.txt"), "existing dirty\n").unwrap();
        std::fs::write(root.join("existing.txt"), "preexisting untracked\n").unwrap();
        let baseline = Snapshot::capture(root).await.unwrap();
        assert!(
            baseline
                .summary(root, &ManagedRecoveryExclusions::empty())
                .await
                .unwrap()
                .entries
                .is_empty()
        );
        let baseline: Snapshot =
            serde_json::from_str(&serde_json::to_string(&baseline).unwrap()).unwrap();
        std::fs::write(root.join("dirty.txt"), "task edit\nsecond line\n").unwrap();
        std::fs::remove_file(root.join("delete.txt")).unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        std::fs::write(root.join("empty.txt"), "").unwrap();
        std::fs::write(root.join("binary.dat"), [0, 4, 2]).unwrap();
        git(root, &["add", "dirty.txt"]);
        let index = std::fs::read(root.join(".git/index")).unwrap();
        let result = baseline
            .summary(root, &ManagedRecoveryExclusions::empty())
            .await
            .unwrap();
        assert_eq!(
            (result.added, result.removed, result.binary_files),
            (3, 2, 1)
        );
        assert_eq!(result.entries.len(), 5, "{result:?}");
        assert!(!result.truncated, "{result:?}");
        assert!(!result.entries.iter().any(|e| e.path == "existing.txt"));
        let empty = result
            .entries
            .iter()
            .find(|e| e.path == "empty.txt")
            .unwrap();
        assert_eq!((empty.added, empty.removed), (Some(0), Some(0)));
        let (patch, _) = baseline
            .patch(root, "dirty.txt", &ManagedRecoveryExclusions::empty())
            .await
            .unwrap();
        assert!(
            patch.contains("-existing dirty") && patch.contains("+task edit"),
            "{patch}"
        );
        assert!(
            patch.contains("--- a/dirty.txt") && patch.contains("+++ b/dirty.txt"),
            "{patch}"
        );
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
        assert!(
            baseline
                .patch(root, "../private", &ManagedRecoveryExclusions::empty())
                .await
                .is_err()
        );
        assert!(
            baseline
                .patch(root, "existing.txt", &ManagedRecoveryExclusions::empty())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn workspace_totals_count_net_edits_once_across_staging() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        std::fs::write(dir.path().join("dirty.txt"), "staged\n").unwrap();
        git(dir.path(), &["add", "dirty.txt"]);
        std::fs::write(dir.path().join("dirty.txt"), "final\n").unwrap();
        let result = workspace_summary(dir.path(), &ManagedRecoveryExclusions::empty())
            .await
            .unwrap();
        assert_eq!((result.added, result.removed), (1, 1));
    }
    #[tokio::test]
    async fn snapshots_include_large_edits_and_respect_subprojects() {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path());
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), "old\n").unwrap();
        let baseline = Snapshot::capture(&sub).await.unwrap();
        std::fs::write(dir.path().join("dirty.txt"), "outside\n").unwrap();
        assert!(
            baseline
                .summary(
                    &sub,
                    &crate::managed_recovery::ManagedRecoveryExclusions::empty()
                )
                .await
                .unwrap()
                .entries
                .is_empty()
        );
        std::fs::write(sub.join("a.txt"), vec![b'a'; 512 * 1024 + 1]).unwrap();
        let result = baseline
            .summary(
                &sub,
                &crate::managed_recovery::ManagedRecoveryExclusions::empty(),
            )
            .await
            .unwrap();
        assert!(!result.truncated);
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].status, "M");
        assert!(
            Snapshot::capture(Path::new("/missing-fixture-root"))
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn frozen_turns_survive_later_edits_and_restore_only_the_latest_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        repository(root);
        std::fs::write(root.join("dirty.txt"), "existing dirty\n").unwrap();
        let before = Snapshot::capture(root).await.unwrap();
        std::fs::write(root.join("dirty.txt"), "turn one\nsecond line\n").unwrap();
        let after = Snapshot::capture(root).await.unwrap();
        let one = FrozenTurn::freeze("r1".into(), before, after, false, false)
            .await
            .unwrap();
        let patch_one = one.patch("dirty.txt").await.unwrap();
        let before = Snapshot::capture(root).await.unwrap();
        std::fs::write(root.join("dirty.txt"), "turn two\n").unwrap();
        std::fs::remove_file(root.join("delete.txt")).unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        std::fs::write(root.join("binary.dat"), [0, 7, 2]).unwrap();
        let after = Snapshot::capture(root).await.unwrap();
        let two = FrozenTurn::freeze("r2".into(), before, after, false, false)
            .await
            .unwrap();
        assert_eq!(one.patch("dirty.txt").await.unwrap(), patch_one);
        assert!(one.validate_undo(root).is_err());
        let index = std::fs::read(root.join(".git/index")).unwrap();
        let two: FrozenTurn = serde_json::from_str(&serde_json::to_string(&two).unwrap()).unwrap();
        assert_eq!(
            (two.changes.summary.added, two.changes.summary.removed),
            (2, 3)
        );
        assert!(
            two.patch("dirty.txt")
                .await
                .unwrap()
                .0
                .contains("-turn one")
        );
        assert!(
            two.patch("delete.txt")
                .await
                .unwrap()
                .0
                .contains("+++ /dev/null")
        );
        two.validate_undo(root).unwrap();
        std::fs::write(root.join("dirty.txt"), "external writer\n").unwrap();
        assert!(two.validate_undo(root).is_err());
        assert!(
            root.join("new.txt").exists(),
            "preflight has no side effects"
        );
        std::fs::write(root.join("dirty.txt"), "turn two\n").unwrap();
        two.validate_undo(root).unwrap();
        two.restore(root).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("dirty.txt")).unwrap(),
            "turn one\nsecond line\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("delete.txt")).unwrap(),
            "gone\n"
        );
        assert_eq!(std::fs::read(root.join("binary.dat")).unwrap(), [0, 1, 2]);
        assert!(!root.join("new.txt").exists());
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
        assert!(two.validate_undo(root).is_err());
        assert_eq!(one.patch("dirty.txt").await.unwrap(), patch_one);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn undo_refuses_symlink_ancestors_and_partial_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        repository(root);
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "before\n").unwrap();
        let before = Snapshot::capture(root).await.unwrap();
        std::fs::write(root.join("sub/a.txt"), "after\n").unwrap();
        let after = Snapshot::capture(root).await.unwrap();
        let mut turn = FrozenTurn::freeze("r".into(), before, after, false, false)
            .await
            .unwrap();
        let external = tempfile::tempdir().unwrap();
        std::fs::write(external.path().join("a.txt"), "after\n").unwrap();
        std::fs::rename(root.join("sub"), root.join("saved")).unwrap();
        std::os::unix::fs::symlink(external.path(), root.join("sub")).unwrap();
        assert!(turn.validate_undo(root).is_err());
        assert_eq!(
            std::fs::read_to_string(external.path().join("a.txt")).unwrap(),
            "after\n"
        );
        std::fs::remove_file(root.join("sub")).unwrap();
        std::fs::rename(root.join("saved"), root.join("sub")).unwrap();
        turn.validate_undo(root).unwrap();
        turn.changes.summary.truncated = true;
        assert!(turn.validate_undo(root).is_err());
        turn.changes.summary.truncated = false;
        turn.changes.background_pending = true;
        assert!(turn.validate_undo(root).is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn undo_refuses_replaced_project_roots_even_with_matching_file_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        repository(&root);
        let before = Snapshot::capture(&root).await.unwrap();
        std::fs::write(root.join("dirty.txt"), "after\n").unwrap();
        let after = Snapshot::capture(&root).await.unwrap();
        let turn = FrozenTurn::freeze("r".into(), before, after, false, false)
            .await
            .unwrap();
        let external = dir.path().join("replacement");
        std::fs::create_dir(&external).unwrap();
        std::fs::write(external.join("dirty.txt"), "after\n").unwrap();
        std::fs::rename(&root, dir.path().join("original-project")).unwrap();
        std::os::unix::fs::symlink(&external, &root).unwrap();
        assert!(turn.validate_undo(&root).is_err());
        assert!(turn.restore(&root).await.is_err());
        assert_eq!(
            std::fs::read_to_string(external.join("dirty.txt")).unwrap(),
            "after\n"
        );
    }
    #[tokio::test]
    async fn snapshot_patch_and_root_guard_refuse_replaced_project_roots() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let storage = snapshot_storage::prepare(&state.join("snapshots")).unwrap();
        let root_a = dir.path().join("project-a");
        let root_b = dir.path().join("project-b");
        std::fs::create_dir(&root_a).unwrap();
        std::fs::create_dir(&root_b).unwrap();
        repository(&root_a);
        repository(&root_b);

        let before =
            Snapshot::capture_stored(&root_a, &storage, &ManagedRecoveryExclusions::empty())
                .await
                .unwrap();
        std::fs::write(root_a.join("dirty.txt"), "edited in a\n").unwrap();
        let after =
            Snapshot::capture_stored(&root_a, &storage, &ManagedRecoveryExclusions::empty())
                .await
                .unwrap();
        let turn = FrozenTurn::freeze("turn-a".into(), before.clone(), after, false, false)
            .await
            .unwrap();

        std::fs::write(root_b.join("dirty.txt"), "unrelated file in b\n").unwrap();
        before.ensure_same_root(&root_a).await.unwrap();
        assert!(before.ensure_same_root(&root_b).await.is_err());
        assert!(
            before
                .patch(&root_b, "dirty.txt", &ManagedRecoveryExclusions::empty())
                .await
                .is_err()
        );
        assert!(
            turn.patch("dirty.txt")
                .await
                .unwrap()
                .0
                .contains("+edited in a")
        );
    }
    #[tokio::test]
    async fn readonly_summary_and_patch_never_write_snapshot_objects() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let storage = snapshot_storage::prepare(&state.join("snapshots")).unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        repository(&root);
        let exclusions = ManagedRecoveryExclusions::empty();

        let baseline = Snapshot::capture_stored(&root, &storage, &exclusions)
            .await
            .unwrap();
        let count_objects = || std::fs::read_dir(&storage).unwrap().count();
        let before_count = count_objects();

        std::fs::write(root.join("dirty.txt"), "changed withoutturn\n").unwrap();
        std::fs::write(root.join("added.txt"), "brand new content\n").unwrap();

        let summary = baseline.summary(&root, &exclusions).await.unwrap();
        assert_eq!(summary.entries.len(), 2);
        assert_eq!(
            count_objects(),
            before_count,
            "read-only summary must not write new objects to snapshot storage"
        );

        let (patch, _) = baseline
            .patch(&root, "dirty.txt", &exclusions)
            .await
            .unwrap();
        assert!(patch.contains("+changed withoutturn"));
        assert_eq!(
            count_objects(),
            before_count,
            "read-only patch must not write new objects to snapshot storage"
        );
    }
    #[tokio::test]
    async fn delta_manifest_and_racy_git_preserve_exact_diffs_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let storage = snapshot_storage::prepare(&state.join("snapshots")).unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        repository(&root);
        for idx in 0..20 {
            std::fs::write(root.join(format!("f{idx}.txt")), format!("base-{idx}\n")).unwrap();
        }
        let exclusions = ManagedRecoveryExclusions::empty();

        let task_baseline = Snapshot::capture_stored(&root, &storage, &exclusions)
            .await
            .unwrap();
        assert!(task_baseline.manifest.is_some());

        // Same-second in-place edit of equal byte length exercises the racy-git guard.
        std::fs::write(root.join("f0.txt"), "turn-0\n").unwrap();
        let turn_before =
            Snapshot::capture_stored_with_base(&root, &storage, Some(&task_baseline), &exclusions)
                .await
                .unwrap();
        assert!(
            turn_before.delta_manifest.is_some(),
            "follow-up turn baseline should persist as a compact DeltaManifest"
        );

        // Round-trip through JSON + reattach to verify GC object accounting and materialization.
        let encoded = serde_json::to_string(&turn_before).unwrap();
        let mut reloaded: Snapshot = serde_json::from_str(&encoded).unwrap();
        reloaded.attach(&storage);
        let mut referenced = std::collections::HashSet::new();
        reloaded.referenced_objects(&mut referenced).unwrap();
        assert!(referenced.len() >= 3);

        std::fs::write(root.join("f0.txt"), "after0\n").unwrap();
        let turn_after = Snapshot::capture_ephemeral_stored(&root, &storage, &exclusions)
            .await
            .unwrap();
        let turn = FrozenTurn::freeze("turn-delta".into(), reloaded, turn_after, false, false)
            .await
            .unwrap();
        assert_eq!(turn.changes.summary.entries.len(), 1);
        assert_eq!(turn.changes.summary.entries[0].path, "f0.txt");

        turn.validate_undo(&root).unwrap();
        turn.restore(&root).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("f0.txt")).unwrap(),
            "turn-0\n"
        );
    }
    #[tokio::test]
    async fn undo_baseline_detects_same_size_mtime_preserving_edit() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let storage = snapshot_storage::prepare(&state.join("snapshots")).unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        repository(&root);
        let file_path = root.join("doc.txt");
        std::fs::write(&file_path, "AAAA\n").unwrap();
        let old_mtime = std::time::SystemTime::now() - Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();
        let exclusions = ManagedRecoveryExclusions::empty();

        let task_baseline = Snapshot::capture_stored(&root, &storage, &exclusions)
            .await
            .unwrap();

        // In-place equal-length rewrite while explicitly restoring identical mtime.
        {
            use std::io::{Seek, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(&file_path)
                .unwrap();
            f.seek(std::io::SeekFrom::Start(0)).unwrap();
            f.write_all(b"BBBB\n").unwrap();
            f.sync_all().unwrap();
            f.set_modified(old_mtime).unwrap();
        }
        let turn_before =
            Snapshot::capture_stored_with_base(&root, &storage, Some(&task_baseline), &exclusions)
                .await
                .unwrap();
        std::fs::write(&file_path, "CCCC\n").unwrap();
        let turn_after = Snapshot::capture_ephemeral_stored(&root, &storage, &exclusions)
            .await
            .unwrap();
        let turn = FrozenTurn::freeze("turn-mtime".into(), turn_before, turn_after, false, false)
            .await
            .unwrap();
        turn.validate_undo(&root).unwrap();
        turn.restore(&root).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file_path).unwrap(),
            "BBBB\n",
            "Undo must restore the user's same-size mtime-preserved edit, never the stale earlier baseline"
        );
    }
    #[tokio::test]
    async fn single_file_patch_enforces_gitignore_and_excluded_snapshot_filters() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let storage = snapshot_storage::prepare(&state.join("snapshots")).unwrap();
        let root = dir.path().join("git-project");
        std::fs::create_dir(&root).unwrap();
        repository(&root);
        std::fs::write(root.join(".gitignore"), ".env\nignored.secret\n").unwrap();
        git(&root, &["add", ".gitignore"]);
        git(
            &root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-qm",
                "add gitignore",
            ],
        );
        let exclusions = ManagedRecoveryExclusions::empty();

        let baseline = Snapshot::capture_stored(&root, &storage, &exclusions)
            .await
            .unwrap();
        std::fs::write(root.join(".env"), "TOKEN=super-secret\n").unwrap();
        std::fs::write(root.join("ignored.secret"), "private\n").unwrap();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/bundle.js"), "console.log(1)\n").unwrap();
        std::fs::write(root.join("dirty.txt"), "tracked edit\n").unwrap();

        assert!(baseline.patch(&root, ".env", &exclusions).await.is_err());
        assert!(
            baseline
                .patch(&root, "ignored.secret", &exclusions)
                .await
                .is_err()
        );
        assert!(
            baseline
                .patch(&root, "dist/bundle.js", &exclusions)
                .await
                .is_err()
        );
        assert!(
            baseline
                .patch(&root, ".git/HEAD", &exclusions)
                .await
                .is_err()
        );
        assert!(
            baseline
                .patch(&root, "dirty.txt", &exclusions)
                .await
                .unwrap()
                .0
                .contains("+tracked edit")
        );

        let ordinary = dir.path().join("ordinary-project");
        std::fs::create_dir_all(ordinary.join("node_modules")).unwrap();
        std::fs::create_dir_all(ordinary.join("target")).unwrap();
        std::fs::write(ordinary.join("main.txt"), "v1\n").unwrap();
        let ord_base = Snapshot::capture_stored(&ordinary, &storage, &exclusions)
            .await
            .unwrap();
        std::fs::write(ordinary.join("node_modules/lib.js"), "secret\n").unwrap();
        std::fs::write(ordinary.join("target/bin.out"), "artifact\n").unwrap();
        std::fs::write(ordinary.join("main.txt"), "v2\n").unwrap();
        assert!(
            ord_base
                .patch(&ordinary, "node_modules/lib.js", &exclusions)
                .await
                .is_err()
        );
        assert!(
            ord_base
                .patch(&ordinary, "target/bin.out", &exclusions)
                .await
                .is_err()
        );
        assert!(
            ord_base
                .patch(&ordinary, "main.txt", &exclusions)
                .await
                .unwrap()
                .0
                .contains("+v2")
        );
    }

    #[test]
    fn large_multi_hunk_diff_counts_never_overcount_unchanged_interior_lines() {
        // 1. Unique-line interior (Patience LIS path): > 4096 edit distance split across top & bottom.
        let mut old_unique: Vec<u64> = (1..=20_000).collect();
        let mut new_unique = old_unique.clone();
        for i in 0..2_500 {
            new_unique[i] = 100_000 + i as u64;
            new_unique[17_500 + i] = 200_000 + i as u64;
        }
        assert_eq!(myers_diff_counts(&old_unique, &new_unique), (5_000, 5_000));

        // 2. Repeated-line interior with zero unique lines (Histogram longest-run path).
        old_unique.clear();
        new_unique.clear();
        for i in 0..2_500u64 {
            old_unique.push(10 + (i % 5));
            new_unique.push(20 + (i % 5));
        }
        for i in 0..10_000u64 {
            let val = 100 + (i % 7);
            old_unique.push(val);
            new_unique.push(val);
        }
        for i in 0..2_500u64 {
            old_unique.push(30 + (i % 5));
            new_unique.push(40 + (i % 5));
        }
        assert_eq!(myers_diff_counts(&old_unique, &new_unique), (5_000, 5_000));
    }

    #[test]
    fn large_diff_with_repeated_separators_never_overcounts_unchanged_lines() {
        // 1. Interleaved repeated separator lines (disjoint changed lines + 5,000 repeated separators).
        let sep = 0xDEAD_BEEF_u64;
        let mut old_sep = Vec::with_capacity(10_000);
        let mut new_sep = Vec::with_capacity(10_000);
        for i in 0..5_000u64 {
            old_sep.push(10_000 + i);
            old_sep.push(sep);
            new_sep.push(20_000 + i);
            new_sep.push(sep);
        }
        assert_eq!(myers_diff_counts(&old_sep, &new_sep), (5_000, 5_000));

        // 2. > 64 identical repeated unchanged blocks separated by edits (no unique lines,
        //    previously exhausted depth >= 32 and counted remaining blocks as deleted + added).
        let mut old_blocks = Vec::new();
        let mut new_blocks = Vec::new();
        for b in 0..80u64 {
            for k in 0..60u64 {
                old_blocks.push(1_000 + (b % 4) * 100 + k);
                new_blocks.push(2_000 + (b % 4) * 100 + k);
            }
            for k in 0..40u64 {
                old_blocks.push(500 + (k % 10));
                new_blocks.push(500 + (k % 10));
            }
        }
        assert_eq!(myers_diff_counts(&old_blocks, &new_blocks), (4_800, 4_800));

        // 3. Adversarial zero-disjoint, zero-unique alternating repeated separator pattern
        //    where both changed tokens also appear on the opposite side (middle-snake exact path).
        let a_tok = 1u64;
        let b_tok = 2u64;
        let sep_tok = 3u64;
        let mut old_adv = Vec::with_capacity(6_001);
        let mut new_adv = Vec::with_capacity(6_001);
        for _ in 0..3_000 {
            old_adv.push(a_tok);
            old_adv.push(sep_tok);
            new_adv.push(b_tok);
            new_adv.push(sep_tok);
        }
        old_adv.push(b_tok);
        new_adv.push(a_tok);
        assert_eq!(myers_diff_counts(&old_adv, &new_adv), (3_001, 3_001));

        // 4. Verify large-diff pipeline (with small Myers threshold = 4) matches exact O(N*M) DP
        //    across repeated-separator, shifted-block, and pseudo-random small-alphabet inputs.
        fn exact_dp_counts(a: &[u64], b: &[u64]) -> (usize, usize) {
            let n = a.len();
            let m = b.len();
            let mut prev = vec![0usize; m + 1];
            let mut curr = vec![0usize; m + 1];
            for &av in a {
                curr[0] = 0;
                for (j, &bv) in b.iter().enumerate() {
                    curr[j + 1] = if av == bv {
                        prev[j] + 1
                    } else {
                        prev[j + 1].max(curr[j])
                    };
                }
                std::mem::swap(&mut prev, &mut curr);
            }
            let lcs = prev[m];
            (m - lcs, n - lcs)
        }

        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..24 {
            let n = 30 + (case * 7) % 60;
            let m = 25 + (case * 11) % 65;
            let alphabet = 2 + (case % 5) as u64;
            let a: Vec<u64> = (0..n).map(|_| next_u64() % alphabet).collect();
            let b: Vec<u64> = (0..m).map(|_| next_u64() % alphabet).collect();
            let expected = exact_dp_counts(&a, &b);
            let actual = diff_counts_with_distance(&a, &b, 4);
            assert_eq!(
                actual, expected,
                "case {case}: diff mismatch actual={actual:?} expected={expected:?}"
            );
        }
    }

    #[tokio::test]
    async fn swapped_repeated_blocks_match_actual_patch_counts() {
        // 1. Two swapped 5,000-line repeated blocks separated by 20 unique lines in the middle:
        //    Patience unique lines must not override the 5,000-line unchanged repeated block
        //    (which used to report +10,000 / -10,000 instead of +5,020 / -5,020).
        let block_a: Vec<u64> = (0..5_000u64).map(|i| 100 + (i % 5)).collect();
        let unique_mid: Vec<u64> = (1..=20u64).map(|i| 900_000 + i).collect();
        let block_b: Vec<u64> = (0..5_000u64).map(|i| 200 + (i % 5)).collect();
        let mut old_mid = Vec::new();
        old_mid.extend_from_slice(&block_a);
        old_mid.extend_from_slice(&unique_mid);
        old_mid.extend_from_slice(&block_b);
        let mut new_mid = Vec::new();
        new_mid.extend_from_slice(&block_b);
        new_mid.extend_from_slice(&unique_mid);
        new_mid.extend_from_slice(&block_a);
        assert_eq!(myers_diff_counts(&old_mid, &new_mid), (5_020, 5_020));

        // 2. Small unique block swapped with a 10,000-line repeated block.
        let small_unique: Vec<u64> = (1..=30u64).map(|i| 800_000 + i).collect();
        let big_repeated: Vec<u64> = (0..10_000u64).map(|i| 300 + (i % 7)).collect();
        let mut old_small = Vec::new();
        old_small.extend_from_slice(&small_unique);
        old_small.extend_from_slice(&big_repeated);
        let mut new_small = Vec::new();
        new_small.extend_from_slice(&big_repeated);
        new_small.extend_from_slice(&small_unique);
        assert_eq!(myers_diff_counts(&old_small, &new_small), (30, 30));

        // 3. Two giant 10,000-line repeated blocks swapped with zero unique lines
        //    (n + m = 40,000 > MAX_MIDDLE_SNAKE_SUM).
        let giant_a: Vec<u64> = (0..10_000u64).map(|i| 400 + (i % 5)).collect();
        let giant_b: Vec<u64> = (0..10_000u64).map(|i| 500 + (i % 5)).collect();
        let mut old_giant = Vec::new();
        old_giant.extend_from_slice(&giant_a);
        old_giant.extend_from_slice(&giant_b);
        let mut new_giant = Vec::new();
        new_giant.extend_from_slice(&giant_b);
        new_giant.extend_from_slice(&giant_a);
        assert_eq!(myers_diff_counts(&old_giant, &new_giant), (10_000, 10_000));

        // 4. Four reordered repeated blocks BOTH within MAX_MIDDLE_SNAKE_SUM
        //    (exact Myers middle-snake) and above MAX_MIDDLE_SNAKE_SUM
        //    (maximum-weight non-overlapping block chain DP).
        //    Greedy single-run anchoring on the slightly larger block A would report
        //    +3,000/-3,000 or +15,000/-15,000 instead of preserving B + C (+ D).
        for (a_len, other_len) in [(1_500usize, 1_000usize), (6_000usize, 5_000usize)] {
            let blk_a: Vec<u64> = (0..a_len as u64).map(|i| 1_100 + (i % 5)).collect();
            let blk_b: Vec<u64> = (0..other_len as u64).map(|i| 1_200 + (i % 5)).collect();
            let blk_c: Vec<u64> = (0..other_len as u64).map(|i| 1_300 + (i % 5)).collect();
            let blk_d: Vec<u64> = (0..other_len as u64).map(|i| 1_400 + (i % 5)).collect();

            let mut old_4 = Vec::new();
            old_4.extend_from_slice(&blk_a);
            old_4.extend_from_slice(&blk_b);
            old_4.extend_from_slice(&blk_c);
            old_4.extend_from_slice(&blk_d);

            // [A, B, C, D] -> [B, D, C, A]: optimal LCS preserves B + C (or B + D) = 2 * other_len.
            let mut new_bdca = Vec::new();
            new_bdca.extend_from_slice(&blk_b);
            new_bdca.extend_from_slice(&blk_d);
            new_bdca.extend_from_slice(&blk_c);
            new_bdca.extend_from_slice(&blk_a);
            let expected_bdca = (a_len + other_len) as u32;
            assert_eq!(
                myers_diff_counts(&old_4, &new_bdca),
                (expected_bdca, expected_bdca)
            );

            // [A, B, C, D] -> [B, C, D, A]: optimal LCS preserves B + C + D = 3 * other_len.
            let mut new_bcda = Vec::new();
            new_bcda.extend_from_slice(&blk_b);
            new_bcda.extend_from_slice(&blk_c);
            new_bcda.extend_from_slice(&blk_d);
            new_bcda.extend_from_slice(&blk_a);
            let expected_bcda = a_len as u32;
            assert_eq!(
                myers_diff_counts(&old_4, &new_bcda),
                (expected_bcda, expected_bcda)
            );
        }

        // 5. End-to-end check against real `git diff --no-index` via Snapshot::summary vs patch
        //    for both a 2-block swap with a unique divider and a 4-block reorder.
        let state_dir = tempfile::tempdir().unwrap();
        let storage = snapshot_storage::prepare(&state_dir.path().join("objects")).unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path();

        let make_block = |prefix: &str, lines: usize| -> String {
            let mut out = String::new();
            for i in 0..lines {
                out.push_str(&format!("{prefix}-{}\n", i % 5));
            }
            out
        };
        let a_text = make_block("alpha", 3_000);
        let b_text = make_block("beta", 3_000);
        let mut mid_text = String::new();
        for i in 0..20 {
            mid_text.push_str(&format!("unique-divider-{i}\n"));
        }
        let f_a = make_block("blockA", 1_500);
        let f_b = make_block("blockB", 1_000);
        let f_c = make_block("blockC", 1_000);
        let f_d = make_block("blockD", 1_000);

        // Common prefix pushing raw combined lines to 16,386 (> MAX_MIDDLE_SNAKE_SUM)
        // while the trimmed core remains 13,200 (<= MAX_MIDDLE_SNAKE_SUM).
        let mut prefix_1593 = String::new();
        for i in 0..1_593 {
            prefix_1593.push_str(&format!("shared-prefix-{i}\n"));
        }
        let p_a = make_block("prefA", 2_100);
        let p_b = make_block("prefB", 1_500);
        let p_c = make_block("prefC", 1_500);
        let p_d = make_block("prefD", 1_500);

        // Larger 4-block reorders crossing MAX_MIDDLE_SNAKE_SUM (16,384) and the
        // old 65,536 threshold (65,536 and 65,538 combined lines) using short lines
        // so the full unified patch stays under DIFF_PREVIEW_LIMIT without truncation.
        let make_short_block = |tag: char, lines: usize| -> String {
            let mut out = String::with_capacity(lines * 3);
            for i in 0..lines {
                out.push(tag);
                out.push((b'0' + (i % 5) as u8) as char);
                out.push('\n');
            }
            out
        };
        let s16_a = make_short_block('a', 2_593);
        let s16_b = make_short_block('b', 1_867);
        let s16_c = make_short_block('c', 1_867);
        let s16_d = make_short_block('d', 1_866);
        let l_a = make_short_block('A', 4_500);
        let l_b = make_short_block('B', 3_500);
        let l_c = make_short_block('C', 3_500);
        let l_d = make_short_block('D', 3_500);
        let c65536_a = make_short_block('e', 10_268);
        let c65536_b = make_short_block('f', 7_500);
        let c65536_c = make_short_block('g', 7_500);
        let c65536_d = make_short_block('h', 7_500);
        let c65538_a = make_short_block('i', 10_269);
        let c65538_b = make_short_block('j', 7_500);
        let c65538_c = make_short_block('k', 7_500);
        let c65538_d = make_short_block('l', 7_500);

        let swapped_file = repo.join("swapped.txt");
        let four_bdca_file = repo.join("four_blocks_bdca.txt");
        let four_bcda_file = repo.join("four_blocks_bcda.txt");
        let prefixed_four_file = repo.join("prefixed_four_blocks_bdca.txt");
        let above_16384_file = repo.join("above_middle_snake_16386.txt");
        let large_four_file = repo.join("large_four_blocks_bdca.txt");
        let four_65536_file = repo.join("four_blocks_65536.txt");
        let four_65538_file = repo.join("four_blocks_65538.txt");
        std::fs::write(&swapped_file, format!("{a_text}{mid_text}{b_text}")).unwrap();
        std::fs::write(&four_bdca_file, format!("{f_a}{f_b}{f_c}{f_d}")).unwrap();
        std::fs::write(&four_bcda_file, format!("{f_a}{f_b}{f_c}{f_d}")).unwrap();
        std::fs::write(
            &prefixed_four_file,
            format!("{prefix_1593}{p_a}{p_b}{p_c}{p_d}"),
        )
        .unwrap();
        std::fs::write(&above_16384_file, format!("{s16_a}{s16_b}{s16_c}{s16_d}")).unwrap();
        std::fs::write(&large_four_file, format!("{l_a}{l_b}{l_c}{l_d}")).unwrap();
        std::fs::write(
            &four_65536_file,
            format!("{c65536_a}{c65536_b}{c65536_c}{c65536_d}"),
        )
        .unwrap();
        std::fs::write(
            &four_65538_file,
            format!("{c65538_a}{c65538_b}{c65538_c}{c65538_d}"),
        )
        .unwrap();

        let exclusions = ManagedRecoveryExclusions::empty();
        let base = Snapshot::capture_stored(repo, &storage, &exclusions)
            .await
            .unwrap();

        std::fs::write(&swapped_file, format!("{b_text}{mid_text}{a_text}")).unwrap();
        std::fs::write(&four_bdca_file, format!("{f_b}{f_d}{f_c}{f_a}")).unwrap();
        std::fs::write(&four_bcda_file, format!("{f_b}{f_c}{f_d}{f_a}")).unwrap();
        std::fs::write(
            &prefixed_four_file,
            format!("{prefix_1593}{p_b}{p_d}{p_c}{p_a}"),
        )
        .unwrap();
        std::fs::write(&above_16384_file, format!("{s16_b}{s16_d}{s16_c}{s16_a}")).unwrap();
        std::fs::write(&large_four_file, format!("{l_b}{l_d}{l_c}{l_a}")).unwrap();
        std::fs::write(
            &four_65536_file,
            format!("{c65536_b}{c65536_d}{c65536_c}{c65536_a}"),
        )
        .unwrap();
        std::fs::write(
            &four_65538_file,
            format!("{c65538_b}{c65538_d}{c65538_c}{c65538_a}"),
        )
        .unwrap();

        let summary = base.summary(repo, &exclusions).await.unwrap();
        let after = Snapshot::capture_stored(repo, &storage, &exclusions)
            .await
            .unwrap();
        let frozen_summary = base
            .materialized()
            .unwrap()
            .compare_loaded(&after.materialized().unwrap())
            .await
            .unwrap();
        assert_eq!(summary.entries.len(), 8);
        assert_eq!(frozen_summary.entries.len(), 8);

        for (name, exact_expected) in [
            ("swapped.txt", Some(3_020u32)),
            ("four_blocks_bdca.txt", Some(2_500u32)),
            ("four_blocks_bcda.txt", Some(1_500u32)),
            ("prefixed_four_blocks_bdca.txt", Some(3_600u32)),
            ("above_middle_snake_16386.txt", None),
            ("large_four_blocks_bdca.txt", None),
            ("four_blocks_65536.txt", None),
            ("four_blocks_65538.txt", None),
        ] {
            let entry = summary
                .entries
                .iter()
                .find(|e| e.path == name)
                .expect("summary entry present");
            let frozen_entry = frozen_summary
                .entries
                .iter()
                .find(|e| e.path == name)
                .expect("frozen summary entry present");
            if let Some(expected) = exact_expected {
                assert_eq!(entry.added, Some(expected), "{name} added");
                assert_eq!(entry.removed, Some(expected), "{name} removed");
            }
            let (patch, truncated) = base.patch(repo, name, &exclusions).await.unwrap();
            assert!(!truncated, "{name} patch should fit preview budget");
            let patch_added = patch
                .lines()
                .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
                .count() as u32;
            let patch_removed = patch
                .lines()
                .filter(|l| l.starts_with('-') && !l.starts_with("---"))
                .count() as u32;
            assert!(
                patch_added > 0 && patch_removed > 0,
                "{name} non-empty patch"
            );
            assert_eq!(
                entry.added,
                Some(patch_added),
                "{name} live summary vs patch +"
            );
            assert_eq!(
                entry.removed,
                Some(patch_removed),
                "{name} live summary vs patch -"
            );
            assert_eq!(
                frozen_entry.added,
                Some(patch_added),
                "{name} frozen summary vs patch +"
            );
            assert_eq!(
                frozen_entry.removed,
                Some(patch_removed),
                "{name} frozen summary vs patch -"
            );
        }
    }

    #[tokio::test]
    async fn parallel_capture_and_summary_are_deterministic_with_large_file_cache_hits() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let storage = snapshot_storage::prepare(&state.path().join("objects")).unwrap();
        let repo = dir.path();

        for i in 0..32usize {
            let subdir = repo.join(format!("pkg_{:02}/nested", i % 4));
            std::fs::create_dir_all(&subdir).unwrap();
            let path = subdir.join(format!("file_{i:02}.txt"));
            let body = if i == 0 {
                // Exceeds LARGE_FILE_CACHE_THRESHOLD (256 KiB) to exercise read-only hash cache hits.
                "cached-large-line\n".repeat(20_000)
            } else {
                format!("line-a-{i}\nline-b-{i}\n")
            };
            std::fs::write(&path, body).unwrap();
        }
        let exclusions = ManagedRecoveryExclusions::empty();
        let first = Snapshot::capture_stored(repo, &storage, &exclusions)
            .await
            .unwrap();
        let second = Snapshot::capture_stored_with_base(repo, &storage, Some(&first), &exclusions)
            .await
            .unwrap();
        let first_loaded = first.materialized().unwrap();
        let second_loaded = second.materialized().unwrap();
        assert_eq!(first_loaded.files.len(), 32);
        assert!(!first_loaded.truncated);
        assert!(
            first_loaded.files == second_loaded.files,
            "parallel capture must produce identical file contents"
        );
        assert_eq!(first_loaded.modes, second_loaded.modes);

        std::fs::write(repo.join("pkg_01/nested/file_01.txt"), "changed\n").unwrap();
        std::fs::remove_file(repo.join("pkg_02/nested/file_02.txt")).unwrap();
        std::fs::write(repo.join("pkg_03/nested/added.txt"), "new-line\n").unwrap();

        let summary = second.summary(repo, &exclusions).await.unwrap();
        assert!(!summary.truncated);
        let paths: Vec<(&str, &str)> = summary
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.status.as_str()))
            .collect();
        assert_eq!(
            paths,
            vec![
                ("pkg_01/nested/file_01.txt", "M"),
                ("pkg_02/nested/file_02.txt", "D"),
                ("pkg_03/nested/added.txt", "A"),
            ]
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                repo.join("pkg_00/nested/file_00.txt"),
                repo.join("link.txt"),
            )
            .unwrap();
            let with_symlink = Snapshot::capture_stored(repo, &storage, &exclusions)
                .await
                .unwrap()
                .materialized()
                .unwrap();
            assert!(with_symlink.truncated);
            assert!(!with_symlink.files.contains_key("link.txt"));
        }
    }

    #[tokio::test]
    async fn parallel_scan_detects_stall_and_completes_when_progress_continues() {
        // Continuous progress across items longer than stall_timeout must succeed.
        // Keep per-heartbeat sleep << stall_timeout so shared CI VM scheduling jitter
        // cannot trigger false stalls while total elapsed duration still exceeds stall_timeout.
        let ok = run_parallel_scan(
            10,
            ParallelScanConfig {
                workers: 2,
                stall_timeout: Duration::from_millis(750),
                total_cap: Duration::from_secs(10),
                external_cancel: None,
                label: "test_progress",
                timeout_message: "total cap exceeded",
                stall_message: "stalled without progress",
            },
            |idx, _dirs, _cancel, on_progress| {
                on_progress();
                for _ in 0..5 {
                    std::thread::sleep(Duration::from_millis(35));
                    on_progress();
                }
                Ok(idx * 10)
            },
        )
        .await
        .unwrap();
        assert_eq!(ok, vec![0, 10, 20, 30, 40, 50, 60, 70, 80, 90]);

        // A worker that stalls without heartbeat past stall_timeout must fail with stall_message.
        let err = run_parallel_scan(
            2,
            ParallelScanConfig {
                workers: 2,
                stall_timeout: Duration::from_millis(100),
                total_cap: Duration::from_secs(5),
                external_cancel: None,
                label: "test_stall",
                timeout_message: "total cap exceeded",
                stall_message: "stalled without progress",
            },
            |_idx, _dirs, cancel, _on_progress| {
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !cancel.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("stalled without progress"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn cancelable_snapshot_capture_aborts_immediately_on_external_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let storage = snapshot_storage::prepare(&state.path().join("objects")).unwrap();
        for i in 0..8usize {
            std::fs::write(dir.path().join(format!("f_{i}.txt")), "hello\n").unwrap();
        }
        let cancel = Arc::new(AtomicBool::new(true));
        let err = Snapshot::capture_stored_with_base_cancelable(
            dir.path(),
            &storage,
            None,
            &ManagedRecoveryExclusions::empty(),
            Some(cancel),
        )
        .await
        .err()
        .expect("pre-cancelled snapshot should fail");
        assert!(
            err.chain().any(|cause| cause.is::<SnapshotCancelled>()),
            "expected SnapshotCancelled in error chain, got: {err:#}"
        );
    }

    #[tokio::test]
    async fn parallel_scan_preserves_real_worker_error_over_sibling_cancellation() {
        // Worker 0 (first in handle collection order) handles idx 0 slowly, while worker 1
        // immediately errors on idx 1 and sets the shared internal cancel flag. Collecting
        // handles in spawn order sees worker 0's SnapshotCancelled first, yet run_parallel_scan
        // must surface worker 1's real I/O error rather than misreporting caller cancellation.
        let err = run_parallel_scan(
            4,
            ParallelScanConfig {
                workers: 2,
                stall_timeout: Duration::from_secs(5),
                total_cap: Duration::from_secs(5),
                external_cancel: None,
                label: "test_real_error_priority",
                timeout_message: "total cap exceeded",
                stall_message: "stalled without progress",
            },
            |idx, _dirs, cancel, _on_progress| {
                if idx == 1 {
                    anyhow::bail!("simulated unreadable file permission denied");
                }
                let deadline = std::time::Instant::now() + Duration::from_millis(500);
                while !cancel.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(SnapshotCancelled.into());
                }
                Ok(idx)
            },
        )
        .await
        .unwrap_err();
        assert!(
            !err.chain().any(|cause| cause.is::<SnapshotCancelled>()),
            "sibling cancellation must never mask a real worker I/O error: {err:#}"
        );
        assert!(
            err.to_string()
                .contains("simulated unreadable file permission denied"),
            "unexpected error: {err:#}"
        );
    }
}
