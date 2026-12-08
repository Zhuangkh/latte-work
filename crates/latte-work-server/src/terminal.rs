//! Host-owned terminals. Registry, bounded output, CWD tracking and close
//! confirmation are shared across Unix PTY and Windows ConPTY backends.
#[cfg(unix)]
#[path = "terminal/unix.rs"]
mod backend;
#[cfg(windows)]
#[path = "terminal/windows.rs"]
mod backend;
#[cfg(any(unix, test))]
#[path = "terminal/drain.rs"]
mod drain;
use anyhow::{Context, Result, bail};
use latte_work_protocol::{Response, TerminalInfo};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

pub const SUPPORTED: bool = true;
const MAX_TERMINALS: usize = 16;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const READ_LIMIT: usize = 64 * 1024;
const INPUT_LIMIT: usize = 16 * 1024;
const INPUT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Terminals {
    entries: HashMap<String, Arc<Terminal>>,
}
pub type SharedTerminals = Arc<Mutex<Terminals>>;

struct Terminal {
    info: TerminalInfo,
    output: Arc<Mutex<Output>>,
    backend: Backend,
}

#[derive(Clone)]
struct Backend {
    title: String,
    commands: mpsc::Sender<Command>,
    closing: watch::Sender<bool>,
    state: watch::Receiver<State>,
    live_cwd: Arc<Mutex<Option<String>>>,
    idle: backend::IdleProbe,
}

#[derive(Clone, Default)]
struct State {
    ready: bool,
    exited: bool,
    exit_code: Option<u32>,
    cleaned: bool,
    error: Option<String>,
}

enum Operation {
    Write { data: Vec<u8>, only_if_idle: bool },
    Resize(u16, u16),
}

#[derive(Clone, Debug)]
enum CommandError {
    ForegroundBusy,
    #[cfg(unix)]
    Fatal(String),
}

struct Command {
    operation: Operation,
    reply: oneshot::Sender<Result<(), CommandError>>,
}

#[derive(Default)]
struct Output {
    bytes: VecDeque<u8>,
    end: u64,
    eof: bool,
}

impl Output {
    fn append(&mut self, bytes: &[u8]) {
        self.end += bytes.len() as u64;
        self.bytes.extend(bytes);
        self.bytes
            .drain(..self.bytes.len().saturating_sub(OUTPUT_LIMIT));
    }
    fn read(&self, after: f64) -> Result<(Vec<u8>, f64, bool, bool)> {
        if !after.is_finite() || after < 0.0 || after.fract() != 0.0 || after > self.end as f64 {
            bail!("无效的终端输出游标");
        }
        let start = self.end - self.bytes.len() as u64;
        let offset = (after as u64).max(start);
        let data: Vec<_> = self
            .bytes
            .iter()
            .skip((offset - start) as usize)
            .take(READ_LIMIT)
            .copied()
            .collect();
        let next = offset + data.len() as u64;
        Ok((data, next as f64, next < self.end, (after as u64) < start))
    }
}
fn size(cols: u16, rows: u16) -> Result<()> {
    if !(2..=500).contains(&cols) || !(1..=300).contains(&rows) {
        bail!("终端尺寸超出范围");
    }
    Ok(())
}

/// Format a canonical host path for UI/protocol display (strips Windows `\\?\`
/// verbatim disk prefixes while preserving native separators).
pub fn display_path(path: &Path) -> String {
    backend::display_path(path)
}

#[cfg(windows)]
fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn normalize_cwd(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    #[cfg(not(windows))]
    let stripped = trimmed;
    #[cfg(windows)]
    if is_windows_drive_path(stripped) {
        let normalized = stripped.replace('/', "\\");
        let clean = if normalized.len() > 3 {
            normalized.trim_end_matches('\\')
        } else {
            &normalized
        };
        return Some(clean.to_owned());
    }
    if !stripped.starts_with('/') {
        return None;
    }
    let clean = if stripped.len() > 1 {
        stripped.trim_end_matches('/')
    } else {
        stripped
    };
    Some(clean.to_owned())
}

fn percent_decode_path(encoded: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        if encoded[i] == b'%'
            && i + 2 < encoded.len()
            && let (Some(hi), Some(lo)) = (
                (encoded[i + 1] as char).to_digit(16),
                (encoded[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(encoded[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Extract the latest per-terminal prompt state (`\x1b]777;latte-state;<nonce>;(idle|busy)\x07`)
/// from a PTY byte stream while preserving split escape prefixes across read chunks.
#[cfg(any(unix, test))]
fn extract_latte_prompt_state(tail: &mut Vec<u8>, chunk: &[u8], nonce: &str) -> Option<bool> {
    if nonce.is_empty() {
        return None;
    }
    let prefix = format!("\x1b]777;latte-state;{nonce};");
    let prefix_bytes = prefix.as_bytes();
    const MAX_STATE_OSC_LEN: usize = 160;

    let combined: Vec<u8> = if tail.is_empty() {
        chunk.to_vec()
    } else {
        let mut buf = std::mem::take(tail);
        buf.extend_from_slice(chunk);
        buf
    };

    let mut latest = None;
    let mut cursor = 0;
    while cursor < combined.len() {
        let Some(rel_start) = combined[cursor..]
            .windows(prefix_bytes.len())
            .position(|w| w == prefix_bytes)
        else {
            break;
        };
        let osc_start = cursor + rel_start;
        let payload_start = osc_start + prefix_bytes.len();
        let rest = &combined[payload_start..];
        let mut term_pos = None;
        let mut term_len = 0;
        for idx in 0..rest.len() {
            if rest[idx] == 0x07 {
                term_pos = Some(idx);
                term_len = 1;
                break;
            }
            if rest[idx] == 0x1b && idx + 1 < rest.len() && rest[idx + 1] == b'\\' {
                term_pos = Some(idx);
                term_len = 2;
                break;
            }
        }
        if let Some(end_rel) = term_pos {
            match &rest[..end_rel] {
                b"idle" => latest = Some(true),
                b"busy" => latest = Some(false),
                _ => {}
            }
            cursor = payload_start + end_rel + term_len;
        } else {
            if combined.len() - osc_start <= MAX_STATE_OSC_LEN {
                tail.extend_from_slice(&combined[osc_start..]);
            }
            return latest;
        }
    }

    let max_prefix = (prefix_bytes.len() - 1).min(combined.len());
    for len in (1..=max_prefix).rev() {
        if combined.ends_with(&prefix_bytes[..len]) {
            tail.extend_from_slice(&combined[combined.len() - len..]);
            break;
        }
    }
    latest
}

/// Extract the latest OSC 7 (`\x1b]7;file://host/path\x07` or `\x1b\\`) working
/// directory from a PTY byte stream, keeping any incomplete trailing OSC 7 prefix
/// (bounded to 512 bytes) in `tail` across read chunks.
fn extract_osc7_cwd(tail: &mut Vec<u8>, chunk: &[u8]) -> Option<String> {
    const PREFIX: &[u8] = b"\x1b]7;file://";
    const MAX_OSC_LEN: usize = 512;

    let combined: Vec<u8> = if tail.is_empty() {
        chunk.to_vec()
    } else {
        let mut buf = std::mem::take(tail);
        buf.extend_from_slice(chunk);
        buf
    };

    let mut latest = None;
    let mut cursor = 0;
    while cursor < combined.len() {
        let Some(rel_start) = combined[cursor..]
            .windows(PREFIX.len())
            .position(|w| w == PREFIX)
        else {
            break;
        };
        let osc_start = cursor + rel_start;
        let payload_start = osc_start + PREFIX.len();
        let rest = &combined[payload_start..];
        let mut term_pos = None;
        let mut term_len = 0;
        for idx in 0..rest.len() {
            if rest[idx] == 0x07 {
                term_pos = Some(idx);
                term_len = 1;
                break;
            }
            if rest[idx] == 0x1b && idx + 1 < rest.len() && rest[idx + 1] == b'\\' {
                term_pos = Some(idx);
                term_len = 2;
                break;
            }
        }
        if let Some(end_rel) = term_pos {
            let uri_rest = &rest[..end_rel];
            if let Some(slash_idx) = uri_rest.iter().position(|&b| b == b'/')
                && let Some(decoded) = percent_decode_path(&uri_rest[slash_idx..])
            {
                #[cfg(not(windows))]
                let candidate = &decoded;
                #[cfg(windows)]
                let candidate = decoded
                    .strip_prefix('/')
                    .filter(|rest| is_windows_drive_path(rest))
                    .unwrap_or(&decoded);
                if let Some(clean) = normalize_cwd(candidate) {
                    latest = Some(clean);
                }
            }
            cursor = payload_start + end_rel + term_len;
        } else {
            if combined.len() - osc_start <= MAX_OSC_LEN {
                tail.extend_from_slice(&combined[osc_start..]);
            }
            return latest;
        }
    }

    // Preserve a partial `\x1b]7;file://` prefix split right at the end of `combined`.
    let max_prefix = (PREFIX.len() - 1).min(combined.len());
    for len in (1..=max_prefix).rev() {
        if combined.ends_with(&PREFIX[..len]) {
            tail.extend_from_slice(&combined[combined.len() - len..]);
            break;
        }
    }
    latest
}

/// Extract the latest Windows Terminal OSC 9;9 (`\x1b]9;9;C:\path\x07` or `\x1b\\`)
/// working directory sequence across chunk boundaries.
#[cfg(any(windows, test))]
fn extract_osc9_9_cwd(tail: &mut Vec<u8>, chunk: &[u8]) -> Option<String> {
    const PREFIX: &[u8] = b"\x1b]9;9;";
    const MAX_OSC_LEN: usize = 512;

    let combined: Vec<u8> = if tail.is_empty() {
        chunk.to_vec()
    } else {
        let mut buf = std::mem::take(tail);
        buf.extend_from_slice(chunk);
        buf
    };

    let mut latest = None;
    let mut cursor = 0;
    while cursor < combined.len() {
        let Some(rel_start) = combined[cursor..]
            .windows(PREFIX.len())
            .position(|w| w == PREFIX)
        else {
            break;
        };
        let osc_start = cursor + rel_start;
        let payload_start = osc_start + PREFIX.len();
        let rest = &combined[payload_start..];
        let mut term_pos = None;
        let mut term_len = 0;
        for idx in 0..rest.len() {
            if rest[idx] == 0x07 {
                term_pos = Some(idx);
                term_len = 1;
                break;
            }
            if rest[idx] == 0x1b && idx + 1 < rest.len() && rest[idx + 1] == b'\\' {
                term_pos = Some(idx);
                term_len = 2;
                break;
            }
        }
        if let Some(end_rel) = term_pos {
            if let Ok(raw) = std::str::from_utf8(&rest[..end_rel])
                && let Some(clean) = normalize_cwd(raw)
            {
                latest = Some(clean);
            }
            cursor = payload_start + end_rel + term_len;
        } else {
            if combined.len() - osc_start <= MAX_OSC_LEN {
                tail.extend_from_slice(&combined[osc_start..]);
            }
            return latest;
        }
    }

    let max_prefix = (PREFIX.len() - 1).min(combined.len());
    for len in (1..=max_prefix).rev() {
        if combined.ends_with(&PREFIX[..len]) {
            tail.extend_from_slice(&combined[combined.len() - len..]);
            break;
        }
    }
    latest
}

#[cfg(any(target_os = "macos", test))]
fn parse_lsof_cwd(out: &str) -> Option<String> {
    let mut saw_cwd_fd = false;
    for line in out.lines() {
        if line == "fcwd" {
            saw_cwd_fd = true;
        } else if saw_cwd_fd && let Some(path) = line.strip_prefix('n') {
            return normalize_cwd(path);
        }
    }
    None
}

#[cfg(any(unix, test))]
fn normalize_shell_comm(raw: &str) -> &str {
    raw.trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('-')
}

#[cfg(any(unix, test))]
fn comm_matches(expected: &str, actual: &str) -> bool {
    fn prefix15(s: &str) -> &str {
        if s.len() <= 15 {
            return s;
        }
        let mut end = 15;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }
    let e = prefix15(normalize_shell_comm(expected));
    let a = prefix15(normalize_shell_comm(actual));
    !e.is_empty() && e == a
}

#[cfg(any(target_os = "macos", test))]
fn split_ws_once(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let idx = s.find(char::is_whitespace)?;
    Some((&s[..idx], s[idx..].trim_start()))
}

#[cfg(any(target_os = "macos", test))]
fn parse_ps_group_solely_shell(
    out: &str,
    shell_pid: u32,
    expected_comm: Option<&str>,
) -> Option<(bool, String)> {
    let mut shell_comm = None;
    let mut has_other_member = false;
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (pid_s, rest) = split_ws_once(trimmed)?;
        let (pgid_s, rest) = split_ws_once(rest)?;
        let (state, comm) = split_ws_once(rest)?;
        let Ok(pid) = pid_s.parse::<u32>() else {
            continue;
        };
        let Ok(pgid) = pgid_s.parse::<u32>() else {
            continue;
        };
        if pgid != shell_pid || state.starts_with('Z') {
            continue;
        }
        if pid == shell_pid {
            shell_comm = Some(normalize_shell_comm(comm).to_owned());
        } else {
            has_other_member = true;
        }
    }
    let actual_comm = shell_comm.filter(|c| !c.is_empty())?;
    let same_shell = expected_comm.is_none_or(|exp| comm_matches(exp, &actual_comm));
    Some((same_shell && !has_other_member, actual_comm))
}

#[cfg(any(unix, test))]
fn evaluate_shell_idle(
    shell_pid: u32,
    leader_pgid: i32,
    require_raw_prompt: bool,
    raw_line_editor: Option<bool>,
    integration_seen: bool,
    prompt_idle: bool,
    sole_shell: Option<bool>,
) -> Option<bool> {
    if leader_pgid != shell_pid as i32 {
        return Some(false);
    }
    if sole_shell == Some(false) {
        return Some(false);
    }
    if require_raw_prompt && raw_line_editor == Some(false) {
        return Some(false);
    }
    if integration_seen && !prompt_idle {
        return Some(false);
    }
    // Positive idle confirmation (`Some(true)`) always requires verified `PS1`
    // prompt integration (`integration_seen && prompt_idle`). If user startup
    // files overwrote `PROMPT_COMMAND` / `PS1` hooks (`!integration_seen`), kernel
    // `termios` and `pgid` alone cannot distinguish `PS1` from `read -e` or `PS2`
    // continuations, so return `None` (`foreground_busy: None`) to fail closed and
    // open a new terminal tab rather than risking input corruption.
    if !integration_seen || !prompt_idle {
        return None;
    }
    if require_raw_prompt && raw_line_editor != Some(true) {
        return None;
    }
    match sole_shell {
        Some(true) => Some(true),
        Some(false) => Some(false),
        None => (raw_line_editor == Some(true)).then_some(true),
    }
}

impl Terminal {
    fn snapshot(&self, live_verify: bool) -> Result<TerminalInfo> {
        let state = self.backend.state.borrow();
        let mut info = self.info.clone();
        let exited = state.exited
            && state.cleaned
            && self
                .output
                .lock()
                .map_err(|_| anyhow::anyhow!("终端输出锁异常"))?
                .eof;
        info.exited = exited;
        info.exit_code = state.exit_code;
        if let Ok(guard) = self.backend.live_cwd.lock()
            && let Some(cwd) = guard.as_ref()
        {
            info.cwd = Some(cwd.clone());
        }
        info.foreground_busy = if !exited && !*self.backend.closing.borrow() {
            self.backend
                .idle
                .confirm_idle(live_verify)
                .map(|idle| !idle)
        } else {
            None
        };
        Ok(info)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.backend.closing.send(true);
    }
}

impl Terminals {
    pub fn is_open(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|t| {
            let s = t.backend.state.borrow();
            !s.cleaned || !s.exited
        })
    }
    pub fn has_open_for_project(&self, project_id: &str) -> bool {
        self.entries
            .values()
            .any(|t| t.info.project_id == project_id && self.is_open(&t.info.id))
    }
    pub fn purge_exited_for_project(&mut self, project_id: &str) -> Vec<String> {
        let ids: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, t)| t.info.project_id == project_id && !self.is_open(&t.info.id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            self.entries.remove(id);
        }
        ids
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    fn get(&self, id: &str) -> Result<Arc<Terminal>> {
        self.entries
            .get(id)
            .cloned()
            .context("终端已关闭或 Host 已重启，请新建终端")
    }
    pub fn read(&self, id: &str, after: f64) -> Result<Response> {
        let t = self.get(id)?;
        let info = t.snapshot(false)?;
        let output = t
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("终端输出锁异常"))?;
        let (data, next, has_more, truncated) = output.read(after)?;
        if data.is_empty()
            && let Some(error) = &t.backend.state.borrow().error
        {
            bail!("{error}");
        }
        Ok(Response::TerminalOutput {
            terminal: info,
            data,
            data_base64: None,
            next,
            has_more,
            truncated,
        })
    }
}

pub async fn list(registry: &SharedTerminals, project_id: &str) -> Result<Response> {
    let entries: Vec<_> = registry
        .lock()
        .map_err(|_| anyhow::anyhow!("终端锁异常"))?
        .entries
        .values()
        .filter(|t| t.info.project_id == project_id)
        .cloned()
        .collect();
    tokio::task::spawn_blocking(move || {
        let mut terminals = entries
            .iter()
            .map(|t| t.snapshot(true))
            .collect::<Result<Vec<_>>>()?;
        terminals.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Response::Terminals { terminals })
    })
    .await?
}

pub async fn create(
    terminals: &SharedTerminals,
    project_id: String,
    project_path: &Path,
    preferred_cwd: Option<&Path>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<Response> {
    size(cols, rows)?;
    uuid::Uuid::parse_str(&id).context("无效的终端 ID")?;
    let terminal = {
        let mut registry = terminals
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        if let Some(existing) = registry.entries.get(&id) {
            if existing.info.project_id != project_id {
                bail!("终端 ID 已属于另一个项目");
            }
            if *existing.backend.closing.borrow() {
                bail!("终端正在关闭，请等待清理完成");
            }
            existing.clone()
        } else {
            if registry.entries.len() >= MAX_TERMINALS {
                bail!("此 Host 最多打开 16 个终端，请先关闭不使用的终端");
            }
            let project_root = project_path.canonicalize().context("项目目录不存在")?;
            if !project_root.is_dir() {
                bail!("项目路径不是目录");
            }
            let cwd = preferred_cwd
                .and_then(|dir| dir.canonicalize().ok())
                .filter(|dir| dir.is_dir())
                .unwrap_or(project_root);
            let cwd_display = display_path(&cwd);
            let output = Arc::new(Mutex::new(Output::default()));
            let live_cwd = Arc::new(Mutex::new(Some(cwd_display.clone())));
            let backend = backend::spawn(&cwd, cols, rows, output.clone(), live_cwd.clone())?;
            let terminal = Arc::new(Terminal {
                info: TerminalInfo {
                    id: id.clone(),
                    project_id,
                    title: backend.title.clone(),
                    cwd: Some(cwd_display),
                    exited: false,
                    exit_code: None,
                    foreground_busy: None,
                },
                output,
                backend,
            });
            registry.entries.insert(id.clone(), terminal.clone());
            terminal
        }
    };
    let mut state = terminal.backend.state.clone();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = state.borrow().clone();
            if let Some(error) = current.error {
                bail!("{error}");
            }
            if current.ready {
                return terminal.snapshot(false);
            }
            state.changed().await.context("终端启动中断")?;
        }
    })
    .await;
    match result {
        Ok(Ok(terminal)) => Ok(Response::Terminal { terminal }),
        other => {
            let _ = terminal.backend.closing.send(true);
            // Cleanup continues in its backend even if this caller disconnects.
            let _ = close(terminals, &id).await;
            bail!("无法启动终端：{other:?}");
        }
    }
}

/// Terminate and reap all open and recently-closed terminal shells before daemon exit.
pub async fn drain_closing(terminals: &SharedTerminals, timeout: Duration) -> Result<()> {
    match tokio::time::timeout(timeout, close_all(terminals)).await {
        Ok(result) => result,
        Err(_) => Ok(()),
    }
}

async fn operation(
    terminals: &SharedTerminals,
    id: &str,
    operation: Operation,
) -> Result<Response> {
    let t = terminals
        .lock()
        .map_err(|_| anyhow::anyhow!("终端锁异常"))?
        .get(id)?;
    {
        let state = t.backend.state.borrow();
        if let Some(error) = &state.error {
            bail!("{error}");
        }
        if !state.ready || state.exited || *t.backend.closing.borrow() {
            bail!("终端已退出或正在关闭");
        }
    }
    let (reply, receive) = oneshot::channel();
    t.backend
        .commands
        .try_send(Command { operation, reply })
        .map_err(|_| anyhow::anyhow!("终端输入队列已满或已关闭；输入未发送"))?;
    match tokio::time::timeout(INPUT_TIMEOUT, receive).await {
        Ok(Ok(Ok(()))) => Ok(Response::Ok),
        Ok(Ok(Err(CommandError::ForegroundBusy))) => {
            bail!("TERMINAL_FOREGROUND_BUSY: 终端当前正在运行前台程序")
        }
        #[cfg(unix)]
        Ok(Ok(Err(CommandError::Fatal(reason)))) => {
            let _ = t.backend.closing.send(true);
            bail!("终端操作失败或超时，已请求停止终端；输入可能部分送达，请勿自动重试：{reason}");
        }
        result => {
            let _ = t.backend.closing.send(true);
            bail!("终端操作失败或超时，已请求停止终端；输入可能部分送达，请勿自动重试：{result:?}");
        }
    }
}

pub async fn write(
    terminals: &SharedTerminals,
    id: &str,
    data: Vec<u8>,
    only_if_idle: bool,
) -> Result<Response> {
    if data.is_empty() || data.len() > INPUT_LIMIT {
        bail!("终端输入必须为 1–16384 字节");
    }
    operation(terminals, id, Operation::Write { data, only_if_idle }).await
}

pub async fn resize(
    terminals: &SharedTerminals,
    id: &str,
    cols: u16,
    rows: u16,
) -> Result<Response> {
    size(cols, rows)?;
    operation(terminals, id, Operation::Resize(cols, rows)).await
}

pub async fn close(terminals: &SharedTerminals, id: &str) -> Result<Response> {
    let t = {
        let registry = terminals
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        let Some(t) = registry.entries.get(id) else {
            return Ok(Response::Ok);
        };
        t.clone()
    };
    let mut state = t.backend.state.clone();
    let _ = t.backend.closing.send(true);
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if state.borrow().cleaned {
                return Ok::<_, anyhow::Error>(());
            }
            state
                .changed()
                .await
                .context("终端监督已结束，但未确认清理")?;
        }
    })
    .await
    .context("终端清理未确认，请重试关闭；资源归属仍保留")??;
    let mut registry = terminals
        .lock()
        .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
    if registry
        .entries
        .get(id)
        .is_some_and(|entry| Arc::ptr_eq(entry, &t))
    {
        registry.entries.remove(id);
    }
    Ok(Response::Ok)
}

pub async fn close_all(terminals: &SharedTerminals) -> Result<()> {
    let ids: Vec<_> = terminals
        .lock()
        .map_err(|_| anyhow::anyhow!("终端锁异常"))?
        .entries
        .keys()
        .cloned()
        .collect();
    let results = futures_util::future::join_all(ids.iter().map(|id| close(terminals, id))).await;
    for result in results {
        result?;
    }
    Ok(())
}

/// Called before constructing Tokio; helper stdin threads end with this process.
pub fn helper() -> Result<()> {
    backend::helper()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input_fixture() -> (
        SharedTerminals,
        mpsc::Receiver<Command>,
        watch::Receiver<bool>,
    ) {
        let terminals = SharedTerminals::default();
        let (commands, receive) = mpsc::channel(8);
        let (closing, close) = watch::channel(false);
        let (_state, current) = watch::channel(State {
            ready: true,
            ..State::default()
        });
        terminals.lock().unwrap().entries.insert(
            "input".into(),
            Arc::new(Terminal {
                info: TerminalInfo {
                    cwd: None,
                    id: "input".into(),
                    project_id: "project".into(),
                    title: "fixture".into(),
                    exited: false,
                    exit_code: None,
                    foreground_busy: None,
                },
                output: Arc::new(Mutex::new(Output::default())),
                backend: Backend {
                    title: "fixture".into(),
                    commands,
                    closing,
                    state: current,
                    live_cwd: Arc::new(Mutex::new(None)),
                    idle: backend::IdleProbe::disabled(),
                },
            }),
        );
        (terminals, receive, close)
    }

    #[tokio::test]
    async fn terminal_reads_final_output_before_reporting_failure() {
        let (terminals, _commands, _close) = input_fixture();
        let mut terminals = terminals.lock().unwrap();
        let terminal = Arc::get_mut(terminals.entries.get_mut("input").unwrap()).unwrap();
        let (_tx, rx) = watch::channel(State {
            exited: true,
            cleaned: true,
            error: Some("helper failed".into()),
            ..State::default()
        });
        terminal.backend.state = rx;
        {
            let mut out = terminal.output.lock().unwrap();
            out.append(b"last bytes");
            out.eof = true;
        }
        let Response::TerminalOutput {
            data,
            next,
            terminal,
            ..
        } = terminals.read("input", 0.0).unwrap()
        else {
            panic!("expected terminal output")
        };
        assert_eq!(data, b"last bytes");
        assert!(terminal.exited);
        assert_eq!(
            terminals.read("input", next).unwrap_err().to_string(),
            "helper failed"
        );
    }

    #[test]
    fn cwd_rejects_controls_and_uses_host_drive_syntax() {
        for raw in ["/a\nb", "/a\t", "\r/a", "/a\u{85}b"] {
            assert!(normalize_cwd(raw).is_none());
        }
        assert_eq!(
            normalize_cwd("C:/Work/"),
            cfg!(windows).then(|| r"C:\Work".to_owned())
        );
    }

    #[tokio::test]
    async fn full_input_queue_rejects_without_requesting_close_or_sending_more_input() {
        let (terminals, mut receive, close) = input_fixture();
        let terminal = terminals.lock().unwrap().get("input").unwrap();
        for _ in 0..8 {
            let (reply, _) = oneshot::channel();
            terminal
                .backend
                .commands
                .try_send(Command {
                    operation: Operation::Write {
                        data: vec![b'x'],
                        only_if_idle: false,
                    },
                    reply,
                })
                .ok()
                .unwrap();
        }
        let error = write(&terminals, "input", vec![b'y'], false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("输入未发送"));
        assert!(!*close.borrow());
        for _ in 0..8 {
            assert!(matches!(
                receive.try_recv().unwrap().operation,
                Operation::Write { data, only_if_idle: false } if data == b"x"
            ));
        }
        assert!(receive.try_recv().is_err());
    }

    #[tokio::test]
    async fn foreground_busy_rejection_keeps_terminal_open() {
        let (terminals, mut receive, close) = input_fixture();
        let terminals_for_req = terminals.clone();
        let request = tokio::spawn(async move {
            write(&terminals_for_req, "input", b"cd /\r".to_vec(), true).await
        });
        let command = receive.recv().await.unwrap();
        assert!(matches!(
            command.operation,
            Operation::Write {
                only_if_idle: true,
                ..
            }
        ));
        let _ = command.reply.send(Err(CommandError::ForegroundBusy));
        let error = request.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("TERMINAL_FOREGROUND_BUSY:"));
        assert!(!*close.borrow());
        drop(terminals);
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_input_requests_close_without_replaying_the_command() {
        let (terminals, mut receive, close) = input_fixture();
        let request =
            tokio::spawn(async move { write(&terminals, "input", vec![b'x'], false).await });
        let command = receive.recv().await.unwrap();
        tokio::time::advance(INPUT_TIMEOUT).await;
        let error = request.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("输入可能部分送达，请勿自动重试"));
        assert!(*close.borrow());
        assert!(command.reply.is_closed());
        assert!(receive.try_recv().is_err());
    }

    #[tokio::test]
    async fn cancelled_close_keeps_registry_until_cleanup_is_confirmed() {
        let terminals = SharedTerminals::default();
        let (commands, _commands) = mpsc::channel(8);
        let (closing, mut close_requested) = watch::channel(false);
        let (state, current) = watch::channel(State {
            ready: true,
            ..State::default()
        });
        terminals.lock().unwrap().entries.insert(
            "owned".into(),
            Arc::new(Terminal {
                info: TerminalInfo {
                    cwd: None,
                    id: "owned".into(),
                    project_id: "project".into(),
                    title: "fixture".into(),
                    exited: false,
                    exit_code: None,
                    foreground_busy: None,
                },
                output: Arc::new(Mutex::new(Output::default())),
                backend: Backend {
                    title: "fixture".into(),
                    commands,
                    closing,
                    state: current,
                    live_cwd: Arc::new(Mutex::new(None)),
                    idle: backend::IdleProbe::disabled(),
                },
            }),
        );
        let first = terminals.clone();
        let waiting = tokio::spawn(async move { close(&first, "owned").await });
        close_requested.changed().await.unwrap();
        waiting.abort();
        let _ = waiting.await;
        assert!(!terminals.lock().unwrap().is_empty());
        state.send_modify(|s| s.error = Some("cleanup not confirmed".into()));
        assert!(terminals.lock().unwrap().is_open("owned"));
        state.send_modify(|s| s.cleaned = true);
        close(&terminals, "owned").await.unwrap();
        assert!(terminals.lock().unwrap().is_empty());
    }

    #[test]
    fn ring_is_bounded_and_cursors_reveal_loss_without_splitting_text() {
        let mut output = Output::default();
        output.append(&vec![b'x'; OUTPUT_LIMIT + 7]);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        let (data, next, more, lost) = output.read(0.0).unwrap();
        assert_eq!(data.len(), READ_LIMIT);
        assert_eq!(next, (7 + READ_LIMIT) as f64);
        assert!(more && lost);
        for cursor in [-1.0, f64::NAN, 0.5, (OUTPUT_LIMIT + 8) as f64] {
            assert!(output.read(cursor).is_err());
        }
        assert!(size(0, 24).is_err());
        assert!(size(80, 301).is_err());
    }

    #[test]
    fn osc7_osc9_9_and_lsof_parsers_handle_posix_and_windows_paths() {
        let mut tail = Vec::new();
        assert_eq!(
            extract_osc7_cwd(&mut tail, b"hello \x1b]7;file://devbox.local/data00/my%20"),
            None
        );
        assert!(!tail.is_empty());
        assert_eq!(
            extract_osc7_cwd(&mut tail, b"proj/sub/\x07prompt$ "),
            Some("/data00/my proj/sub".to_owned())
        );
        assert!(tail.is_empty());
        assert_eq!(
            extract_osc7_cwd(&mut tail, b"\x1b]7;file:///tmp/logs\x1b\\"),
            Some("/tmp/logs".to_owned())
        );
        assert_eq!(
            extract_osc7_cwd(&mut tail, b"\x1b]7;file://HOST/C:/Users/my%20app/\x07"),
            Some(
                if cfg!(windows) {
                    r"C:\Users\my app"
                } else {
                    "/C:/Users/my app"
                }
                .to_owned()
            )
        );
        let mut osc9_tail = Vec::new();
        assert_eq!(
            extract_osc9_9_cwd(&mut osc9_tail, b"\x1b]9;9;C:\\Work\\Sub"),
            None
        );
        assert_eq!(
            extract_osc9_9_cwd(&mut osc9_tail, b"\\Dir\\\x07PS> "),
            cfg!(windows).then(|| r"C:\Work\Sub\Dir".to_owned())
        );
        assert_eq!(
            extract_osc9_9_cwd(&mut osc9_tail, b"\x1b]9;9;C:\\\x1b\\"),
            cfg!(windows).then(|| r"C:\".to_owned())
        );
        assert_eq!(
            parse_lsof_cwd("p1234\nfcwd\nn/Users/demo/project/\n"),
            Some("/Users/demo/project".to_owned())
        );
    }

    #[test]
    fn ps_group_parser_detects_exec_replacements_and_same_pgrp_children_while_ignoring_zombies() {
        assert_eq!(
            parse_ps_group_solely_shell("  1200  1200 Ss+  -zsh\n", 1200, Some("zsh")),
            Some((true, "zsh".to_owned()))
        );
        assert_eq!(
            parse_ps_group_solely_shell("  1200  1200 S+   /usr/bin/vim\n", 1200, Some("zsh")),
            Some((false, "vim".to_owned()))
        );
        assert_eq!(
            parse_ps_group_solely_shell(
                "  1200  1200 Ss   /bin/sh\n  1209  1200 S+   cat\n",
                1200,
                Some("sh")
            ),
            Some((false, "sh".to_owned()))
        );
        assert_eq!(
            parse_ps_group_solely_shell(
                "  1200  1200 Ss+  /bin/zsh\n  1215  1200 Z+   (git)\n",
                1200,
                Some("zsh")
            ),
            Some((true, "zsh".to_owned()))
        );
    }

    #[test]
    fn idle_evaluator_rejects_canonical_read_and_unsettled_prompt_states() {
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, true, Some(true)),
            Some(true)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(false), false, false, Some(true)),
            Some(false)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, false, Some(true)),
            Some(false)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), false, false, Some(true)),
            None
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, true, None),
            Some(true)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, false, None),
            Some(false)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), false, false, None),
            None
        );

        let mut tail = Vec::new();
        assert_eq!(
            extract_latte_prompt_state(&mut tail, b"\x1b]777;latte-state;abc123;id", "abc123"),
            None
        );
        assert_eq!(
            extract_latte_prompt_state(&mut tail, b"le\x07", "abc123"),
            Some(true)
        );
        assert_eq!(
            extract_latte_prompt_state(&mut tail, b"\x1b]777;latte-state;wrong;busy\x07", "abc123"),
            None
        );
        assert_eq!(
            extract_latte_prompt_state(
                &mut tail,
                b"\x1b]777;latte-state;abc123;busy\x07",
                "abc123"
            ),
            Some(false)
        );
    }
}
