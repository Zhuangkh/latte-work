use super::*;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::Write,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};
use tokio::io::{Interest, unix::AsyncFd};

#[cfg(target_os = "macos")]
use std::io::Read as _;

struct PromptTracker {
    expected_comm: Option<String>,
    uses_line_editor: bool,
    observed_raw_prompt: AtomicBool,
    integration_seen: AtomicBool,
    prompt_idle: AtomicBool,
    same_pgrp_busy: AtomicBool,
    _shim_dir: Option<tempfile::TempDir>,
}

struct IdleProbeInner {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    shell_pid: Option<u32>,
    tracker: Arc<PromptTracker>,
    closed: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(super) struct IdleProbe {
    inner: Option<Arc<IdleProbeInner>>,
}

impl IdleProbe {
    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        Self { inner: None }
    }
    async fn confirm_live_idle(&self) -> Option<bool> {
        let probe = self.clone();
        tokio::task::spawn_blocking(move || probe.confirm_idle(true))
            .await
            .ok()
            .flatten()
    }
    pub(super) fn confirm_idle(&self, live_verify: bool) -> Option<bool> {
        let inner = self.inner.as_ref()?;
        if inner.closed.load(Ordering::Acquire) {
            return None;
        }
        let shell_pid = inner.shell_pid.filter(|p| *p > 1)?;
        let (leader, raw_line_editor) = {
            let master = inner.master.lock().ok()?;
            let leader = master.process_group_leader().filter(|pgid| *pgid > 1)?;
            let raw = master.get_termios().map(|t| {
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
            (leader, raw)
        };
        if raw_line_editor == Some(true) && leader == shell_pid as i32 {
            inner
                .tracker
                .observed_raw_prompt
                .store(true, Ordering::Relaxed);
        }
        let require_raw = inner.tracker.uses_line_editor
            || inner.tracker.observed_raw_prompt.load(Ordering::Relaxed);
        let integration_seen = inner.tracker.integration_seen.load(Ordering::Acquire);
        let prompt_idle = inner.tracker.prompt_idle.load(Ordering::Acquire);
        let sole_shell = if live_verify {
            match inspect_shell_process_group(shell_pid, inner.tracker.expected_comm.as_deref()) {
                Some((sole, _)) => {
                    inner.tracker.same_pgrp_busy.store(!sole, Ordering::Relaxed);
                    Some(sole)
                }
                None => None,
            }
        } else if inner.tracker.same_pgrp_busy.load(Ordering::Relaxed) {
            Some(false)
        } else if inner.tracker.expected_comm.is_some() {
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

struct Control {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    child: Box<dyn Child + Send + Sync>,
    reaped: bool,
}

impl Control {
    fn foreground(&self) {
        let pid = self.child.process_id().map(|p| p as i32);
        let group = self
            .master
            .lock()
            .ok()
            .and_then(|master| master.process_group_leader())
            .filter(|p| *p > 1 && Some(*p) != pid);
        if let Some(group) = group {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }
    fn signal(&self, signal: Signal) {
        if self.reaped {
            return;
        }
        if let Some(pid) = self.child.process_id().filter(|p| *p > 1) {
            let _ = killpg(Pid::from_raw(pid as i32), signal);
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.foreground();
        self.signal(Signal::SIGKILL);
    }
}

fn dimensions(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub(super) fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn helper() -> Result<()> {
    bail!("此 Host 不使用 ConPTY 辅助进程")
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

struct StreamTracker {
    nonce: String,
    osc_tail: Vec<u8>,
    state_tail: Vec<u8>,
    live_cwd: Arc<Mutex<Option<String>>>,
    tracker: Arc<PromptTracker>,
    output_seq: Arc<AtomicU64>,
}

impl StreamTracker {
    fn observe(&mut self, bytes: &[u8]) {
        if let Some(osc_dir) = extract_osc7_cwd(&mut self.osc_tail, bytes)
            && let Ok(mut guard) = self.live_cwd.lock()
        {
            *guard = Some(osc_dir);
        }
        if let Some(is_idle) = extract_latte_prompt_state(&mut self.state_tail, bytes, &self.nonce)
        {
            if is_idle {
                self.tracker.integration_seen.store(true, Ordering::Release);
            }
            self.tracker.prompt_idle.store(is_idle, Ordering::Release);
        }
        self.output_seq.fetch_add(1, Ordering::Release);
    }
}

pub(super) fn spawn(
    path: &Path,
    cols: u16,
    rows: u16,
    output: Arc<Mutex<Output>>,
    live_cwd: Arc<Mutex<Option<String>>>,
) -> Result<Backend> {
    let pair = native_pty_system().openpty(dimensions(cols, rows))?;
    let prompt_nonce = uuid::Uuid::new_v4().simple().to_string();
    let (command, expected_comm, shim_dir) = prepare_shell_command(path, &prompt_nonce);
    let fd = pair.master.as_raw_fd().context("Host 不支持 Unix PTY")?;
    let mut reader = filedescriptor::FileDescriptor::dup(&fd)?;
    reader.set_non_blocking(true)?;
    let writer = reader.try_clone()?;
    let reader = AsyncFd::with_interest(reader, Interest::READABLE)?;
    let child = pair
        .slave
        .spawn_command(command)
        .context("无法启动终端 Shell")?;
    drop(pair.slave);
    let shell_pid = child.process_id();
    let master = Arc::new(Mutex::new(pair.master));
    let tracker = Arc::new(PromptTracker {
        uses_line_editor: comm_uses_line_editor(expected_comm.as_deref()),
        expected_comm,
        observed_raw_prompt: AtomicBool::new(false),
        integration_seen: AtomicBool::new(false),
        prompt_idle: AtomicBool::new(false),
        same_pgrp_busy: AtomicBool::new(false),
        _shim_dir: shim_dir,
    });
    let closed = Arc::new(AtomicBool::new(false));
    let idle = IdleProbe {
        inner: Some(Arc::new(IdleProbeInner {
            master: master.clone(),
            shell_pid,
            tracker: tracker.clone(),
            closed: closed.clone(),
        })),
    };
    let control = Control {
        master,
        child,
        reaped: false,
    };
    let (commands, receive) = mpsc::channel(8);
    let (closing, close) = watch::channel(false);
    let (state, current) = watch::channel(State {
        ready: true,
        ..State::default()
    });
    let stream = StreamTracker {
        nonce: prompt_nonce,
        osc_tail: Vec::new(),
        state_tail: Vec::new(),
        live_cwd: live_cwd.clone(),
        tracker,
        output_seq: Arc::new(AtomicU64::new(0)),
    };
    tokio::spawn(supervise(
        control,
        reader,
        writer,
        receive,
        close,
        state,
        output,
        stream,
        idle.clone(),
        closed,
    ));
    Ok(Backend {
        title: std::env::var("SHELL")
            .ok()
            .and_then(|s| {
                Path::new(&s)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "终端".into()),
        commands,
        closing,
        state: current,
        live_cwd,
        idle,
    })
}

async fn input(
    writer: &mut filedescriptor::FileDescriptor,
    data: &[u8],
    close: &watch::Receiver<bool>,
) -> Result<()> {
    let deadline = Instant::now() + INPUT_TIMEOUT;
    let mut remaining = data;
    while !remaining.is_empty() {
        if *close.borrow() || Instant::now() >= deadline {
            bail!("终端已关闭或输入超时");
        }
        match writer.write(remaining) {
            Ok(0) => bail!("终端输入已关闭"),
            Ok(n) => remaining = &remaining[n..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => (),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn drain_available_now(
    reader: &mut AsyncFd<filedescriptor::FileDescriptor>,
    output: &Mutex<Output>,
    stream: &mut Option<&mut StreamTracker>,
) -> std::io::Result<bool> {
    let result = drain::drain(reader.get_mut(), |bytes| {
        if let Some(tracker) = stream.as_deref_mut() {
            tracker.observe(bytes);
        }
        if let Ok(mut out) = output.lock() {
            out.append(bytes);
        }
    });
    match result {
        Ok(drain::Progress::WouldBlock) | Ok(drain::Progress::BudgetExhausted) => Ok(false),
        Ok(drain::Progress::Eof) => Ok(true),
        Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
async fn drain_output(
    reader: &mut AsyncFd<filedescriptor::FileDescriptor>,
    output: &Mutex<Output>,
) -> std::io::Result<bool> {
    drain_output_tracked(reader, output, None).await
}

async fn drain_output_tracked(
    reader: &mut AsyncFd<filedescriptor::FileDescriptor>,
    output: &Mutex<Output>,
    mut stream: Option<&mut StreamTracker>,
) -> std::io::Result<bool> {
    let mut ready = reader.readable_mut().await?;
    let result = drain::drain(ready.get_inner_mut(), |bytes| {
        if let Some(tracker) = stream.as_deref_mut() {
            tracker.observe(bytes);
        }
        if let Ok(mut out) = output.lock() {
            out.append(bytes);
        }
    });
    match result {
        Ok(drain::Progress::WouldBlock) => {
            ready.clear_ready();
            Ok(false)
        }
        Ok(drain::Progress::Eof) => Ok(true),
        // Linux PTYs report EIO after the last slave closes.
        Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => Ok(true),
        Err(error) => Err(error),
        Ok(drain::Progress::BudgetExhausted) => Ok(false),
    }
}

#[allow(clippy::too_many_arguments)]
async fn supervise(
    mut control: Control,
    mut reader: AsyncFd<filedescriptor::FileDescriptor>,
    writer: filedescriptor::FileDescriptor,
    mut commands: mpsc::Receiver<Command>,
    mut close: watch::Receiver<bool>,
    state: watch::Sender<State>,
    output: Arc<Mutex<Output>>,
    mut stream: StreamTracker,
    idle: IdleProbe,
    closed: Arc<AtomicBool>,
) {
    let mut pending: Option<tokio::task::JoinHandle<Result<(), CommandError>>> = None;
    let mut closing: Option<Instant> = None;
    let mut exited: Option<Instant> = None;
    let mut output_ended = false;
    let mut current = state.borrow().clone();
    let mut interval = tokio::time::interval(Duration::from_millis(10));
    let mut last_unguarded_line_at: Option<Instant> = None;
    let mut last_probed_seq = 0_u64;
    let mut last_probe_at = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut was_busy = false;
    let probing = Arc::new(AtomicBool::new(false));
    loop {
        tokio::select! {
            biased;
            changed = close.changed(), if closing.is_none() => {
                let _ = changed;
                closed.store(true, Ordering::Release);
                closing = Some(Instant::now());
            }
            _ = interval.tick() => {
                if let Some(at) = closing {
                    control.foreground();
                    if at.elapsed() >= Duration::from_millis(100) {
                        control.signal(if at.elapsed() < Duration::from_millis(500) { Signal::SIGHUP } else { Signal::SIGKILL });
                    }
                }
                if exited.is_none() {
                    match control.child.try_wait() {
                        Ok(Some(status)) => {
                            control.reaped = true;
                            closed.store(true, Ordering::Release);
                            current.exit_code = Some(status.exit_code());
                            current.exited = true;
                            exited = Some(Instant::now());
                            control.foreground();
                        }
                        Ok(None) => {
                            if closing.is_none()
                                && let Some(pid) = control.child.process_id().filter(|p| *p > 1)
                            {
                                let now_busy = control
                                    .master
                                    .lock()
                                    .ok()
                                    .and_then(|m| m.process_group_leader())
                                    .is_some_and(|pgid| pgid > 1 && pgid != pid as i32);
                                let seq = stream.output_seq.load(Ordering::Acquire);
                                let settled_from_busy = was_busy && !now_busy;
                                was_busy = now_busy;
                                let pgrp_busy = stream.tracker.same_pgrp_busy.load(Ordering::Relaxed);
                                if (seq != last_probed_seq || settled_from_busy || pgrp_busy)
                                    && last_probe_at.elapsed() >= Duration::from_millis(200)
                                    && !probing.swap(true, Ordering::AcqRel)
                                {
                                    last_probed_seq = seq;
                                    last_probe_at = Instant::now();
                                    let target_cwd = stream.live_cwd.clone();
                                    let probe_flag = probing.clone();
                                    let probe_tracker = stream.tracker.clone();
                                    tokio::task::spawn_blocking(move || {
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
                        }
                        Err(error) => {
                            current.error = Some(format!("终端等待失败，清理未确认：{error}"));
                            closed.store(true, Ordering::Release);
                            closing.get_or_insert_with(Instant::now);
                            state.send_replace(current.clone());
                        }
                    }
                }
                if exited.is_some_and(|at| at.elapsed() >= Duration::from_millis(100)) {
                    if let Some(task) = pending.take() { task.abort(); let _ = task.await; }
                    drop(control);
                    drop(reader);
                    drop(writer);
                    if let Ok(mut out) = output.lock() { out.eof = true; }
                    current.cleaned = true;
                    state.send_replace(current);
                    return;
                }
                if closing.is_some_and(|at| at.elapsed() >= Duration::from_secs(3)) && exited.is_none() {
                    current.error = Some("终端清理未确认，请重试关闭".into());
                    state.send_replace(current.clone());
                    // Continue supervising; a late reap can still confirm cleanup.
                }
            }
            result = async { pending.as_mut().expect("pending write").await }, if pending.is_some() => {
                pending.take();
                if !matches!(result, Ok(Ok(()))) {
                    current.error = Some(format!("终端输入失败：{result:?}"));
                    state.send_replace(current.clone());
                    closed.store(true, Ordering::Release);
                    closing.get_or_insert_with(Instant::now);
                }
            }
            command = commands.recv(), if closing.is_none() && exited.is_none() && pending.is_none() => {
                let Some(command) = command else {
                    closed.store(true, Ordering::Release);
                    closing = Some(Instant::now());
                    continue;
                };
                match command.operation {
                    Operation::Write { data, only_if_idle } => {
                        let mut reply = Some(command.reply);
                        let submits_line = data.contains(&b'\n') || data.contains(&b'\r');
                        if only_if_idle {
                            if let Some(prev_at) = last_unguarded_line_at {
                                let settle_window = Duration::from_millis(150);
                                while prev_at.elapsed() < settle_window {
                                    if *close.borrow() {
                                        if let Some(tx) = reply.take() {
                                            let _ = tx.send(Err(CommandError::Fatal(
                                                "终端已关闭或输入超时".into(),
                                            )));
                                        }
                                        break;
                                    }
                                    if !output_ended
                                        && matches!(
                                            drain_available_now(
                                                &mut reader,
                                                &output,
                                                &mut Some(&mut stream),
                                            ),
                                            Ok(true)
                                        )
                                    {
                                        output_ended = true;
                                    }
                                    if idle.confirm_live_idle().await != Some(true) {
                                        if let Some(tx) = reply.take() {
                                            let _ = tx.send(Err(CommandError::ForegroundBusy));
                                        }
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(15)).await;
                                }
                                if reply.is_none() {
                                    continue;
                                }
                            }
                            if !output_ended
                                && matches!(
                                    drain_available_now(
                                        &mut reader,
                                        &output,
                                        &mut Some(&mut stream),
                                    ),
                                    Ok(true)
                                )
                            {
                                output_ended = true;
                            }
                            if idle.confirm_live_idle().await != Some(true) {
                                if let Some(tx) = reply.take() {
                                    let _ = tx.send(Err(CommandError::ForegroundBusy));
                                }
                                continue;
                            }
                            if submits_line {
                                stream.tracker.prompt_idle.store(false, Ordering::Release);
                            }
                        } else if submits_line {
                            if !output_ended
                                && matches!(
                                    drain_available_now(
                                        &mut reader,
                                        &output,
                                        &mut Some(&mut stream),
                                    ),
                                    Ok(true)
                                )
                            {
                                output_ended = true;
                            }
                            stream.tracker.prompt_idle.store(false, Ordering::Release);
                            last_unguarded_line_at = Some(Instant::now());
                        }
                        let Some(reply) = reply else {
                            continue;
                        };
                        match writer.try_clone() {
                            Ok(mut writer) => {
                                let close = close.clone();
                                // A full input queue must not pause output draining:
                                // the child may need stdout space before it can read.
                                pending = Some(tokio::spawn(async move {
                                    let result = input(&mut writer, &data, &close)
                                        .await
                                        .map_err(|e| CommandError::Fatal(e.to_string()));
                                    let _ = reply.send(result.clone());
                                    result
                                }));
                            }
                            Err(error) => {
                                let _ = reply.send(Err(CommandError::Fatal(error.to_string())));
                                closed.store(true, Ordering::Release);
                                closing = Some(Instant::now());
                            }
                        }
                    }
                    Operation::Resize(cols, rows) => {
                        let result = control
                            .master
                            .lock()
                            .map_err(|_| CommandError::Fatal("终端锁异常".into()))
                            .and_then(|master| {
                                master
                                    .resize(dimensions(cols, rows))
                                    .map_err(|e| CommandError::Fatal(e.to_string()))
                            });
                        if result.is_err() {
                            closed.store(true, Ordering::Release);
                            closing = Some(Instant::now());
                        }
                        let _ = command.reply.send(result);
                    }
                }
            }
            result = drain_output_tracked(&mut reader, &output, Some(&mut stream)), if !output_ended => {
                match result {
                    Ok(ended) => output_ended = ended,
                    Err(error) => {
                        current.error = Some(format!("终端读取失败：{error}"));
                        closed.store(true, Ordering::Release);
                        closing.get_or_insert_with(Instant::now);
                        output_ended = true;
                    }
                }
                // Keep readiness on budget exhaustion, but give input and other
                // tasks a turn before immediately continuing to drain output.
                tokio::task::yield_now().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn descriptors() -> (
        AsyncFd<filedescriptor::FileDescriptor>,
        filedescriptor::FileDescriptor,
        tokio::net::UnixStream,
    ) {
        let (master, slave) = UnixStream::pair().unwrap();
        master.set_nonblocking(true).unwrap();
        slave.set_nonblocking(true).unwrap();
        let reader = filedescriptor::FileDescriptor::dup(&master).unwrap();
        let writer = reader.try_clone().unwrap();
        (
            AsyncFd::with_interest(reader, Interest::READABLE).unwrap(),
            writer,
            tokio::net::UnixStream::from_std(slave).unwrap(),
        )
    }

    fn fill_input(writer: &mut filedescriptor::FileDescriptor) -> usize {
        let mut queued = 0;
        for _ in 0..1024 {
            match writer.write(&[b'q'; INPUT_LIMIT]) {
                Ok(n) if n > 0 => queued += n,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return queued,
                result => panic!("unexpected socket write: {result:?}"),
            }
        }
        panic!("socket input did not block within 16 MiB");
    }

    #[tokio::test]
    async fn readiness_drains_large_output_before_the_peer_accepts_remaining_input() {
        let (mut reader, mut writer, mut slave) = descriptors();
        let output = Mutex::new(Output::default());
        let (_, close) = watch::channel(false);
        let mut queued = fill_input(&mut writer);
        let peer = async {
            slave.write_all(&vec![b'v'; 4 * 1024 * 1024]).await.unwrap();
            let mut rest = [0; INPUT_LIMIT];
            while queued != 0 {
                let length = rest.len().min(queued);
                slave.read_exact(&mut rest[..length]).await.unwrap();
                assert!(rest[..length].iter().all(|byte| *byte == b'q'));
                queued -= length;
            }
            slave.read_exact(&mut rest).await.unwrap();
            assert!(rest.iter().all(|byte| *byte == b'x'));
            slave.write_all(b"DUPLEX_OK").await.unwrap();
            drop(slave);
        };
        let read = async {
            while !drain_output(&mut reader, &output).await.unwrap() {
                tokio::task::yield_now().await;
            }
        };
        let data = vec![b'x'; INPUT_LIMIT];
        tokio::time::timeout(INPUT_TIMEOUT, async {
            let (result, (), ()) = tokio::join!(input(&mut writer, &data, &close), peer, read);
            result.unwrap();
        })
        .await
        .unwrap();
        let mut output = output.lock().unwrap();
        assert_eq!(output.end, (4 * 1024 * 1024 + 9) as u64);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        assert!(output.bytes.make_contiguous().ends_with(b"DUPLEX_OK"));
    }

    #[tokio::test]
    async fn drained_readiness_waits_for_more_output_and_eof_finishes_reading() {
        let (mut reader, _writer, mut slave) = descriptors();
        let output = Mutex::new(Output::default());
        slave.write_all(b"ready").await.unwrap();
        assert!(!drain_output(&mut reader, &output).await.unwrap());
        assert_eq!(output.lock().unwrap().end, 5);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(25),
                drain_output(&mut reader, &output)
            )
            .await
            .is_err()
        );
        drop(slave);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                drain_output(&mut reader, &output)
            )
            .await
            .unwrap()
            .unwrap()
        );
    }

    #[tokio::test]
    async fn blocked_input_observes_close_without_waiting_for_its_deadline() {
        let (_reader, mut writer, _slave) = descriptors();
        // Fill the peer's unread socket buffer before exercising input cancellation.
        fill_input(&mut writer);
        let (closing, close) = watch::channel(false);
        let write = input(&mut writer, b"unread", &close);
        let cancel = async {
            tokio::task::yield_now().await;
            closing.send(true).unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_millis(100), async {
            tokio::join!(write, cancel)
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }
}
