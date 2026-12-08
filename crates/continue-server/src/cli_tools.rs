//! Built-in `latte-continue` CLI runtime, authenticated socket server, and watcher dispatcher.
use crate::{peer_sessions, runtime::db};
use anyhow::{Context, Result, bail};
use continue_protocol::{
    MAX_FRAME, PeerHostInfo, PeerWatchMode, SessionLiveStatus, SessionOverview, SessionSearchHit,
    SessionSendOutcome, SessionSummaryItem, SessionTurnDetail, SessionWatchOutcome,
    peer::{Query, QueryResult},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, time::Instant};
use tokio_util::codec::{FramedRead, LinesCodec};
use uuid::Uuid;

pub const ENV_SOCKET: &str = "LATTE_CONTINUE_SOCKET";
pub const ENV_TOKEN: &str = "LATTE_CONTINUE_TOKEN";
const ENDPOINT_DIR: &str = "cli";
const BIN_DIR_NAME: &str = "bin";
#[cfg(unix)]
const CLI_BINARY_NAME: &str = "latte-continue";
#[cfg(windows)]
const CLI_BINARY_NAME: &str = "latte-continue.exe";

static TOKENS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();

fn token_map() -> &'static Mutex<HashMap<PathBuf, String>> {
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hex_sha256(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

pub fn sign_session_token(daemon_secret: &str, session_id: &str) -> String {
    let mac = hex_sha256(&format!("{daemon_secret}:session:{session_id}"));
    format!("{session_id}:{mac}")
}

fn verify_caller_token(daemon_secret: &str, raw_token: &str) -> Option<Option<String>> {
    if let Some((session_id, mac)) = raw_token.rsplit_once(':')
        && !session_id.trim().is_empty()
    {
        let expected_mac = hex_sha256(&format!("{daemon_secret}:session:{session_id}"));
        if constant_time_eq(mac.as_bytes(), expected_mac.as_bytes()) {
            return Some(Some(session_id.to_owned()));
        }
    }
    if constant_time_eq(raw_token.as_bytes(), daemon_secret.as_bytes()) {
        return Some(None);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum CliCommand {
    Hosts,
    List {
        host: Option<String>,
        query: Option<String>,
        limit: u32,
        include_archived: bool,
    },
    Search {
        host: Option<String>,
        session: Option<String>,
        query: String,
        limit: u32,
    },
    Overview {
        reference: String,
        turn_offset: Option<u32>,
        turn_limit: Option<u32>,
    },
    Turn {
        reference: String,
        turn_index: u32,
    },
    Status {
        reference: String,
    },
    Wait {
        reference: String,
        timeout_secs: u64,
    },
    Send {
        reference: String,
        message: String,
    },
    Event {
        reference: String,
        text: String,
    },
    Watch {
        reference: String,
        mode: PeerWatchMode,
        note: Option<String>,
    },
}

impl CliCommand {
    fn client_timeout_secs(&self) -> u64 {
        let policy = crate::timeouts::current();
        match self {
            Self::Wait { timeout_secs, .. } => (*timeout_secs)
                .clamp(1, 300)
                .saturating_add(policy.client_control.as_secs()),
            Self::Send { .. } | Self::Event { .. } | Self::Watch { .. } => {
                policy.cli_mutation_timeout.as_secs()
            }
            _ => policy.cli_read_timeout.as_secs(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CliWireRequest {
    token: String,
    command: CliCommand,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CliWireResponse {
    Hosts {
        self_host_id: String,
        self_host_name: String,
        hosts: Vec<PeerHostInfo>,
    },
    Sessions {
        self_host_id: String,
        sessions: Vec<SessionSummaryItem>,
        warnings: Vec<String>,
    },
    Search {
        self_host_id: String,
        hits: Vec<SessionSearchHit>,
        warnings: Vec<String>,
    },
    Overview {
        self_host_id: String,
        self_host_name: String,
        overview: Box<SessionOverview>,
    },
    Turn {
        self_host_id: String,
        self_host_name: String,
        turn: Box<SessionTurnDetail>,
    },
    Status {
        self_host_id: String,
        self_host_name: String,
        status: Box<SessionLiveStatus>,
        timed_out: bool,
    },
    Delivered {
        outcome: Box<SessionSendOutcome>,
    },
    Watched {
        outcome: Box<SessionWatchOutcome>,
    },
    Error {
        message: String,
    },
}

#[cfg(windows)]
fn shim_matches(exe: &Path, shim: &Path) -> std::io::Result<bool> {
    let meta = match shim.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.is_file()
        || latte_work_platform::fs::is_link(&meta)
        || meta.len() != exe.metadata()?.len()
    {
        return Ok(false);
    }
    let shim = latte_work_platform::fs::open_regular_file(shim)?;
    let exe = std::fs::File::open(exe)?;
    if latte_work_windows_security::file_identity(&shim)?
        == latte_work_windows_security::file_identity(&exe)?
    {
        return Ok(true);
    }
    fn digest(mut file: std::fs::File) -> std::io::Result<sha2::digest::Output<Sha256>> {
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        Ok(hash.finalize())
    }
    Ok(digest(shim)? == digest(exe)?)
}

/// Provision the agent CLI and bind its private endpoint before issuing session tokens.
pub async fn provision_and_bind(state_dir: &Path) -> Result<latte_work_platform::ipc::Listener> {
    use latte_work_platform::{fs::PrivateDir, ipc::Endpoint};
    let canonical = state_dir.canonicalize()?;
    let private_bin = PrivateDir::prepare(&canonical.join(BIN_DIR_NAME))?;
    let exe = std::env::current_exe()?;
    let shim = private_bin.path().join(CLI_BINARY_NAME);
    #[cfg(unix)]
    if std::fs::read_link(&shim).ok().as_ref() != Some(&exe) {
        let staging = tempfile::tempdir_in(private_bin.path())?;
        let link = staging.path().join(CLI_BINARY_NAME);
        std::os::unix::fs::symlink(&exe, &link)?;
        std::fs::rename(link, &shim)?;
    }
    #[cfg(windows)]
    if !shim_matches(&exe, &shim)? {
        // Prefer a link to the current image. A private staged copy also supports
        // installs on a different volume. Rename publishes only a complete image.
        let staging = tempfile::tempdir_in(private_bin.path())?;
        let staged = staging.path().join(CLI_BINARY_NAME);
        if std::fs::hard_link(&exe, &staged).is_err() {
            std::fs::copy(&exe, &staged)?;
        }
        std::fs::rename(staged, &shim)?;
    }
    let private_ipc = PrivateDir::prepare(&canonical.join(ENDPOINT_DIR))?;
    let listener = Endpoint::prepare(private_ipc.path())?.bind().await?;
    let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    token_map()
        .lock()
        .map_err(|_| anyhow::anyhow!("内部 CLI 令牌锁异常"))?
        .insert(canonical, secret);
    Ok(listener)
}

pub fn cleanup_token(state_dir: &Path) {
    if let Ok(canonical) = state_dir.canonicalize()
        && let Ok(mut guard) = token_map().lock()
    {
        guard.remove(&canonical);
    }
}

/// Returns true only when `serve()` has provisioned CLI tools in `settings_dir`.
pub fn is_provisioned(settings_dir: &Path) -> bool {
    if settings_dir.as_os_str().is_empty() {
        return false;
    }
    let Ok(canonical) = settings_dir.canonicalize() else {
        return false;
    };
    token_map()
        .lock()
        .ok()
        .is_some_and(|guard| guard.contains_key(&canonical))
        && canonical.join(BIN_DIR_NAME).join(CLI_BINARY_NAME).exists()
}

/// Returns true when both `serve()` CLI tools are provisioned AND the built-in
/// `Continue Sessions` platform skill is enabled on this host.
pub fn is_sessions_tool_active(settings_dir: &Path) -> bool {
    is_provisioned(settings_dir)
        && crate::skills::is_platform_skill_enabled(
            settings_dir,
            crate::skills::BUILTIN_SESSIONS_ID,
        )
}

/// Pre-allowed `latte-continue` subcommands for Claude private launch settings.
/// Actual session access remains strictly gated by per-session HMAC tokens and `@` grants.
pub fn claude_allowed_tools() -> Vec<String> {
    vec![
        "Bash(latte-continue hosts*)".into(),
        "Bash(latte-continue list*)".into(),
        "Bash(latte-continue ls*)".into(),
        "Bash(latte-continue search*)".into(),
        "Bash(latte-continue show*)".into(),
        "Bash(latte-continue overview*)".into(),
        "Bash(latte-continue turn*)".into(),
        "Bash(latte-continue status*)".into(),
        "Bash(latte-continue wait*)".into(),
        "Bash(latte-continue send*)".into(),
        "Bash(latte-continue event*)".into(),
        "Bash(latte-continue notify*)".into(),
        "Bash(latte-continue watch*)".into(),
    ]
}

/// Inject `PATH` (`state_dir/bin` prepended), `LATTE_CONTINUE_SOCKET`, and a session-scoped
/// `LATTE_CONTINUE_TOKEN` into a supervised Agent child process when `Continue Sessions` is enabled.
pub fn configure_agent_command(
    command: &mut tokio::process::Command,
    settings_dir: &Path,
    session_id: &str,
) {
    if !is_sessions_tool_active(settings_dir) {
        return;
    }
    let Ok(canonical) = settings_dir.canonicalize() else {
        return;
    };
    let Some(secret) = token_map()
        .lock()
        .ok()
        .and_then(|guard| guard.get(&canonical).cloned())
    else {
        return;
    };
    let bin_dir = canonical.join(BIN_DIR_NAME);
    if !bin_dir.join(CLI_BINARY_NAME).exists() {
        return;
    }
    #[cfg(windows)]
    let bin_dir = crate::agent_environment::cli_path(&bin_dir);
    let existing_path = command
        .as_std()
        .get_envs()
        .find(|(k, _)| {
            if cfg!(windows) {
                k.eq_ignore_ascii_case("PATH")
            } else {
                *k == "PATH"
            }
        })
        .and_then(|(_, v)| v.map(ToOwned::to_owned))
        .or_else(|| crate::agent_environment::variable("PATH"))
        .or_else(|| std::env::var_os("PATH"));
    let paths = existing_path
        .as_deref()
        .map(std::env::split_paths)
        .into_iter()
        .flatten();
    let Ok(joined) = std::env::join_paths(std::iter::once(bin_dir).chain(paths)) else {
        return;
    };
    let session_token = if session_id.trim().is_empty() {
        secret
    } else {
        sign_session_token(&secret, session_id.trim())
    };
    command.env("PATH", joined);
    command.env(ENV_SOCKET, canonical.join(ENDPOINT_DIR));
    command.env(ENV_TOKEN, session_token);
}

pub(crate) async fn handle_cli_connection(
    stream: latte_work_platform::ipc::Stream,
    state_dir: PathBuf,
    service: crate::Service,
) -> Result<()> {
    let secret = token_map()
        .lock()
        .ok()
        .and_then(|guard| guard.get(&state_dir).cloned())
        .context("内部 CLI 令牌未就绪")?;

    let caller_liveness = peer_sessions::CallerLiveness::from_stream(&stream)?;
    let _release_liveness = peer_sessions::ReleaseCallerLiveness(caller_liveness.clone());
    let (reader, mut writer) = stream.into_split();
    let mut lines = FramedRead::new(reader, LinesCodec::new_with_max_length(128 * 1024));
    let Some(line) = tokio::time::timeout(Duration::from_secs(5), lines.next()).await? else {
        return Ok(());
    };
    let line = line?;
    let response = if !crate::skills::is_platform_skill_enabled(
        &state_dir,
        crate::skills::BUILTIN_SESSIONS_ID,
    ) {
        CliWireResponse::Error {
            message:
                "当前主机已在「技能 → 平台内置」中禁用 Continue Sessions，请重新启用后再调用对话工具"
                    .into(),
        }
    } else {
        match serde_json::from_str::<CliWireRequest>(&line) {
            Ok(req) => match verify_caller_token(&secret, &req.token) {
                Some(caller_session_id) => {
                    dispatch_cli_command(
                        req.command,
                        caller_session_id.as_deref(),
                        &service,
                        &caller_liveness,
                    )
                    .await
                }
                None => CliWireResponse::Error {
                    message: "latte-continue 会话令牌无效或已过期".into(),
                },
            },
            Err(error) => CliWireResponse::Error {
                message: format!("latte-continue 请求格式无效：{error}"),
            },
        }
    };
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() > MAX_FRAME {
        bytes = serde_json::to_vec(&CliWireResponse::Error {
            message: "对话内容超出单次读取上限，请缩小轮次范围或按轮次读取".into(),
        })?;
    }
    bytes.push(b'\n');
    tokio::time::timeout(Duration::from_secs(10), writer.write_all(&bytes)).await??;
    writer.flush().await?;
    Ok(())
}

async fn dispatch_cli_command(
    command: CliCommand,
    caller_session_id: Option<&str>,
    service: &crate::Service,
    caller_liveness: &peer_sessions::CallerLiveness,
) -> CliWireResponse {
    let (self_host_id, self_host_name) = service.peer_hub.self_identity();
    match command {
        CliCommand::Hosts => {
            match peer_sessions::federated_hosts(&service.database, &service.peer_hub).await {
                Ok(hosts) => CliWireResponse::Hosts {
                    self_host_id,
                    self_host_name,
                    hosts,
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::List {
            host,
            query,
            limit,
            include_archived,
        } => {
            match peer_sessions::federated_list(
                service,
                caller_session_id,
                host,
                query,
                limit,
                include_archived,
            )
            .await
            {
                Ok((sessions, warnings)) => CliWireResponse::Sessions {
                    self_host_id,
                    sessions,
                    warnings,
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Search {
            host,
            session,
            query,
            limit,
        } => {
            let (effective_host, effective_session) = if let Some(raw_ref) = session {
                match peer_sessions::parse_session_ref(&raw_ref) {
                    Ok((parsed_host, sid)) => (host.or(parsed_host), Some(sid)),
                    Err(error) => {
                        return CliWireResponse::Error {
                            message: format!("{error:#}"),
                        };
                    }
                }
            } else {
                (host, None)
            };
            match peer_sessions::federated_search(
                service,
                caller_session_id,
                effective_host,
                effective_session,
                query,
                limit,
            )
            .await
            {
                Ok((hits, warnings)) => CliWireResponse::Search {
                    self_host_id,
                    hits,
                    warnings,
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Overview {
            reference,
            turn_offset,
            turn_limit,
        } => {
            match peer_sessions::federated_overview(
                &service.database,
                &service.providers,
                &service.peer_hub,
                caller_session_id,
                &reference,
                turn_offset,
                turn_limit,
            )
            .await
            {
                Ok(overview) => CliWireResponse::Overview {
                    self_host_id,
                    self_host_name,
                    overview: Box::new(overview),
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Turn {
            reference,
            turn_index,
        } => {
            match peer_sessions::federated_turn(
                &service.database,
                &service.providers,
                &service.peer_hub,
                caller_session_id,
                &reference,
                turn_index,
            )
            .await
            {
                Ok(turn) => CliWireResponse::Turn {
                    self_host_id,
                    self_host_name,
                    turn: Box::new(turn),
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Status { reference } => {
            match peer_sessions::federated_status(
                &service.database,
                &service.runs,
                &service.providers,
                &service.peer_hub,
                caller_session_id,
                &reference,
            )
            .await
            {
                Ok(status) => CliWireResponse::Status {
                    self_host_id,
                    self_host_name,
                    status: Box::new(status),
                    timed_out: false,
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Wait {
            reference,
            timeout_secs,
        } => {
            let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 300));
            loop {
                match peer_sessions::federated_status(
                    &service.database,
                    &service.runs,
                    &service.providers,
                    &service.peer_hub,
                    caller_session_id,
                    &reference,
                )
                .await
                {
                    Ok(status) => {
                        let queue_settled = status.queued_messages == 0 || status.queue_paused;
                        let done = (!status.meta.status.active()
                            && !status.agent_session_busy
                            && queue_settled)
                            || status.pending_approval
                            || status.pending_question;
                        if done {
                            return CliWireResponse::Status {
                                self_host_id,
                                self_host_name,
                                status: Box::new(status),
                                timed_out: false,
                            };
                        }
                        if Instant::now() >= deadline {
                            return CliWireResponse::Status {
                                self_host_id,
                                self_host_name,
                                status: Box::new(status),
                                timed_out: true,
                            };
                        }
                    }
                    Err(error) => {
                        return CliWireResponse::Error {
                            message: format!("{error:#}"),
                        };
                    }
                }
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
        CliCommand::Send { reference, message } => {
            let Some(caller_id) = caller_session_id else {
                return CliWireResponse::Error {
                    message: "当前调用缺少源对话身份，无法跨会话发送消息".into(),
                };
            };
            let start_deadline =
                tokio::time::Instant::now() + peer_sessions::PeerHub::MUTATION_START_BUDGET;
            let result = async {
                let (host_sel, target_sid) = peer_sessions::parse_session_ref(&reference)?;
                peer_sessions::require_session_grant(
                    &service.database,
                    &service.peer_hub,
                    Some(caller_id),
                    host_sel.as_deref(),
                    &target_sid,
                )?;
                let redactor = peer_sessions::host_redactor(&service.providers);
                let caller = db(&service.database, |store| {
                    peer_sessions::caller_provenance(
                        store,
                        &redactor,
                        &self_host_id,
                        &self_host_name,
                        caller_id,
                    )
                })?;
                if host_sel.as_deref().is_none_or(|sel| {
                    sel.eq_ignore_ascii_case("self")
                        || sel == self_host_id
                        || sel.eq_ignore_ascii_case(&self_host_name)
                }) && target_sid == caller_id
                {
                    bail!("不能向当前对话自身发送跨会话消息");
                }
                if caller_liveness.is_disconnected()
                    || tokio::time::Instant::now() >= start_deadline
                {
                    bail!("跨会话消息投递准备超时，消息未发送；请稍后重试");
                }
                let redacted_message = peer_sessions::redact_outbound_text(&redactor, &message);
                crate::deliver_caller_message(
                    service,
                    host_sel,
                    target_sid,
                    None,
                    caller,
                    redacted_message,
                    (Some(start_deadline), caller_liveness),
                )
                .await
            }
            .await;
            match result {
                Ok(outcome) => CliWireResponse::Delivered {
                    outcome: Box::new(outcome),
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Event { reference, text } => {
            let Some(caller_id) = caller_session_id else {
                return CliWireResponse::Error {
                    message: "当前调用缺少源对话身份，无法跨会话发送事件".into(),
                };
            };
            let start_deadline =
                tokio::time::Instant::now() + peer_sessions::PeerHub::MUTATION_START_BUDGET;
            match peer_sessions::federated_deliver_notice(
                &service.database,
                &service.providers,
                &service.peer_hub,
                caller_id,
                &reference,
                &text,
                (Some(start_deadline), caller_liveness),
            )
            .await
            {
                Ok(outcome) => CliWireResponse::Delivered {
                    outcome: Box::new(outcome),
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
        CliCommand::Watch {
            reference,
            mode,
            note,
        } => {
            let Some(caller_id) = caller_session_id else {
                return CliWireResponse::Error {
                    message: "当前调用缺少源对话身份，无法订阅完成通知".into(),
                };
            };
            let start_deadline =
                tokio::time::Instant::now() + peer_sessions::PeerHub::MUTATION_START_BUDGET;
            match peer_sessions::federated_watch(
                service,
                caller_id,
                &reference,
                mode,
                note,
                (Some(start_deadline), caller_liveness),
            )
            .await
            {
                Ok(outcome) => CliWireResponse::Watched {
                    outcome: Box::new(outcome),
                },
                Err(error) => CliWireResponse::Error {
                    message: format!("{error:#}"),
                },
            }
        }
    }
}

/// Background dispatcher that settles one-shot `peer_session_watchers` when target turns complete.
pub(crate) async fn run_watcher_loop(service: crate::Service) {
    let mut cursor = (0.0f64, String::new());
    let mut reconnect_rx = service.peer_hub.subscribe_reconnect();
    let _ = *reconnect_rx.borrow_and_update();
    loop {
        if !service.peer_hub.has_active_watchers() {
            service.peer_hub.wait_watchers_activated().await;
            cursor = (0.0, String::new());
        } else {
            let reconnected = if reconnect_rx.has_changed().unwrap_or(false) {
                let _ = *reconnect_rx.borrow_and_update();
                true
            } else {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(350)) => false,
                    changed = reconnect_rx.changed() => {
                        let _ = *reconnect_rx.borrow_and_update();
                        changed.is_ok()
                    }
                }
            };
            if reconnected {
                cursor = (0.0, String::new());
                let _ = db(&service.database, |store| {
                    peer_sessions::reset_watcher_backoffs(store);
                    Ok(())
                });
            }
        }
        let (self_id, self_name) = service.peer_hub.self_identity();
        let redactor = peer_sessions::host_redactor(&service.providers);
        let (ready, has_remaining) = db(&service.database, |store| {
            peer_sessions::collect_ready_watchers(
                store,
                &service.runs,
                &redactor,
                (&self_id, &self_name),
                &mut cursor,
            )
        })
        .unwrap_or_else(|_| (Vec::new(), true));

        if !has_remaining && ready.is_empty() {
            service.peer_hub.set_watchers_active(false);
            if db(&service.database, peer_sessions::has_any_watchers).unwrap_or(false) {
                service.peer_hub.activate_watchers();
            }
            continue;
        }

        for item in ready {
            let sub_is_self = item.subscriber_host_id == self_id
                || item.subscriber_host_id.eq_ignore_ascii_case("self")
                || (self_id == "local"
                    && (item.subscriber_host_id.eq_ignore_ascii_case("local")
                        || item.subscriber_host_id == "本机"));

            let outcome = match item.mode {
                PeerWatchMode::Notice => {
                    let watcher_notice_id = format!("watcher-{}", item.id);
                    if sub_is_self {
                        match db(&service.database, |store| {
                            peer_sessions::deliver_local_notice_idempotent(
                                store,
                                &redactor,
                                &self_id,
                                &item.subscriber_session_id,
                                &item.caller,
                                &item.summary_text,
                                (false, Some(&watcher_notice_id)),
                            )
                        }) {
                            Ok(_) => peer_sessions::WatcherDelivery::Delivered,
                            Err(err) => {
                                peer_sessions::classify_delivery_error(None, &format!("{err:#}"))
                            }
                        }
                    } else if service.peer_hub.has_bridge() {
                        match service
                            .peer_hub
                            .query(Query::DeliverNotice {
                                host_id: item.subscriber_host_id.clone(),
                                session_id: item.subscriber_session_id.clone(),
                                caller: item.caller.clone(),
                                text: item.summary_text.clone(),
                                notice_id: Some(watcher_notice_id),
                            })
                            .await
                        {
                            Ok(QueryResult::Delivered { .. }) => {
                                peer_sessions::WatcherDelivery::Delivered
                            }
                            Ok(QueryResult::Error { code, message }) => {
                                peer_sessions::classify_delivery_error(Some(&code), &message)
                            }
                            Ok(_) | Err(_) => peer_sessions::WatcherDelivery::TransientFailure,
                        }
                    } else {
                        peer_sessions::WatcherDelivery::TransientFailure
                    }
                }
                PeerWatchMode::Wake => match crate::deliver_caller_message(
                    &service,
                    Some(item.subscriber_host_id.clone()),
                    item.subscriber_session_id.clone(),
                    Some(format!("watcher-{}", item.id)),
                    item.caller.clone(),
                    item.summary_text.clone(),
                    (None, &peer_sessions::CallerLiveness::none()),
                )
                .await
                {
                    Ok(_) => peer_sessions::WatcherDelivery::Delivered,
                    Err(err) => peer_sessions::classify_delivery_error(None, &format!("{err:#}")),
                },
            };
            let _ = db(&service.database, |store| {
                peer_sessions::record_watcher_delivery(store, &item.id, item.retries, outcome);
                Ok(())
            });
        }
    }
}

fn neutralize_closing_tags(text: &str) -> String {
    text.replace(
        "</continue-session-reference>",
        "<\\/continue-session-reference>",
    )
}

fn print_usage() {
    println!(
        "Usage: latte-continue <command> [options]\n\n\
         Continue conversation tools (scoped to explicitly @-referenced conversations):\n  \
         hosts                                              List connected & cached hosts\n  \
         list [--host <host|all>] [--query <q>] [--limit N] List @-authorized conversations\n  \
         search <query> [--host <host|all>] [--session REF] Search across @-authorized sessions\n  \
         show <REF> [--turn-offset N] [--turn-limit N]      Read session overview & turns\n  \
         turn <REF> <turn_index>                            Inspect a 1-based turn's tools/changes/subagents\n  \
         status <REF>                                       Query live execution, queue, and prompt state\n  \
         wait <REF> [--timeout <sec>]                       Wait for an active turn to finish or pause\n  \
         send <REF> <message>                               Send a message (wakes idle or queues if running)\n  \
         event <REF> <notice>                               Append a Notice event & mark unread without waking\n  \
         watch <REF> [--mode notice|wake] [--note <text>]   Notify or wake this session when <REF> completes\n\n\
         <REF> accepts `session://<host>/<session_id>`, `<host>/<session_id>`, or `<session_id>`.\n\
         Pass `--json` to emit machine-readable JSON."
    );
}

fn parse_cli_args(args: &[String]) -> Result<(Option<CliCommand>, bool)> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        return Ok((None, false));
    }
    let mut json_out = false;
    let mut filtered = Vec::new();
    for arg in args {
        if arg == "--json" {
            json_out = true;
        } else {
            filtered.push(arg.clone());
        }
    }
    if filtered.is_empty() {
        return Ok((None, json_out));
    }
    match filtered[0].as_str() {
        "hosts" => Ok((Some(CliCommand::Hosts), json_out)),
        "list" | "ls" => {
            let mut host = None;
            let mut query = None;
            let mut limit = 30u32;
            let mut include_archived = false;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--host" | "-H" => {
                        i += 1;
                        host = Some(filtered.get(i).context("--host 缺少参数")?.clone());
                    }
                    "--query" | "-q" => {
                        i += 1;
                        query = Some(filtered.get(i).context("--query 缺少参数")?.clone());
                    }
                    "--limit" | "-n" => {
                        i += 1;
                        limit = filtered
                            .get(i)
                            .context("--limit 缺少参数")?
                            .parse()
                            .context("--limit 需为正整数")?;
                    }
                    "--include-archived" => include_archived = true,
                    other if !other.starts_with('-') && query.is_none() => {
                        query = Some(other.to_owned());
                    }
                    other => bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法"),
                }
                i += 1;
            }
            Ok((
                Some(CliCommand::List {
                    host,
                    query,
                    limit,
                    include_archived,
                }),
                json_out,
            ))
        }
        "search" => {
            let mut host = None;
            let mut session = None;
            let mut query_parts = Vec::new();
            let mut limit = 20u32;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--host" | "-H" => {
                        i += 1;
                        host = Some(filtered.get(i).context("--host 缺少参数")?.clone());
                    }
                    "--session" | "-s" => {
                        i += 1;
                        session = Some(filtered.get(i).context("--session 缺少参数")?.clone());
                    }
                    "--limit" | "-n" => {
                        i += 1;
                        limit = filtered
                            .get(i)
                            .context("--limit 缺少参数")?
                            .parse()
                            .context("--limit 需为正整数")?;
                    }
                    other if other.starts_with('-') => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    word => query_parts.push(word.to_owned()),
                }
                i += 1;
            }
            let query = query_parts.join(" ");
            if query.trim().is_empty() {
                bail!("`latte-continue search` 需要提供搜索关键词");
            }
            Ok((
                Some(CliCommand::Search {
                    host,
                    session,
                    query,
                    limit,
                }),
                json_out,
            ))
        }
        "show" | "overview" => {
            let mut reference = None;
            let mut turn_offset = None;
            let mut turn_limit = None;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--turn-offset" | "--offset" => {
                        i += 1;
                        turn_offset = Some(
                            filtered
                                .get(i)
                                .context("--turn-offset 缺少参数")?
                                .parse()
                                .context("--turn-offset 需为正整数")?,
                        );
                    }
                    "--turn-limit" | "--limit" | "-n" => {
                        i += 1;
                        turn_limit = Some(
                            filtered
                                .get(i)
                                .context("--turn-limit 缺少参数")?
                                .parse()
                                .context("--turn-limit 需为正整数")?,
                        );
                    }
                    other if other.starts_with('-') => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    val if reference.is_none() => reference = Some(val.to_owned()),
                    other => bail!("多余的位置参数 `{other}`"),
                }
                i += 1;
            }
            let reference = reference.context(
                "`latte-continue show` 需要提供 `<host>/<session_id>` 或 `<session_id>`",
            )?;
            Ok((
                Some(CliCommand::Overview {
                    reference,
                    turn_offset,
                    turn_limit,
                }),
                json_out,
            ))
        }
        "turn" => {
            let mut positional = Vec::new();
            let mut i = 1;
            while i < filtered.len() {
                let arg = &filtered[i];
                if arg == "--turn" || arg == "-t" {
                    i += 1;
                    positional.push(filtered.get(i).context("--turn 缺少参数")?.clone());
                } else if arg.starts_with('-') {
                    bail!("未知参数 `{arg}`；运行 `latte-continue --help` 查看用法");
                } else {
                    positional.push(arg.clone());
                }
                i += 1;
            }
            if positional.len() != 2 {
                bail!("用法：latte-continue turn <host/session_id> <1-based-turn-index>");
            }
            let turn_index: u32 = positional[1]
                .parse()
                .context("轮次编号需为从 1 开始的正整数")?;
            Ok((
                Some(CliCommand::Turn {
                    reference: positional[0].clone(),
                    turn_index,
                }),
                json_out,
            ))
        }
        "status" => {
            if filtered.len() != 2 || filtered[1].starts_with('-') {
                bail!("用法：latte-continue status <REF>");
            }
            Ok((
                Some(CliCommand::Status {
                    reference: filtered[1].clone(),
                }),
                json_out,
            ))
        }
        "wait" => {
            let mut reference = None;
            let mut timeout_secs = 60u64;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--timeout" | "-t" => {
                        i += 1;
                        let raw = filtered.get(i).context("--timeout 缺少参数")?;
                        let cleaned = raw.trim().trim_end_matches('s');
                        timeout_secs = cleaned
                            .parse()
                            .context("--timeout 需为正整数秒（如 30 或 30s）")?;
                    }
                    other if other.starts_with('-') => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    val if reference.is_none() => reference = Some(val.to_owned()),
                    other => bail!("多余的位置参数 `{other}`"),
                }
                i += 1;
            }
            let reference =
                reference.context("用法：latte-continue wait <REF> [--timeout <sec>]")?;
            Ok((
                Some(CliCommand::Wait {
                    reference,
                    timeout_secs,
                }),
                json_out,
            ))
        }
        "send" => {
            let mut reference = None;
            let mut message_parts = Vec::new();
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--message" | "-m" => {
                        i += 1;
                        message_parts.push(filtered.get(i).context("--message 缺少参数")?.clone());
                    }
                    "--" => {
                        message_parts.extend(filtered[i + 1..].iter().cloned());
                        break;
                    }
                    other if other.starts_with('-') && reference.is_none() => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    val if reference.is_none() => reference = Some(val.to_owned()),
                    word => message_parts.push(word.to_owned()),
                }
                i += 1;
            }
            let reference = reference.context("用法：latte-continue send <REF> <message>")?;
            let message = message_parts.join(" ");
            if message.trim().is_empty() {
                bail!("`latte-continue send` 需要提供要发送的消息正文");
            }
            Ok((Some(CliCommand::Send { reference, message }), json_out))
        }
        "event" | "notify" => {
            let mut reference = None;
            let mut text_parts = Vec::new();
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--message" | "-m" | "--text" => {
                        i += 1;
                        text_parts.push(filtered.get(i).context("--message 缺少参数")?.clone());
                    }
                    "--" => {
                        text_parts.extend(filtered[i + 1..].iter().cloned());
                        break;
                    }
                    other if other.starts_with('-') && reference.is_none() => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    val if reference.is_none() => reference = Some(val.to_owned()),
                    word => text_parts.push(word.to_owned()),
                }
                i += 1;
            }
            let reference = reference.context("用法：latte-continue event <REF> <notice>")?;
            let text = text_parts.join(" ");
            if text.trim().is_empty() {
                bail!("`latte-continue event` 需要提供通知事件文本");
            }
            Ok((Some(CliCommand::Event { reference, text }), json_out))
        }
        "watch" => {
            let mut reference = None;
            let mut mode = PeerWatchMode::Notice;
            let mut note = None;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--mode" => {
                        i += 1;
                        let raw = filtered.get(i).context("--mode 缺少参数")?;
                        mode = match raw.to_ascii_lowercase().as_str() {
                            "notice" => PeerWatchMode::Notice,
                            "wake" => PeerWatchMode::Wake,
                            _ => bail!("`--mode` 仅支持 `notice` 或 `wake`"),
                        };
                    }
                    "--wake" => mode = PeerWatchMode::Wake,
                    "--notice" => mode = PeerWatchMode::Notice,
                    "--note" | "-m" => {
                        i += 1;
                        note = Some(filtered.get(i).context("--note 缺少参数")?.clone());
                    }
                    other if other.starts_with('-') => {
                        bail!("未知参数 `{other}`；运行 `latte-continue --help` 查看用法");
                    }
                    val if reference.is_none() => reference = Some(val.to_owned()),
                    other => bail!("多余的位置参数 `{other}`"),
                }
                i += 1;
            }
            let reference = reference
                .context("用法：latte-continue watch <REF> [--mode notice|wake] [--note <text>]")?;
            Ok((
                Some(CliCommand::Watch {
                    reference,
                    mode,
                    note,
                }),
                json_out,
            ))
        }
        other => bail!("未知子命令 `{other}`；运行 `latte-continue --help` 查看用法"),
    }
}

/// Client entrypoint executed when invoked as `latte-continue <subcommand> ...`.
pub async fn run_cli(args: Vec<String>) -> Result<()> {
    let (Some(command), json_out) = parse_cli_args(&args)? else {
        print_usage();
        return Ok(());
    };
    let read_timeout = Duration::from_secs(command.client_timeout_secs());
    let socket = std::env::var_os(ENV_SOCKET)
        .map(PathBuf::from)
        .context("当前环境未注入 LATTE_CONTINUE_SOCKET；此工具仅供 Continue 会话内部调用（或当前主机已禁用 Continue Sessions 技能）")?;
    let token = std::env::var(ENV_TOKEN)
        .context("当前环境未注入 LATTE_CONTINUE_TOKEN；此工具仅供 Continue 会话内部调用（或当前主机已禁用 Continue Sessions 技能）")?;

    let stream = latte_work_platform::ipc::Endpoint::open(&socket)?
        .connect(Duration::from_secs(5))
        .await?;
    let (reader, mut writer) = stream.into_split();
    let mut req_bytes = serde_json::to_vec(&CliWireRequest { token, command })?;
    req_bytes.push(b'\n');
    writer.write_all(&req_bytes).await?;
    writer.flush().await?;

    let mut lines = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_FRAME));
    let line = tokio::time::timeout(read_timeout, lines.next())
        .await
        .context("等待 Continue 会话服务响应超时")?
        .context("Continue 内部会话服务提前关闭连接")??;
    let resp: CliWireResponse = serde_json::from_str(&line)?;

    if let CliWireResponse::Error { message } = resp {
        bail!("{message}");
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    render_human(resp);
    Ok(())
}

fn render_human(resp: CliWireResponse) {
    match resp {
        CliWireResponse::Hosts {
            self_host_id,
            self_host_name,
            hosts,
        } => {
            println!("Current execution host: {self_host_name} ({self_host_id})");
            for h in hosts {
                let state = if h.connected {
                    "connected"
                } else {
                    "offline-cached"
                };
                let marker = if h.is_self { " [current]" } else { "" };
                println!("- {} ({}) · {}{}", h.host_name, h.host_id, state, marker);
            }
        }
        CliWireResponse::Sessions {
            self_host_id,
            sessions,
            warnings,
        } => {
            for w in warnings {
                eprintln!("Warning: {w}");
            }
            if sessions.is_empty() {
                println!("No authorized @-referenced conversations found.");
                return;
            }
            for s in sessions {
                let cross = if s.host_id != self_host_id {
                    format!(" [remote: {}]", s.host_name)
                } else {
                    String::new()
                };
                println!(
                    "- {}/{} | {:?} | {}{} | project: {} ({})",
                    s.host_id,
                    s.session_id,
                    s.status,
                    neutralize_closing_tags(&s.title),
                    cross,
                    neutralize_closing_tags(&s.project_name),
                    s.project_path
                );
            }
        }
        CliWireResponse::Search {
            self_host_id,
            hits,
            warnings,
        } => {
            for w in warnings {
                eprintln!("Warning: {w}");
            }
            if hits.is_empty() {
                println!("No matches found.");
                return;
            }
            for hit in hits {
                let turn_tag = hit
                    .turn_index
                    .map_or_else(|| "meta".into(), |t| format!("turn {t}"));
                let cross = if hit.meta.host_id != self_host_id {
                    format!(" [remote: {}]", hit.meta.host_name)
                } else {
                    String::new()
                };
                let cache_tag = if hit.cached_fallback {
                    " [cached-snapshot]"
                } else {
                    ""
                };
                println!(
                    "- {}/{} ({}, {}){}{} — {}\n  {}",
                    hit.meta.host_id,
                    hit.meta.session_id,
                    turn_tag,
                    hit.match_kind,
                    cross,
                    cache_tag,
                    neutralize_closing_tags(&hit.meta.title),
                    neutralize_closing_tags(&hit.snippet)
                );
            }
        }
        CliWireResponse::Overview {
            self_host_id,
            self_host_name,
            overview,
        } => {
            let meta = &overview.meta;
            let cross_note = if meta.host_id != self_host_id {
                format!(
                    " [external host; current execution host is {self_host_name} ({self_host_id})]"
                )
            } else {
                String::new()
            };
            let source_mode = if overview.cached_fallback {
                "cached-snapshot"
            } else {
                "live"
            };
            println!(
                "<continue-session-reference\n  ref=\"session://{}/{}\"\n  title={:?}\n  origin_host=\"{} ({}){}\"\n  origin_project=\"{} ({})\"\n  agent=\"{}\"\n  status=\"{:?}\"\n  source=\"{}\"\n  total_turns=\"{}\">",
                meta.host_id,
                meta.session_id,
                neutralize_closing_tags(&meta.title),
                neutralize_closing_tags(&meta.host_name),
                meta.host_id,
                cross_note,
                neutralize_closing_tags(&meta.project_name),
                meta.project_path,
                meta.agent,
                meta.status,
                source_mode,
                overview.total_turns
            );
            for turn in &overview.turns {
                println!(
                    "\n## Turn {}/{} [tools: {}, changed_files: {}, subagents: {}]",
                    turn.turn_index,
                    overview.total_turns,
                    turn.tool_count,
                    turn.changed_files,
                    turn.subagent_count
                );
                println!("User:\n{}", neutralize_closing_tags(&turn.user_text));
                if !turn.assistant_text.is_empty() {
                    println!(
                        "\nAssistant:\n{}",
                        neutralize_closing_tags(&turn.assistant_text)
                    );
                }
            }
            if !overview.subagents.is_empty() {
                println!("\n## Subagents");
                for sub in &overview.subagents {
                    println!(
                        "- {} ({:?}): {}",
                        neutralize_closing_tags(&sub.title),
                        sub.status,
                        neutralize_closing_tags(sub.summary.as_deref().unwrap_or("(no summary)"))
                    );
                }
            }
            println!(
                "\n(Use `latte-continue turn {}/{} <turn_index>` to inspect tool summaries and changed files for a specific turn.)",
                meta.host_id, meta.session_id
            );
            println!("</continue-session-reference>");
        }
        CliWireResponse::Turn {
            self_host_id,
            self_host_name,
            turn,
        } => {
            let meta = &turn.meta;
            let cross_note = if meta.host_id != self_host_id {
                format!(
                    " [external host; current execution host is {self_host_name} ({self_host_id})]"
                )
            } else {
                String::new()
            };
            let source_mode = if turn.cached_fallback {
                "cached-snapshot"
            } else {
                "live"
            };
            println!(
                "<continue-session-reference\n  ref=\"session://{}/{}\"\n  turn=\"{}/{}\"\n  title={:?}\n  origin_host=\"{} ({}){}\"\n  origin_project=\"{} ({})\"\n  source=\"{}\">",
                meta.host_id,
                meta.session_id,
                turn.turn_index,
                turn.total_turns,
                neutralize_closing_tags(&meta.title),
                neutralize_closing_tags(&meta.host_name),
                meta.host_id,
                cross_note,
                neutralize_closing_tags(&meta.project_name),
                meta.project_path,
                source_mode
            );
            println!("### User\n{}", neutralize_closing_tags(&turn.user_text));
            if !turn.assistant_text.is_empty() {
                println!(
                    "\n### Assistant\n{}",
                    neutralize_closing_tags(&turn.assistant_text)
                );
            }
            if !turn.tools.is_empty() {
                println!("\n### Tool Summary ({})", turn.tools.len());
                for t in &turn.tools {
                    let status = if t.is_error { "error" } else { "ok" };
                    println!(
                        "- [{}] {} ({})",
                        status,
                        neutralize_closing_tags(&t.name),
                        neutralize_closing_tags(&t.input_summary)
                    );
                    if let Some(out) = &t.output_summary {
                        println!("  output: {}", neutralize_closing_tags(out));
                    }
                }
            }
            if !turn.changed_files.is_empty() {
                println!("\n### Changed Files ({})", turn.changed_files.len());
                for f in &turn.changed_files {
                    println!(
                        "- {} ({}, +{} -{})",
                        neutralize_closing_tags(&f.path),
                        f.status,
                        f.added.unwrap_or(0),
                        f.removed.unwrap_or(0)
                    );
                }
            }
            if !turn.subagents.is_empty() {
                println!("\n### Subagent Conclusions");
                for sub in &turn.subagents {
                    println!(
                        "- {} ({:?}): {}",
                        neutralize_closing_tags(&sub.title),
                        sub.status,
                        neutralize_closing_tags(sub.summary.as_deref().unwrap_or("(no summary)"))
                    );
                }
            }
            println!("</continue-session-reference>");
        }
        CliWireResponse::Status {
            self_host_id,
            self_host_name,
            status,
            timed_out,
        } => {
            let meta = &status.meta;
            let cross_note = if meta.host_id != self_host_id {
                format!(
                    " [external host; current execution host is {self_host_name} ({self_host_id})]"
                )
            } else {
                String::new()
            };
            println!(
                "<continue-session-status\n  ref=\"session://{}/{}\"\n  title={:?}\n  origin_host=\"{} ({}){}\"\n  status=\"{:?}\"\n  open=\"{}\"\n  busy=\"{}\"\n  queued=\"{}\"\n  pending_approval=\"{}\"\n  pending_question=\"{}\"\n  active_subagents=\"{}\"\n  active_background_tasks=\"{}\"\n  total_turns=\"{}\"\n  timed_out=\"{}\">",
                meta.host_id,
                meta.session_id,
                neutralize_closing_tags(&meta.title),
                neutralize_closing_tags(&meta.host_name),
                meta.host_id,
                cross_note,
                meta.status,
                status.agent_session_open,
                status.agent_session_busy,
                status.queued_messages,
                status.pending_approval,
                status.pending_question,
                status.active_subagents,
                status.active_background_tasks,
                status.total_turns,
                timed_out,
            );
            if let Some(phase) = status.phase {
                println!("Phase: {phase:?}");
            }
            if status.queue_paused {
                println!(
                    "Queue paused: {}",
                    status.queue_pause_reason.as_deref().unwrap_or("paused")
                );
            }
            if let Some(msg) = &status.status_message {
                println!("Status message: {}", neutralize_closing_tags(msg));
            }
            if let Some(reply) = &status.last_assistant_text {
                println!(
                    "Latest assistant reply:\n{}",
                    neutralize_closing_tags(reply)
                );
            }
            println!("</continue-session-status>");
        }
        CliWireResponse::Delivered { outcome } => {
            println!(
                "Delivered ({:?}, hop={}) to {}/{} ({:?}): {}",
                outcome.delivery,
                outcome.hop,
                outcome.target_host_id,
                outcome.target_session_id,
                outcome.target_title,
                outcome.message
            );
        }
        CliWireResponse::Watched { outcome } => {
            if outcome.already_settled {
                println!(
                    "Target session {}/{} ({:?}) is already settled ({:?}).",
                    outcome.target_host_id,
                    outcome.target_session_id,
                    outcome.target_title,
                    outcome.settled_status
                );
                if outcome.queue_paused == Some(true)
                    && outcome.queued_messages.unwrap_or(0) > 0
                    && !outcome
                        .summary
                        .as_deref()
                        .is_some_and(|s| s.contains("队列状态：已暂停"))
                {
                    println!(
                        "Queue paused ({} queued): {}",
                        outcome.queued_messages.unwrap_or(0),
                        neutralize_closing_tags(
                            outcome.queue_pause_reason.as_deref().unwrap_or("paused")
                        )
                    );
                }
                if let Some(summary) = &outcome.summary {
                    println!("Summary:\n{}", neutralize_closing_tags(summary));
                }
            } else {
                println!(
                    "Registered {:?} completion watcher ({}) on {}/{} ({:?}).",
                    outcome.mode,
                    outcome.watcher_id,
                    outcome.target_host_id,
                    outcome.target_session_id,
                    outcome.target_title
                );
            }
        }
        CliWireResponse::Error { .. } => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_cli_reprovisions_shim_and_detects_named_pipe_disconnect() {
        use latte_work_platform::ipc::Endpoint;
        use std::time::Duration;
        let state = tempfile::tempdir().unwrap();
        let root = state.path().canonicalize().unwrap();
        let listener = provision_and_bind(&root).await.unwrap();
        let shim = root.join(BIN_DIR_NAME).join("latte-continue.exe");
        assert!(shim.is_file());
        drop(listener);
        // Deny delete sharing so an unnecessary replacement would fail.
        use std::os::windows::fs::OpenOptionsExt;
        let pinned = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&shim)
            .unwrap();
        drop(provision_and_bind(&root).await.unwrap());
        drop(pinned);
        std::fs::remove_file(&shim).unwrap();
        std::fs::write(&shim, b"old shim").unwrap();
        let listener = provision_and_bind(&root).await.unwrap();
        assert_eq!(
            shim.metadata().unwrap().len(),
            std::env::current_exe().unwrap().metadata().unwrap().len()
        );
        let mut command = tokio::process::Command::new(&shim);
        command.env("PATH", r"C:\Tools;D:\bin");
        configure_agent_command(&mut command, &root, "session-test");
        let vars: std::collections::HashMap<_, _> = command
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().to_uppercase(), v.unwrap()))
            .collect();
        let paths: Vec<_> = std::env::split_paths(vars["PATH"]).collect();
        assert_eq!(
            paths,
            [
                crate::agent_environment::cli_path(&root.join("bin")),
                r"C:\Tools".into(),
                r"D:\bin".into()
            ]
        );
        assert_eq!(
            verify_caller_token(
                &token_map().lock().unwrap()[&root],
                vars[ENV_TOKEN].to_str().unwrap()
            ),
            Some(Some("session-test".into()))
        );
        // The staged executable is the test harness. cmd must resolve its bare name through PATH.
        let child = tokio::process::Command::new("cmd.exe")
            .args(["/D", "/C", "latte-continue --list"])
            .env("PATH", vars["PATH"])
            .current_dir(state.path())
            .output()
            .await
            .unwrap();
        assert!(child.status.success());
        assert!(String::from_utf8_lossy(&child.stdout).contains("windows_cli_reprovisions_shim"));
        let endpoint = Endpoint::open(Path::new(vars[ENV_SOCKET])).unwrap();
        let (peer, server) =
            tokio::join!(endpoint.connect(Duration::from_secs(2)), listener.accept());
        let peer = peer.unwrap();
        let server = server.unwrap();
        let liveness = peer_sessions::CallerLiveness::from_stream(&server).unwrap();
        assert!(!liveness.is_disconnected());
        drop(peer);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !liveness.is_disconnected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        cleanup_token(&root);
    }

    #[test]
    fn cli_parser_supports_status_wait_send_event_and_watch_subcommands() {
        let args = vec![
            "send".into(),
            "devbox/sess-1".into(),
            "请跑一轮回归".into(),
            "--json".into(),
        ];
        let (cmd, json_out) = parse_cli_args(&args).unwrap();
        assert!(json_out);
        assert!(matches!(
            cmd,
            Some(CliCommand::Send { reference, message })
                if reference == "devbox/sess-1" && message == "请跑一轮回归"
        ));

        let watch_args = vec![
            "watch".into(),
            "session://local/s2?h=Local".into(),
            "--mode".into(),
            "wake".into(),
            "--note".into(),
            "notify me".into(),
        ];
        let (watch_cmd, _) = parse_cli_args(&watch_args).unwrap();
        assert!(matches!(
            watch_cmd,
            Some(CliCommand::Watch {
                mode: PeerWatchMode::Wake,
                note: Some(n),
                ..
            }) if n == "notify me"
        ));

        let wait_args = vec!["wait".into(), "s3".into(), "--timeout".into(), "45s".into()];
        let (wait_cmd, _) = parse_cli_args(&wait_args).unwrap();
        assert!(matches!(
            wait_cmd,
            Some(CliCommand::Wait {
                timeout_secs: 45,
                ..
            })
        ));
    }

    #[test]
    fn session_scoped_tokens_verify_caller_identity_and_reject_tampering() {
        let secret = "super-secret-daemon-key";
        let tok_a = sign_session_token(secret, "sess-alpha");
        assert_eq!(
            verify_caller_token(secret, &tok_a),
            Some(Some("sess-alpha".into()))
        );
        let forged = format!("sess-beta:{}", tok_a.rsplit_once(':').unwrap().1);
        assert_eq!(verify_caller_token(secret, &forged), None);
    }
}
