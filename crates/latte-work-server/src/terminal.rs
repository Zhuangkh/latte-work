//! Host-owned interactive PTYs. Output is a bounded byte ring, never persisted.
use anyhow::{Context, Result, bail};
use filedescriptor::AsRawSocketDescriptor;
use latte_work_protocol::{Response, TerminalInfo};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

const MAX_TERMINALS: usize = 16;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const READ_LIMIT: usize = 64 * 1024;
const INPUT_LIMIT: usize = 16 * 1024;
#[derive(Default)]
pub struct Terminals {
    entries: HashMap<String, Terminal>,
    closing: Vec<Arc<Mutex<Control>>>,
}
pub type SharedTerminals = Arc<Mutex<Terminals>>;
struct PromptTracker {
    expected_comm: Option<String>,
    uses_line_editor: bool,
    observed_raw_prompt: AtomicBool,
    integration_seen: AtomicBool,
    prompt_idle: AtomicBool,
    same_pgrp_busy: AtomicBool,
    _shim_dir: Option<tempfile::TempDir>,
}
struct Terminal {
    info: TerminalInfo,
    tracker: Arc<PromptTracker>,
    live_cwd: Arc<Mutex<Option<String>>>,
    output: Arc<Mutex<Output>>,
    control: Arc<Mutex<Control>>,
    input: mpsc::Sender<Input>,
    stopped: Arc<AtomicBool>,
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
        let excess = self.bytes.len().saturating_sub(OUTPUT_LIMIT);
        self.bytes.drain(..excess);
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
struct Control {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    exited: bool,
    exit_code: Option<u32>,
    closing: Option<Instant>,
}
impl Control {
    fn stop(&mut self) {
        if self.exited {
            return;
        }
        if self.closing.is_some() {
            return;
        }
        self.closing = Some(Instant::now());
        self.stop_foreground();
    }
    fn stop_foreground(&self) {
        let pid = self.child.process_id().map(|p| p as i32);
        // Let the shell reap the foreground job before asking it to exit.
        if let Some(group) = self
            .master
            .process_group_leader()
            .filter(|p| *p > 1 && Some(*p) != pid)
        {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }
    fn advance_close(&self) {
        let Some(at) = self.closing else { return };
        // A just-started job can become foreground after close was requested.
        self.stop_foreground();
        if at.elapsed() < Duration::from_millis(100) {
            return;
        }
        if let Some(pid) = self.child.process_id().filter(|pid| *pid > 1) {
            let signal = if at.elapsed() < Duration::from_millis(500) {
                Signal::SIGHUP
            } else {
                // Enforce the whole-group deadline without blocking this supervisor
                // on portable-pty's per-child hangup grace period.
                Signal::SIGKILL
            };
            let _ = killpg(Pid::from_raw(pid as i32), signal);
        }
    }
    fn advance_close_for_shutdown(&mut self, force_kill: bool) -> bool {
        if self.exited {
            return true;
        }
        self.stop();
        self.stop_foreground();
        if let Some(pid) = self.child.process_id().filter(|pid| *pid > 1) {
            let signal = if force_kill
                || self
                    .closing
                    .is_some_and(|at| at.elapsed() >= Duration::from_millis(250))
            {
                Signal::SIGKILL
            } else {
                Signal::SIGHUP
            };
            let _ = killpg(Pid::from_raw(pid as i32), signal);
        }
        if force_kill {
            let _ = self.child.kill();
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.exited = true;
                self.exit_code = Some(status.exit_code());
                true
            }
            Ok(None) => false,
            Err(_) => {
                let _ = self.child.kill();
                self.exited = true;
                true
            }
        }
    }
}
#[derive(Debug)]
enum WriteError {
    ForegroundBusy,
    Fatal(String),
}
struct Input {
    data: Vec<u8>,
    only_if_idle: bool,
    reply: oneshot::Sender<Result<(), WriteError>>,
}
fn size(cols: u16, rows: u16) -> Result<PtySize> {
    if !(2..=500).contains(&cols) || !(1..=300).contains(&rows) {
        bail!("终端尺寸超出范围");
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}
fn normalize_cwd(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') || trimmed.contains('\0') {
        return None;
    }
    let clean = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/')
    } else {
        trimmed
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
                && let Some(clean) = normalize_cwd(&decoded)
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

#[cfg(target_os = "linux")]
fn query_process_cwd(pid: u32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    path.is_dir()
        .then(|| path.to_string_lossy())
        .and_then(|s| normalize_cwd(&s))
}

#[cfg(target_os = "macos")]
fn query_process_cwd(pid: u32) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(400);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return parse_lsof_cwd(&out);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(8));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn query_process_cwd(_pid: u32) -> Option<String> {
    None
}

fn normalize_shell_comm(raw: &str) -> &str {
    raw.trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('-')
}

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

#[cfg(target_os = "macos")]
fn inspect_shell_process_group(
    shell_pid: u32,
    expected_comm: Option<&str>,
) -> Option<(bool, String)> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/bin/ps")
        .args([
            "-g",
            &shell_pid.to_string(),
            "-o",
            "pid=,pgid=,state=,comm=",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return parse_ps_group_solely_shell(&out, shell_pid, expected_comm);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(6));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn inspect_shell_process_group(
    shell_pid: u32,
    expected_comm: Option<&str>,
) -> Option<(bool, String)> {
    let raw_comm = std::fs::read_to_string(format!("/proc/{shell_pid}/comm")).ok()?;
    let actual_comm = normalize_shell_comm(&raw_comm).to_owned();
    if actual_comm.is_empty() {
        return None;
    }
    if let Some(exp) = expected_comm
        && !comm_matches(exp, &actual_comm)
    {
        return Some((false, actual_comm));
    }
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == shell_pid {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some((_, after_comm)) = stat.rsplit_once(") ") else {
            continue;
        };
        let mut fields = after_comm.split_whitespace();
        let Some(state) = fields.next() else {
            continue;
        };
        let _ppid = fields.next();
        let Some(pgrp) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pgrp == shell_pid && !state.starts_with('Z') {
            return Some((false, actual_comm));
        }
    }
    Some((true, actual_comm))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_shell_process_group(
    _shell_pid: u32,
    _expected_comm: Option<&str>,
) -> Option<(bool, String)> {
    None
}

fn comm_uses_line_editor(comm: Option<&str>) -> bool {
    matches!(
        comm.map(normalize_shell_comm),
        Some("zsh" | "bash" | "fish" | "tcsh" | "csh")
    )
}

fn prepare_shell_command(
    cwd: &Path,
    nonce: &str,
) -> (CommandBuilder, Option<String>, Option<tempfile::TempDir>) {
    let probe = CommandBuilder::new_default_prog();
    let shell_path = probe.get_shell();
    let expected_comm =
        Some(normalize_shell_comm(&shell_path).to_owned()).filter(|s| !s.is_empty());

    match expected_comm.as_deref() {
        Some("zsh") => {
            if let Ok(shim_dir) = tempfile::tempdir() {
                let zshenv = "\
builtin typeset -g _latte_zdotdir=\"${LATTE_WORK_ORIG_ZDOTDIR:-}\"\n\
if [[ -n \"${LATTE_WORK_ORIG_ZDOTDIR+x}\" ]]; then ZDOTDIR=\"$LATTE_WORK_ORIG_ZDOTDIR\"; else unset ZDOTDIR; fi\n\
if [[ -r \"${ZDOTDIR:-$HOME}/.zshenv\" ]]; then builtin source \"${ZDOTDIR:-$HOME}/.zshenv\"; fi\n\
_latte_zdotdir=\"${ZDOTDIR:-}\"\n\
ZDOTDIR=\"$LATTE_WORK_SHIM_ZDOTDIR\"\n";
                let zprofile = "\
if [[ -n \"${_latte_zdotdir:-}\" ]]; then ZDOTDIR=\"$_latte_zdotdir\"; else unset ZDOTDIR; fi\n\
if [[ -r \"${ZDOTDIR:-$HOME}/.zprofile\" ]]; then builtin source \"${ZDOTDIR:-$HOME}/.zprofile\"; fi\n\
_latte_zdotdir=\"${ZDOTDIR:-}\"\n\
ZDOTDIR=\"$LATTE_WORK_SHIM_ZDOTDIR\"\n";
                let zshrc = format!(
                    "\
if [[ -n \"${{_latte_zdotdir:-}}\" ]]; then ZDOTDIR=\"$_latte_zdotdir\"; else unset ZDOTDIR; fi\n\
unset LATTE_WORK_ORIG_ZDOTDIR LATTE_WORK_SHIM_ZDOTDIR _latte_zdotdir\n\
if [[ -r \"${{ZDOTDIR:-$HOME}}/.zshrc\" ]]; then builtin source \"${{ZDOTDIR:-$HOME}}/.zshrc\"; fi\n\
__latte_precmd() {{\n\
  builtin printf '\\e]7;file://localhost%s\\a\\e]777;latte-state;{nonce};idle\\a' \"${{PWD//'%'/%25}}\" 2>/dev/null >/dev/tty || true\n\
  return 0\n\
}}\n\
__latte_preexec() {{\n\
  builtin printf '\\e]777;latte-state;{nonce};busy\\a' 2>/dev/null >/dev/tty || true\n\
}}\n\
precmd_functions+=(__latte_precmd)\n\
preexec_functions+=(__latte_preexec)\n"
                );
                if std::fs::write(shim_dir.path().join(".zshenv"), zshenv).is_ok()
                    && std::fs::write(shim_dir.path().join(".zprofile"), zprofile).is_ok()
                    && std::fs::write(shim_dir.path().join(".zshrc"), zshrc).is_ok()
                {
                    let mut cmd = CommandBuilder::new_default_prog();
                    cmd.cwd(cwd);
                    cmd.env("TERM", "xterm-256color");
                    cmd.env("COLORTERM", "truecolor");
                    if let Some(orig) = cmd.get_env("ZDOTDIR").map(std::ffi::OsStr::to_owned) {
                        cmd.env("LATTE_WORK_ORIG_ZDOTDIR", orig);
                    } else {
                        cmd.env_remove("LATTE_WORK_ORIG_ZDOTDIR");
                    }
                    cmd.env("LATTE_WORK_SHIM_ZDOTDIR", shim_dir.path());
                    cmd.env("ZDOTDIR", shim_dir.path());
                    return (cmd, expected_comm, Some(shim_dir));
                }
            }
        }
        Some("bash") => {
            // Preserve `CommandBuilder::new_default_prog()` so Bash launches with `argv[0] = "-bash"`
            // (`login_shell` on, reading `/etc/profile` + `~/.bash_profile`/`~/.bash_login`/`~/.profile`
            // and honoring `logout` / `~/.bash_logout`) while installing OSC prompt hooks via env.
            // On Bash < 4.4 (including macOS `/bin/bash` 3.2 where `PS0` does not exist), chain a
            // one-shot armed `DEBUG` trap via `declare -ft` and write OSC markers exclusively to
            // `/dev/tty` so redirected stdout/stderr files stay untouched and existing `DEBUG` hooks
            // continue to run with original `$BASH_COMMAND` and `$?`.
            if let Ok(shim_dir) = tempfile::tempdir() {
                let init_path = shim_dir.path().join("bash_init.sh");
                let quoted_init =
                    format!("'{}'", init_path.to_string_lossy().replace('\'', "'\\''"));
                let mut cmd = CommandBuilder::new_default_prog();
                cmd.cwd(cwd);
                cmd.env("TERM", "xterm-256color");
                cmd.env("COLORTERM", "truecolor");
                let mut unexport = Vec::new();
                let orig_prompt = cmd
                    .get_env("PROMPT_COMMAND")
                    .and_then(std::ffi::OsStr::to_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if orig_prompt.is_none() {
                    unexport.push("PROMPT_COMMAND");
                }
                let orig_ps2 = cmd
                    .get_env("PS2")
                    .and_then(std::ffi::OsStr::to_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if orig_ps2.is_none() {
                    unexport.push("PS2");
                }
                let orig_ps0 = cmd
                    .get_env("PS0")
                    .and_then(std::ffi::OsStr::to_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if orig_ps0.is_none() {
                    unexport.push("PS0");
                }
                let unexport_line = if unexport.is_empty() {
                    String::new()
                } else {
                    format!("export -n {} 2>/dev/null || true\n", unexport.join(" "))
                };
                let bash_init = format!(
                    "\
__latte_saved_ec=$?\n\
__latte_init_done=1\n\
{unexport_line}\
__latte_extract_trap() {{\n\
  if [[ $# -ge 2 ]]; then\n\
    shift $(( $# - 2 ))\n\
    builtin printf '%s' \"${{1:-}}\"\n\
  fi\n\
}}\n\
__latte_restore_ec() {{\n\
  return \"${{1:-0}}\"\n\
}}\n\
__latte_noop() {{\n\
  return 0\n\
}}\n\
__latte_preprompt() {{\n\
  __latte_saved_ec=$?\n\
  __latte_armed=0\n\
  return \"$__latte_saved_ec\"\n\
}}\n\
__latte_debug() {{\n\
  if [[ -z \"${{COMP_LINE:-}}\" && \"${{__latte_armed:-0}}\" == \"1\" ]]; then\n\
    __latte_armed=0\n\
    builtin printf '\\e]777;latte-state;{nonce};busy\\a' 2>/dev/null >/dev/tty || true\n\
  fi\n\
  return 0\n\
}}\n\
__latte_sync_debug() {{\n\
  local __latte_trap_raw\n\
  __latte_trap_raw=\"$(builtin trap -p DEBUG)\"\n\
  case \"$__latte_trap_raw\" in\n\
    *\"__latte_debug\"*) ;;\n\
    \"\")\n\
      builtin trap 'if [[ \"${{FUNCNAME[0]:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != *\"__latte_init_done\"* ]]; then __latte_debug; fi' DEBUG\n\
      ;;\n\
    *)\n\
      local __latte_prev_dbg=\"\"\n\
      eval \"__latte_prev_dbg=\\$(__latte_extract_trap $__latte_trap_raw)\"\n\
      if [[ -n \"$__latte_prev_dbg\" ]]; then\n\
        builtin trap '__latte_dbg_ec=$?\n\
if [[ \"${{FUNCNAME[0]:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != *\"__latte_init_done\"* ]]; then\n\
  __latte_debug\n\
  __latte_restore_ec \"$__latte_dbg_ec\" && __latte_noop\n\
  '\"${{__latte_prev_dbg}}\"$'\\nfi' DEBUG\n\
      else\n\
        builtin trap 'if [[ \"${{FUNCNAME[0]:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != __latte_* && \"${{BASH_COMMAND:-}}\" != *\"__latte_init_done\"* ]]; then __latte_debug; fi' DEBUG\n\
      fi\n\
      ;;\n\
  esac\n\
  case \"$(builtin trap -p DEBUG)\" in *\"__latte_debug\"*) __latte_sync_ok=1 ;; *) __latte_sync_ok=0 ;; esac\n\
  return 0\n\
}}\n\
builtin declare -ft __latte_sync_debug 2>/dev/null || true\n\
__latte_prompt() {{\n\
  local __latte_ec=${{__latte_saved_ec:-$?}}\n\
  __latte_armed=0\n\
  unset __latte_saved_ec\n\
  case \"${{PS2:-}}\" in *\"latte-state;{nonce};busy\"*) ;; *) PS2=\"\\[\\e]777;latte-state;{nonce};busy\\a\\]${{PS2:-> }}\" ;; esac\n\
  case \"${{PS0:-}}\" in *\"latte-state;{nonce};busy\"*) ;; *) PS0=\"\\e]777;latte-state;{nonce};busy\\a${{PS0:-}}\" 2>/dev/null || true ;; esac\n\
  local __latte_ready=1\n\
  if [[ -z \"${{BASH_VERSINFO[0]:-}}\" || \"${{BASH_VERSINFO[0]}}\" -lt 4 || ( \"${{BASH_VERSINFO[0]}}\" -eq 4 && \"${{BASH_VERSINFO[1]:-0}}\" -lt 4 ) ]]; then\n\
    __latte_sync_debug\n\
    if [[ \"${{__latte_sync_ok:-0}}\" != \"1\" ]]; then\n\
      __latte_ready=0\n\
    fi\n\
  else\n\
    case \"${{PS0:-}}\" in *\"latte-state;{nonce};busy\"*) ;; *)\n\
      __latte_sync_debug\n\
      if [[ \"${{__latte_sync_ok:-0}}\" != \"1\" ]]; then\n\
        __latte_ready=0\n\
      fi\n\
      ;;\n\
    esac\n\
  fi\n\
  if [[ \"$__latte_ready\" == \"1\" ]]; then\n\
    if builtin printf '\\e]7;file://localhost%s\\a\\e]777;latte-state;{nonce};idle\\a' \"${{PWD//'%'/%25}}\" 2>/dev/null >/dev/tty; then\n\
      __latte_armed=1\n\
    fi\n\
  fi\n\
  return \"$__latte_ec\"\n\
}}\n\
builtin declare -ft __latte_prompt 2>/dev/null || true\n\
__latte_boot_finish() {{\n\
  local __latte_ec=${{__latte_saved_ec:-$?}}\n\
  unset -f __latte_boot_finish\n\
  case \"${{PROMPT_COMMAND:-}}\" in\n\
    *\"__latte_noop; fi\")\n\
      PROMPT_COMMAND=\"__latte_preprompt && __latte_noop; ${{PROMPT_COMMAND}}; __latte_prompt && __latte_noop\"\n\
      __latte_prompt && __latte_noop\n\
      ;;\n\
    *)\n\
      __latte_sync_debug\n\
      unset __latte_saved_ec\n\
      PROMPT_COMMAND=\"__latte_preprompt && __latte_noop; ${{PROMPT_COMMAND}}; __latte_prompt && __latte_noop\"\n\
      return \"$__latte_ec\"\n\
      ;;\n\
  esac\n\
}}\n\
builtin declare -ft __latte_boot_finish 2>/dev/null || true\n"
                );
                if std::fs::write(&init_path, bash_init).is_ok() {
                    let boot_guard = format!(
                        "if [[ -z \"${{__latte_init_done:-}}\" ]]; then . {quoted_init}; __latte_boot_finish && __latte_noop; else __latte_restore_ec \"${{__latte_saved_ec:-0}}\" && __latte_noop; fi"
                    );
                    let combined_prompt = match orig_prompt {
                        Some(existing) => format!("{existing}; {boot_guard}"),
                        None => boot_guard,
                    };
                    cmd.env("PROMPT_COMMAND", combined_prompt);
                    cmd.env(
                        "PS2",
                        format!(
                            "\\[\\e]777;latte-state;{nonce};busy\\a\\]{}",
                            orig_ps2.as_deref().unwrap_or("> ")
                        ),
                    );
                    cmd.env(
                        "PS0",
                        format!(
                            "\\e]777;latte-state;{nonce};busy\\a{}",
                            orig_ps0.as_deref().unwrap_or("")
                        ),
                    );
                    return (cmd, expected_comm, Some(shim_dir));
                }
            }
        }
        Some("sh" | "dash" | "ash" | "ksh") => {
            if let Ok(shim_dir) = tempfile::tempdir() {
                let shinit_path = shim_dir.path().join("shinit.sh");
                let shinit = format!(
                    "\
if [ -n \"${{LATTE_WORK_ORIG_ENV:-}}\" ] && [ -r \"$LATTE_WORK_ORIG_ENV\" ]; then . \"$LATTE_WORK_ORIG_ENV\"; fi\n\
if [ -n \"${{LATTE_WORK_ORIG_ENV+x}}\" ]; then ENV=\"$LATTE_WORK_ORIG_ENV\"; export ENV; else unset ENV; fi\n\
unset LATTE_WORK_ORIG_ENV\n\
if [ -n \"${{BASH_VERSION:-}}\" ]; then\n\
  __latte_sh_extract_trap() {{\n\
    if [ $# -ge 2 ]; then\n\
      shift $(( $# - 2 ))\n\
      builtin printf '%s' \"${{1:-}}\"\n\
    fi\n\
  }}\n\
  __latte_sh_restore_ec() {{\n\
    return \"${{1:-0}}\"\n\
  }}\n\
  __latte_sh_noop() {{\n\
    return 0\n\
  }}\n\
  __latte_sh_preprompt() {{\n\
    __latte_saved_ec=$?\n\
    __latte_armed=0\n\
    return \"$__latte_saved_ec\"\n\
  }}\n\
  __latte_sh_debug() {{\n\
    if [ -z \"${{COMP_LINE:-}}\" ] && [ \"${{__latte_armed:-0}}\" = \"1\" ]; then\n\
      __latte_armed=0\n\
      builtin printf '\\e]777;latte-state;{nonce};busy\\a' 2>/dev/null >/dev/tty || true\n\
    fi\n\
    return 0\n\
  }}\n\
  __latte_sh_sync_debug() {{\n\
    local __latte_trap_raw\n\
    __latte_trap_raw=\"$(builtin trap -p DEBUG)\"\n\
    case \"$__latte_trap_raw\" in\n\
      *\"__latte_sh_debug\"*) ;;\n\
      \"\")\n\
        builtin trap 'case \"${{FUNCNAME[0]:-}}\" in __latte_*) ;; *) case \"${{BASH_COMMAND:-}}\" in __latte_*) ;; *) __latte_sh_debug ;; esac ;; esac' DEBUG\n\
        ;;\n\
      *)\n\
        local __latte_prev_dbg=\"\"\n\
        eval \"__latte_prev_dbg=\\$(__latte_sh_extract_trap $__latte_trap_raw)\"\n\
        if [ -n \"$__latte_prev_dbg\" ]; then\n\
          builtin trap '__latte_dbg_ec=$?\n\
case \"${{FUNCNAME[0]:-}}\" in __latte_*) ;; *) case \"${{BASH_COMMAND:-}}\" in __latte_*) ;; *)\n\
  __latte_sh_debug\n\
  __latte_sh_restore_ec \"$__latte_dbg_ec\" && __latte_sh_noop\n\
  '\"${{__latte_prev_dbg}}\"$'\\n;; esac ;; esac' DEBUG\n\
        else\n\
          builtin trap 'case \"${{FUNCNAME[0]:-}}\" in __latte_*) ;; *) case \"${{BASH_COMMAND:-}}\" in __latte_*) ;; *) __latte_sh_debug ;; esac ;; esac' DEBUG\n\
        fi\n\
        ;;\n\
    esac\n\
    case \"$(builtin trap -p DEBUG)\" in *\"__latte_sh_debug\"*) __latte_sh_sync_ok=1 ;; *) __latte_sh_sync_ok=0 ;; esac\n\
    return 0\n\
  }}\n\
  builtin declare -ft __latte_sh_sync_debug 2>/dev/null || true\n\
  __latte_sh_prompt() {{\n\
    local __latte_ec=${{__latte_saved_ec:-$?}}\n\
    __latte_armed=0\n\
    unset __latte_saved_ec\n\
    __latte_sh_sync_debug\n\
    if [ \"${{__latte_sh_sync_ok:-0}}\" = \"1\" ]; then\n\
      if builtin printf '\\e]7;file://localhost%s\\a\\e]777;latte-state;{nonce};idle\\a' \"$PWD\" 2>/dev/null >/dev/tty; then\n\
        __latte_armed=1\n\
      fi\n\
    fi\n\
    return \"$__latte_ec\"\n\
  }}\n\
  builtin declare -ft __latte_sh_prompt 2>/dev/null || true\n\
  PROMPT_COMMAND=\"__latte_sh_preprompt && __latte_sh_noop${{PROMPT_COMMAND:+; $PROMPT_COMMAND}}; __latte_sh_prompt && __latte_sh_noop\"\n\
  PS2=\"\\[\\e]777;latte-state;{nonce};busy\\a\\]${{PS2:-> }}\"\n\
else\n\
  __latte_esc=$(printf '\\033')\n\
  __latte_bel=$(printf '\\007')\n\
  PS1=\"${{__latte_esc}}]777;latte-state;{nonce};idle${{__latte_bel}}${{PS1:-\\$ }}\"\n\
  PS2=\"${{__latte_esc}}]777;latte-state;{nonce};busy${{__latte_bel}}${{PS2:-> }}\"\n\
  unset __latte_esc __latte_bel\n\
fi\n"
                );
                if std::fs::write(&shinit_path, shinit).is_ok() {
                    let mut cmd = CommandBuilder::new_default_prog();
                    cmd.cwd(cwd);
                    cmd.env("TERM", "xterm-256color");
                    cmd.env("COLORTERM", "truecolor");
                    if let Some(orig) = cmd.get_env("ENV").map(std::ffi::OsStr::to_owned) {
                        cmd.env("LATTE_WORK_ORIG_ENV", orig);
                    } else {
                        cmd.env_remove("LATTE_WORK_ORIG_ENV");
                    }
                    cmd.env("ENV", &shinit_path);
                    return (cmd, expected_comm, Some(shim_dir));
                }
            }
        }
        _ => {}
    }

    let mut cmd = CommandBuilder::new_default_prog();
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    (cmd, expected_comm, None)
}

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

impl PromptTracker {
    fn confirm_idle(&self, control: &Control, live_process_check: bool) -> Option<bool> {
        if control.exited || control.closing.is_some() {
            return None;
        }
        let shell_pid = control.child.process_id().filter(|p| *p > 1)?;
        let leader = control
            .master
            .process_group_leader()
            .filter(|pgid| *pgid > 1)?;
        let raw_line_editor = control.master.get_termios().map(|t| {
            let mut has_icanon = false;
            let mut has_echo = false;
            for (name, _) in t.local_flags.iter_names() {
                if name == "ICANON" {
                    has_icanon = true;
                } else if name == "ECHO" {
                    has_echo = true;
                }
            }
            !has_icanon && !has_echo
        });
        if raw_line_editor == Some(true) && leader == shell_pid as i32 {
            self.observed_raw_prompt.store(true, Ordering::Relaxed);
        }
        let require_raw = self.uses_line_editor || self.observed_raw_prompt.load(Ordering::Relaxed);
        let integration_seen = self.integration_seen.load(Ordering::Acquire);
        let prompt_idle = self.prompt_idle.load(Ordering::Acquire);
        let sole_shell = if live_process_check {
            match inspect_shell_process_group(shell_pid, self.expected_comm.as_deref()) {
                Some((sole, _)) => {
                    self.same_pgrp_busy.store(!sole, Ordering::Relaxed);
                    Some(sole)
                }
                None => None,
            }
        } else if self.same_pgrp_busy.load(Ordering::Relaxed) {
            Some(false)
        } else if self.expected_comm.is_some() {
            Some(true)
        } else {
            None
        };
        evaluate_shell_idle(
            shell_pid,
            leader,
            require_raw,
            raw_line_editor,
            integration_seen,
            prompt_idle,
            sole_shell,
        )
    }
}

impl Terminal {
    fn snapshot(&self, live_verify: bool) -> Result<TerminalInfo> {
        let control = self
            .control
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        let mut info = self.info.clone();
        let exited = control.exited
            && self
                .output
                .lock()
                .map_err(|_| anyhow::anyhow!("终端输出锁异常"))?
                .eof;
        info.exited = exited;
        info.exit_code = control.exit_code;
        if let Ok(guard) = self.live_cwd.lock()
            && let Some(cwd) = guard.as_ref()
        {
            info.cwd = Some(cwd.clone());
        }
        info.foreground_busy = if !exited && control.closing.is_none() {
            self.tracker
                .confirm_idle(&control, live_verify)
                .map(|idle| !idle)
        } else {
            None
        };
        Ok(info)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Ok(mut control) = self.control.lock() {
            control.stop();
        }
    }
}
impl Terminals {
    pub fn is_open(&self, id: &str) -> bool {
        self.entries
            .get(id)
            .is_some_and(|t| t.control.lock().is_ok_and(|c| !c.exited))
    }
    pub fn has_open_for_project(&self, project_id: &str) -> bool {
        self.entries.values().any(|t| {
            t.info.project_id == project_id && t.control.lock().map_or(true, |c| !c.exited)
        })
    }
    pub fn purge_exited_for_project(&mut self, project_id: &str) -> Vec<String> {
        let ids: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, t)| {
                t.info.project_id == project_id && t.control.lock().is_ok_and(|c| c.exited)
            })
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
    pub fn list(&self, project_id: &str) -> Result<Response> {
        let mut terminals = self
            .entries
            .values()
            .filter(|t| t.info.project_id == project_id)
            .map(|t| t.snapshot(true))
            .collect::<Result<Vec<_>>>()?;
        terminals.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Response::Terminals { terminals })
    }
    pub fn create(
        &mut self,
        project_id: String,
        path: &Path,
        preferred_cwd: Option<&Path>,
        id: String,
        cols: u16,
        rows: u16,
    ) -> Result<Response> {
        let dimensions = size(cols, rows)?;
        uuid::Uuid::parse_str(&id).context("无效的终端 ID")?;
        if let Some(existing) = self.entries.get(&id) {
            if existing.info.project_id != project_id {
                bail!("终端 ID 已属于另一个项目");
            }
            return Ok(Response::Terminal {
                terminal: existing.snapshot(false)?,
            });
        }
        if self.entries.len() >= MAX_TERMINALS {
            bail!("此 Host 最多打开 16 个终端，请先关闭不使用的终端");
        }
        let project_root = path.canonicalize().context("项目目录不存在")?;
        if !project_root.is_dir() {
            bail!("项目路径不是目录");
        }
        let cwd = preferred_cwd
            .and_then(|dir| dir.canonicalize().ok())
            .filter(|dir| dir.is_dir())
            .unwrap_or(project_root);
        let cwd_string = cwd.to_string_lossy().into_owned();
        let pair = native_pty_system().openpty(dimensions)?;
        let prompt_nonce = uuid::Uuid::new_v4().simple().to_string();
        let (command, expected_comm, shim_dir) = prepare_shell_command(&cwd, &prompt_nonce);
        // Duplicates share O_NONBLOCK. Safe descriptor APIs avoid uninterruptible
        // I/O threads when a detached/background job retains the slave PTY.
        let fd = pair.master.as_raw_fd().context("Host 不支持 Unix PTY")?;
        let mut reader = filedescriptor::FileDescriptor::dup(&fd)?;
        reader.set_non_blocking(true)?;
        let poll_fd = reader.try_clone()?;
        let mut writer = reader.try_clone()?;
        let child = pair
            .slave
            .spawn_command(command)
            .context("无法启动终端 Shell")?;
        drop(pair.slave);
        let tracker = Arc::new(PromptTracker {
            uses_line_editor: comm_uses_line_editor(expected_comm.as_deref()),
            expected_comm,
            observed_raw_prompt: AtomicBool::new(false),
            integration_seen: AtomicBool::new(false),
            prompt_idle: AtomicBool::new(false),
            same_pgrp_busy: AtomicBool::new(false),
            _shim_dir: shim_dir,
        });
        let control = Arc::new(Mutex::new(Control {
            master: pair.master,
            child,
            exited: false,
            exit_code: None,
            closing: None,
        }));
        let output = Arc::new(Mutex::new(Output::default()));
        let live_cwd = Arc::new(Mutex::new(Some(cwd_string.clone())));
        let output_seq = Arc::new(AtomicU64::new(0));
        let (input, mut receive) = mpsc::channel::<Input>(8);
        let stopped = Arc::new(AtomicBool::new(false));
        let terminal = Terminal {
            info: TerminalInfo {
                id: id.clone(),
                project_id,
                title: std::env::var("SHELL")
                    .ok()
                    .and_then(|s| {
                        Path::new(&s)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| "终端".into()),
                exited: false,
                exit_code: None,
                cwd: Some(cwd_string),
                foreground_busy: None,
            },
            tracker: tracker.clone(),
            live_cwd: live_cwd.clone(),
            control: control.clone(),
            output: output.clone(),
            input,
            stopped: stopped.clone(),
        };
        struct PtyReader {
            fd: filedescriptor::FileDescriptor,
            osc_tail: Vec<u8>,
            state_tail: Vec<u8>,
            eof: bool,
        }
        impl PtyReader {
            fn drain_available(
                &mut self,
                nonce: &str,
                live_cwd: &Mutex<Option<String>>,
                tracker: &PromptTracker,
                output_seq: &AtomicU64,
                output: &Mutex<Output>,
            ) -> bool {
                if self.eof {
                    return false;
                }
                let mut buffer = [0; 8192];
                for _ in 0..64 {
                    match self.fd.read(&mut buffer) {
                        Ok(0) => {
                            self.eof = true;
                            return false;
                        }
                        Ok(n) => {
                            if let Some(osc_dir) =
                                extract_osc7_cwd(&mut self.osc_tail, &buffer[..n])
                                && let Ok(mut guard) = live_cwd.lock()
                            {
                                *guard = Some(osc_dir);
                            }
                            if let Some(is_idle) = extract_latte_prompt_state(
                                &mut self.state_tail,
                                &buffer[..n],
                                nonce,
                            ) {
                                if is_idle {
                                    tracker.integration_seen.store(true, Ordering::Release);
                                }
                                tracker.prompt_idle.store(is_idle, Ordering::Release);
                            }
                            output_seq.fetch_add(1, Ordering::Release);
                            if let Ok(mut out) = output.lock() {
                                out.append(&buffer[..n]);
                            } else {
                                self.eof = true;
                                return false;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                        Err(_) => {
                            // Linux PTYs return EIO when the slave closes.
                            self.eof = true;
                            return false;
                        }
                    }
                }
                true
            }
        }
        let shared_reader = Arc::new(Mutex::new(PtyReader {
            fd: reader,
            osc_tail: Vec::new(),
            state_tail: Vec::new(),
            eof: false,
        }));
        // Bounded queues and one reader/writer per PTY. Blocking PTY I/O never holds
        // the host dispatcher or the control lock, so close can unblock a writer.
        // Keep draining until the child exits. Stopping reads on removal can leave
        // a macOS shell stuck in tty teardown, even after SIGKILL was delivered.
        let read_stopped = Arc::new(AtomicBool::new(false));
        let read_done = read_stopped.clone();
        let reader_state = shared_reader.clone();
        let reader_cwd = live_cwd.clone();
        let reader_seq = output_seq.clone();
        let reader_tracker = tracker.clone();
        let reader_output = output.clone();
        let reader_nonce = Arc::new(prompt_nonce);
        let writer_nonce = reader_nonce.clone();
        std::thread::spawn(move || {
            while !read_stopped.load(Ordering::Relaxed) {
                let open = reader_state.lock().is_ok_and(|mut r| {
                    r.drain_available(
                        &reader_nonce,
                        &reader_cwd,
                        &reader_tracker,
                        &reader_seq,
                        &reader_output,
                    )
                });
                if !open {
                    break;
                }
                let mut pfd = [filedescriptor::pollfd {
                    fd: poll_fd.as_socket_descriptor(),
                    events: filedescriptor::POLLIN,
                    revents: 0,
                }];
                if filedescriptor::poll(&mut pfd, Some(Duration::from_millis(10))).is_err() {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            if let Ok(mut out) = reader_output.lock() {
                out.eof = true;
            }
        });
        let write_stopped = stopped.clone();
        let write_control = control.clone();
        let write_tracker = tracker.clone();
        let writer_reader = shared_reader;
        let writer_cwd = live_cwd.clone();
        let writer_seq = output_seq.clone();
        let writer_output = output;
        std::thread::spawn(move || {
            let mut last_unguarded_line_at: Option<Instant> = None;
            let sync_drain = || {
                if let Ok(mut r) = writer_reader.lock() {
                    let _ = r.drain_available(
                        &writer_nonce,
                        &writer_cwd,
                        &write_tracker,
                        &writer_seq,
                        &writer_output,
                    );
                }
            };
            while let Some(input) = receive.blocking_recv() {
                let deadline = Instant::now() + Duration::from_secs(2);
                let result = (|| -> Result<(), WriteError> {
                    let submits_line = input.data.contains(&b'\n') || input.data.contains(&b'\r');
                    if input.only_if_idle {
                        // Allow any just-submitted command line on this PTY to fork/claim foreground first.
                        if let Some(prev_at) = last_unguarded_line_at {
                            let settle_window = Duration::from_millis(150);
                            while prev_at.elapsed() < settle_window {
                                if write_stopped.load(Ordering::Relaxed) {
                                    return Err(WriteError::Fatal("终端已关闭或输入超时".into()));
                                }
                                sync_drain();
                                let idle = write_control
                                    .lock()
                                    .ok()
                                    .and_then(|c| write_tracker.confirm_idle(&c, true));
                                if idle != Some(true) {
                                    return Err(WriteError::ForegroundBusy);
                                }
                                std::thread::sleep(Duration::from_millis(15));
                            }
                        }
                        sync_drain();
                        let mut remaining = input.data.as_slice();
                        {
                            let c = write_control
                                .lock()
                                .map_err(|_| WriteError::Fatal("终端锁异常".into()))?;
                            if write_tracker.confirm_idle(&c, true) != Some(true) {
                                return Err(WriteError::ForegroundBusy);
                            }
                            if submits_line {
                                write_tracker.prompt_idle.store(false, Ordering::Release);
                            }
                            match writer.write(remaining) {
                                Ok(0) => {
                                    return Err(WriteError::Fatal("终端输入已关闭".into()));
                                }
                                Ok(n) => remaining = &remaining[n..],
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::Interrupted
                                        || e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(e) => return Err(WriteError::Fatal(e.to_string())),
                            }
                        }
                        while !remaining.is_empty() {
                            if write_stopped.load(Ordering::Relaxed) || Instant::now() >= deadline {
                                return Err(WriteError::Fatal("终端已关闭或输入超时".into()));
                            }
                            match writer.write(remaining) {
                                Ok(0) => return Err(WriteError::Fatal("终端输入已关闭".into())),
                                Ok(n) => remaining = &remaining[n..],
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => (),
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(10))
                                }
                                Err(e) => return Err(WriteError::Fatal(e.to_string())),
                            }
                        }
                        return Ok(());
                    }

                    let mut remaining = input.data.as_slice();
                    if submits_line {
                        // Drain unread prompt bytes before clearing `prompt_idle` and submitting
                        // the new line so an earlier `idle` marker sitting in the PTY master
                        // buffer cannot overwrite `prompt_idle = false` after submission.
                        if let Ok(mut r) = writer_reader.lock() {
                            let _ = r.drain_available(
                                &writer_nonce,
                                &writer_cwd,
                                &write_tracker,
                                &writer_seq,
                                &writer_output,
                            );
                            write_tracker.prompt_idle.store(false, Ordering::Release);
                            match writer.write(remaining) {
                                Ok(0) => {
                                    return Err(WriteError::Fatal("终端输入已关闭".into()));
                                }
                                Ok(n) => remaining = &remaining[n..],
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::Interrupted
                                        || e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(e) => return Err(WriteError::Fatal(e.to_string())),
                            }
                        } else {
                            write_tracker.prompt_idle.store(false, Ordering::Release);
                        }
                    }
                    while !remaining.is_empty() {
                        if write_stopped.load(Ordering::Relaxed) || Instant::now() >= deadline {
                            return Err(WriteError::Fatal("终端已关闭或输入超时".into()));
                        }
                        match writer.write(remaining) {
                            Ok(0) => return Err(WriteError::Fatal("终端输入已关闭".into())),
                            Ok(n) => remaining = &remaining[n..],
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => (),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(10))
                            }
                            Err(e) => return Err(WriteError::Fatal(e.to_string())),
                        }
                    }
                    if submits_line {
                        last_unguarded_line_at = Some(Instant::now());
                    }
                    Ok(())
                })();
                let fatal = matches!(result, Err(WriteError::Fatal(_)));
                let _ = input.reply.send(result);
                if fatal {
                    break;
                }
            }
        });
        let supervisor_cwd = live_cwd;
        let supervisor_seq = output_seq;
        let supervisor_tracker = tracker;
        std::thread::spawn(move || {
            let mut last_probed_seq = 0_u64;
            let mut last_probe_at = Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
            let mut was_busy = false;
            let probing = Arc::new(AtomicBool::new(false));
            loop {
                let mut probe_pid = None;
                if let Ok(mut c) = control.lock() {
                    c.advance_close();
                    match c.child.try_wait() {
                        Ok(Some(status)) => {
                            c.exited = true;
                            c.exit_code = Some(status.exit_code());
                            // Allow final bytes to drain, then release any inherited PTY fds.
                            drop(c);
                            std::thread::sleep(Duration::from_millis(100));
                            stopped.store(true, Ordering::Relaxed);
                            read_done.store(true, Ordering::Relaxed);
                            break;
                        }
                        Ok(None) => {
                            if c.closing.is_none()
                                && let Some(pid) = c.child.process_id().filter(|p| *p > 1)
                            {
                                let now_busy = c
                                    .master
                                    .process_group_leader()
                                    .is_some_and(|pgid| pgid > 1 && pgid != pid as i32);
                                let seq = supervisor_seq.load(Ordering::Acquire);
                                let settled_from_busy = was_busy && !now_busy;
                                was_busy = now_busy;
                                let pgrp_busy =
                                    supervisor_tracker.same_pgrp_busy.load(Ordering::Relaxed);
                                if (seq != last_probed_seq || settled_from_busy || pgrp_busy)
                                    && last_probe_at.elapsed() >= Duration::from_millis(200)
                                    && !probing.swap(true, Ordering::AcqRel)
                                {
                                    last_probed_seq = seq;
                                    last_probe_at = Instant::now();
                                    probe_pid = Some(pid);
                                }
                            }
                        }
                        Err(_) => {
                            c.stop();
                            // The timed close loop cannot continue after a wait error.
                            let _ = c.child.kill();
                            c.exited = true;
                            stopped.store(true, Ordering::Relaxed);
                            read_done.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                } else {
                    break;
                }
                if let Some(pid) = probe_pid {
                    let target_cwd = supervisor_cwd.clone();
                    let probe_flag = probing.clone();
                    let probe_tracker = supervisor_tracker.clone();
                    #[cfg(target_os = "linux")]
                    {
                        if let Some((sole_shell, _)) =
                            inspect_shell_process_group(pid, probe_tracker.expected_comm.as_deref())
                        {
                            probe_tracker
                                .same_pgrp_busy
                                .store(!sole_shell, Ordering::Relaxed);
                        }
                        if let Some(dir) = query_process_cwd(pid)
                            && let Ok(mut guard) = target_cwd.lock()
                        {
                            *guard = Some(dir);
                        }
                        probe_flag.store(false, Ordering::Release);
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        std::thread::spawn(move || {
                            if let Some((sole_shell, _)) = inspect_shell_process_group(
                                pid,
                                probe_tracker.expected_comm.as_deref(),
                            ) {
                                probe_tracker
                                    .same_pgrp_busy
                                    .store(!sole_shell, Ordering::Relaxed);
                            }
                            if let Some(dir) = query_process_cwd(pid)
                                && let Ok(mut guard) = target_cwd.lock()
                            {
                                *guard = Some(dir);
                            }
                            probe_flag.store(false, Ordering::Release);
                        });
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let info = terminal.snapshot(false)?;
        self.entries.insert(id, terminal);
        Ok(Response::Terminal { terminal: info })
    }
    fn get(&self, id: &str) -> Result<&Terminal> {
        self.entries
            .get(id)
            .context("终端已关闭或 Host 已重启，请新建终端")
    }
    pub fn read(&self, id: &str, after: f64) -> Result<Response> {
        let terminal = self.get(id)?;
        let info = terminal.snapshot(false)?;
        let output = terminal
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("终端输出锁异常"))?;
        let (data, next, has_more, truncated) = output.read(after)?;
        Ok(Response::TerminalOutput {
            terminal: info,
            data,
            data_base64: None,
            next,
            has_more,
            truncated,
        })
    }
    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<Response> {
        let size = size(cols, rows)?;
        let control = self
            .get(id)?
            .control
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        if control.exited {
            bail!("终端已退出");
        }
        control.master.resize(size)?;
        Ok(Response::Ok)
    }
    fn prune_closing(&mut self) {
        self.closing
            .retain(|control| control.lock().is_ok_and(|c| !c.exited));
    }
    pub fn close(&mut self, id: &str) -> Response {
        self.prune_closing();
        if let Some(terminal) = self.entries.remove(id) {
            self.closing.push(Arc::clone(&terminal.control));
            drop(terminal);
        }
        Response::Ok
    }
    pub fn close_all(&mut self) {
        self.prune_closing();
        for (_, terminal) in self.entries.drain() {
            self.closing.push(Arc::clone(&terminal.control));
            drop(terminal);
        }
    }
    fn take_all_closing(&mut self) -> Vec<Arc<Mutex<Control>>> {
        self.close_all();
        std::mem::take(&mut self.closing)
    }
}

/// Terminate and reap all open and recently-closed terminal shells before daemon exit.
pub async fn drain_closing(terminals: &SharedTerminals, timeout: Duration) -> Result<()> {
    let mut pending = {
        let mut guard = terminals
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        guard.take_all_closing()
    };
    if pending.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + timeout;
        loop {
            let force_kill = Instant::now() >= deadline;
            pending.retain(|control| {
                control
                    .lock()
                    .is_ok_and(|mut c| !c.advance_close_for_shutdown(force_kill))
            });
            if pending.is_empty() || force_kill {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })
    .await
    .map_err(|error| anyhow::anyhow!("终端关闭任务异常退出：{error}"))?;
    Ok(())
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
    let (sender, control) = {
        let terminals = terminals
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        let t = terminals.get(id)?;
        let c = t
            .control
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
        if c.exited || c.closing.is_some() {
            bail!("终端已退出");
        }
        drop(c);
        (t.input.clone(), t.control.clone())
    };
    let (reply, receive) = oneshot::channel();
    sender
        .try_send(Input {
            data,
            only_if_idle,
            reply,
        })
        .map_err(|_| anyhow::anyhow!("终端输入队列已满或已关闭；输入未发送"))?;
    match tokio::time::timeout(Duration::from_secs(2), receive).await {
        Ok(Ok(Ok(()))) => Ok(Response::Ok),
        Ok(Ok(Err(WriteError::ForegroundBusy))) => {
            bail!("TERMINAL_FOREGROUND_BUSY: 终端当前正在运行前台程序")
        }
        Ok(Ok(Err(WriteError::Fatal(reason)))) => {
            if let Ok(mut c) = control.lock() {
                c.stop();
            }
            bail!("终端输入失败或超时，已停止终端；输入可能部分送达，请勿自动重试：{reason}");
        }
        result => {
            if let Ok(mut c) = control.lock() {
                c.stop();
            }
            bail!("终端输入失败或超时，已停止终端；输入可能部分送达，请勿自动重试：{result:?}");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ring_is_bounded_and_cursors_reveal_loss_without_splitting_text() {
        let mut output = Output::default();
        output.append(&vec![b'x'; OUTPUT_LIMIT + 7]);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        let (data, next, more, lost) = output.read(0.0).unwrap();
        assert_eq!(data.len(), READ_LIMIT);
        assert_eq!(next, (7 + READ_LIMIT) as f64);
        assert!(more && lost);
        assert!(output.read(-1.0).is_err());
        assert!(output.read(f64::NAN).is_err());
        assert!(output.read(0.5).is_err());
        assert!(output.read((OUTPUT_LIMIT + 8) as f64).is_err());
        assert!(size(0, 24).is_err());
        assert!(size(80, 301).is_err());
    }

    #[test]
    fn osc7_and_lsof_parsers_handle_split_sequences_and_percent_encoded_paths() {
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
        // `exec vim` replaces the shell process while keeping the same PID and PGID.
        assert_eq!(
            parse_ps_group_solely_shell("  1200  1200 S+   /usr/bin/vim\n", 1200, Some("zsh")),
            Some((false, "vim".to_owned()))
        );
        // Non-job-control subshell/child sharing `pgid == shell_pid` marks the group busy.
        assert_eq!(
            parse_ps_group_solely_shell(
                "  1200  1200 Ss   /bin/sh\n  1209  1200 S+   cat\n",
                1200,
                Some("sh")
            ),
            Some((false, "sh".to_owned()))
        );
        // Unreaped zombie child in the same process group does not block idle confirmation.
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
        // Idle interactive shell at PS1 (`!ICANON && !ECHO`, `prompt_idle == true`, `sole_shell == true`).
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, true, Some(true)),
            Some(true)
        );
        // Shell builtin `read x` / `read -s` / `select` (`ICANON == true`, or `read -k`/`-n` with `ECHO == true`):
        // even though `sole_shell == Some(true)`, `raw_line_editor == Some(false)` marks it busy.
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(false), false, false, Some(true)),
            Some(false)
        );
        // `read -e` / `vared` / `PS2` heredoc (`raw_line_editor == Some(true)` and `sole_shell == Some(true)`,
        // but `prompt_idle == false` since no `PS1` prompt marker arrived after line submission): busy.
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, false, Some(true)),
            Some(false)
        );
        // Overridden `PROMPT_COMMAND` / `PS1` hooks (`integration_seen == false`, even when `sole_shell == Some(true)`
        // and `raw_line_editor == Some(true)`): returns `None` so `only_if_idle` fails closed instead of writing into `read -e` / `PS2`.
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), false, false, Some(true)),
            None
        );
        // Sandboxed macOS host where `/bin/ps` is blocked (`sole_shell == None`):
        // verified per-terminal prompt nonce + raw line editor confirms idle, while `prompt_idle == false` stays busy.
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, true, None),
            Some(true)
        );
        assert_eq!(
            evaluate_shell_idle(1200, 1200, true, Some(true), true, false, None),
            Some(false)
        );
        // Without prompt integration, missing `ps` observation stays unconfirmed (`None`).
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
