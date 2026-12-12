mod askpass;
pub use askpass::Askpass;
mod browser;
mod browser_downloads;
mod browser_native;
pub mod lifecycle;
mod paste;
mod pending_close;
mod project_folder;
mod providers;
pub mod request_channels;
mod source_preview;
use continue_client::{Client, SshAuthentication};
use continue_protocol::{Request, Response};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{Mutex, RwLock};
#[derive(Default)]
pub struct Connections {
    pub clients: Mutex<HashMap<String, Arc<Mutex<Client>>>>,
    host_targets: Mutex<HashMap<String, Host>>,
    request_channels: Mutex<HashMap<String, Arc<request_channels::Channels<Client>>>>,
    event_tasks: Mutex<HashMap<String, tauri::async_runtime::JoinHandle<()>>>,
    cleanup_admission: Mutex<()>,
    owner: std::sync::OnceLock<String>,
    server_ids: Mutex<HashMap<String, String>>,
    pub owned_instances: Mutex<HashMap<(String, continue_protocol::lifecycle::Resource), String>>,
    passwords: Mutex<HashMap<String, CachedPassword>>,
    turns: Mutex<HashMap<(String, String), String>>,
    session_agents: Mutex<HashMap<(String, String), continue_client::SessionLaunchTarget>>,
    terminals: Mutex<HashSet<(String, String)>>,
    admission: RwLock<()>,
    agent_admission: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    quitting: AtomicBool,
    exit_ready: AtomicBool,
    close_ack: Mutex<Option<lifecycle::CloseAck>>,
}
impl Connections {
    // Both window close and application exit can arrive while cleanup awaits the frontend.
    fn request_quit(&self, prevent: impl FnOnce(), start_cleanup: impl FnOnce()) {
        if !self.exit_ready.load(Ordering::SeqCst) {
            prevent();
            if !self.quitting.swap(true, Ordering::SeqCst) {
                start_cleanup();
            }
        }
    }
    pub fn owner_id(&self) -> &str {
        self.owner.get_or_init(|| uuid::Uuid::new_v4().to_string())
    }

    async fn host_agent_admission(&self, host_id: &str) -> Arc<Mutex<()>> {
        self.agent_admission
            .lock()
            .await
            .entry(host_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}
struct CachedPassword {
    ssh: String,
    port: Option<u16>,
    value: String,
}
impl CachedPassword {
    fn for_target(&self, ssh: &str, port: Option<u16>) -> Option<&str> {
        (self.ssh == ssh && self.port == port).then_some(self.value.as_str())
    }
}
#[cfg(unix)]
fn askpass_helper(path: PathBuf) -> Result<(), String> {
    use std::io::Write;
    let stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|_| "askpass socket unavailable".to_string())?;
    let mut password = Vec::new();
    stream
        .take(4097)
        .read_to_end(&mut password)
        .map_err(|_| "askpass read failed".to_string())?;
    if password.len() > 4096 {
        return Err("askpass response too long".into());
    }
    std::io::stdout()
        .write_all(&password)
        .map_err(|_| "askpass write failed".to_string())
}

#[cfg(windows)]
fn askpass_helper(path: PathBuf) -> Result<(), String> {
    use std::io::Write;
    let name = path
        .to_str()
        .ok_or_else(|| "askpass pipe path is not UTF-8".to_string())?;
    let mut stream = latte_work_platform::pipe::connect_file_once(name)
        .map_err(|_| "askpass pipe unavailable".to_string())?;
    let mut password = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == 0 => break,
            Ok(_) => {
                password.push(byte[0]);
                if password.len() > 4096 {
                    return Err("askpass response too long".into());
                }
            }
            Err(_) => return Err("askpass read failed".into()),
        }
    }
    std::io::stdout()
        .write_all(&password)
        .map_err(|_| "askpass write failed".to_string())
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SshAuthMode {
    #[default]
    None,
    IdentityFile,
    Password,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Host {
    id: String,
    name: String,
    ssh: Option<String>,
    server_path: Option<String>,
    #[serde(default, alias = "remote_platform")]
    platform: continue_client::SshPlatform,
    #[serde(default)]
    auth: SshAuthMode,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    timeout_profile: continue_protocol::TimeoutProfile,
}
#[tauri::command]
async fn connect_host(
    app: tauri::AppHandle,
    state: State<'_, Connections>,
    host: Host,
    password: Option<String>,
) -> Result<Response, String> {
    let _admission = state.admission.read().await;
    if state.quitting.load(Ordering::SeqCst) {
        return Err("正在停止任务并退出，请稍候".into());
    }
    let client = open_host_client(&app, &state, &host, password.as_deref())
        .await
        .inspect_err(|err| {
            if err != "SSH_PASSWORD_REQUIRED" {
                tracing::error!(
                    target: "continue_desktop::connect",
                    host_id = %host.id,
                    ssh = ?host.ssh,
                    "failed to open host client: {err}"
                );
            }
        })?;
    let mut client = client;
    state
        .host_targets
        .lock()
        .await
        .insert(host.id.clone(), host.clone());
    let adopted = if host.ssh.is_some() {
        pending_close::drain(&app, &state, &host, &mut client).await?
    } else {
        Vec::new()
    };
    let server_id = client.server_id().to_owned();
    let prev_server_id = state
        .server_ids
        .lock()
        .await
        .insert(host.id.clone(), server_id.clone());
    let host_label = if host.ssh.is_none() && host.name.trim().is_empty() {
        "本机".to_owned()
    } else {
        host.name.clone()
    };
    if prev_server_id.as_deref() != Some(server_id.as_str()) {
        state
            .session_agents
            .lock()
            .await
            .retain(|(hid, _), _| hid != &host.id);
    }
    let response = client.hello_response().clone();
    state
        .host_targets
        .lock()
        .await
        .insert(host.id.clone(), host.clone());
    let mux_template = client.try_clone_multiplexed();
    let events_rx = client.subscribe_events();
    let client = Arc::new(Mutex::new(client));
    let channels = Arc::new(request_channels::Channels::new_with_mux(
        client.clone(),
        mux_template,
    ));
    state
        .request_channels
        .lock()
        .await
        .insert(host.id.clone(), channels);
    state
        .clients
        .lock()
        .await
        .insert(host.id.clone(), client.clone());
    let _ = client
        .lock()
        .await
        .enable_peer_bridge(
            host.id.clone(),
            host_label,
            peer_handler_for_host(app.clone(), host.id.clone()),
        )
        .await;
    if let Some(rx) = events_rx {
        spawn_host_event_bridge(
            app.clone(),
            &state,
            host.id.clone(),
            server_id.clone(),
            client.clone(),
            rx,
        )
        .await;
    } else if let Some(prev) = state.event_tasks.lock().await.remove(&host.id) {
        prev.abort();
    }
    if host.ssh.is_none() {
        let app = app.clone();
        let host = host.clone();
        // Old quit records can contain a slow or uncertain close. Use a
        // separate bridge so it cannot block the new local connection.
        tauri::async_runtime::spawn(async move {
            let state = app.state::<Connections>();
            let result = tokio::time::timeout(std::time::Duration::from_secs(6), async {
                let mut cleanup = reconnect_for_cleanup(&app, &state, &host.id).await?;
                if cleanup.server_id() == server_id && !state.quitting.load(Ordering::SeqCst) {
                    pending_close::drain(&app, &state, &host, &mut cleanup).await?;
                }
                Ok::<_, String>(())
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(
                    target: "continue_desktop::recovery",
                    host_id = %host.id,
                    "failed recovering local close journal: {error}"
                ),
                Err(_) => tracing::warn!(
                    target: "continue_desktop::recovery",
                    host_id = %host.id,
                    "local close journal recovery timed out after 6s; deferred to next connect"
                ),
            }
        });
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<Connections>();
        let sessions: Vec<_> = state
            .turns
            .lock()
            .await
            .keys()
            .filter(|(id, _)| id == &host.id)
            .cloned()
            .collect();
        let primary = client.clone();
        let (control, _) = tokio::join!(
            request_client(
                &app,
                &state,
                &host.id,
                client.clone(),
                request_channels::Lane::Control
            ),
            request_client(
                &app,
                &state,
                &host.id,
                client,
                request_channels::Lane::Metadata
            )
        );
        if sessions.is_empty() {
            return;
        }
        let client = match control {
            Ok(resolved) => resolved.client,
            Err(_) => return,
        };
        for key in sessions {
            if adopted.contains(&continue_protocol::lifecycle::Resource::AgentSession(
                key.1.clone(),
            )) {
                continue;
            }
            let _admission = state.admission.read().await;
            if state.quitting.load(Ordering::SeqCst) {
                break;
            }
            let host_admission = state.host_agent_admission(&host.id).await;
            let _agents = host_admission.lock().await;
            if !state
                .clients
                .lock()
                .await
                .get(&host.id)
                .is_some_and(|current| Arc::ptr_eq(current, &primary))
            {
                break;
            }
            if !state.turns.lock().await.contains_key(&key) {
                continue;
            }
            if claim_resource(
                &state,
                &host.id,
                &client,
                continue_protocol::lifecycle::Resource::AgentSession(key.1.clone()),
            )
            .await
            .is_err()
            {
                continue;
            }
            if state.quitting.load(Ordering::SeqCst) {
                break;
            }
            let target = host.id.clone();
            let known_session = state.session_agents.lock().await.get(&key).cloned();
            // Open is idempotent and contains no prompt. A surviving daemon keeps
            // the exact process; a restarted daemon resumes the persisted native ID.
            if let Ok((_, Some((sid, info)))) = continue_client::request_with_known_session_config(
                &client,
                known_session,
                Request::OpenAgentSession {
                    session_id: key.1,
                    provider: None,
                },
                |info| async {
                    providers::with_readonly_store(app.clone(), move |store| {
                        store.launch_for_host_session(
                            &target,
                            info.session_id.as_deref(),
                            &info.agent,
                            info.provider_selection.as_ref(),
                            info.provider_name.as_deref(),
                        )
                    })
                    .await
                    .map_err(anyhow::Error::msg)
                },
            )
            .await
            {
                state
                    .session_agents
                    .lock()
                    .await
                    .insert((host.id.clone(), sid), info);
            }
        }
    });
    Ok(response)
}
// Establish transport only. Exit cleanup must never restore an Agent or replay input.
async fn open_host_client(
    app: &tauri::AppHandle,
    state: &Connections,
    host: &Host,
    password: Option<&str>,
) -> Result<Client, String> {
    let client = if let Some(ssh) = &host.ssh {
        let secret = if matches!(host.auth, SshAuthMode::Password) {
            Some(match password {
                Some(value) if !value.is_empty() => value.to_owned(),
                _ => state
                    .passwords
                    .lock()
                    .await
                    .get(&host.id)
                    .and_then(|saved| saved.for_target(ssh, host.port))
                    .map(str::to_owned)
                    .ok_or("SSH_PASSWORD_REQUIRED")?,
            })
        } else {
            None
        };
        let identity = host.identity_file.as_deref().map(PathBuf::from);
        let askpass = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut challenge = None;
        let auth = match host.auth {
            SshAuthMode::None => SshAuthentication::OpenSsh,
            SshAuthMode::IdentityFile => {
                SshAuthentication::IdentityFile(identity.as_deref().ok_or("请选择身份文件")?)
            }
            SshAuthMode::Password => {
                challenge = Some(askpass::Askpass::start(
                    secret.clone().ok_or("请输入 SSH 密码")?,
                )?);
                SshAuthentication::Password {
                    askpass: &askpass,
                    socket: challenge.as_ref().expect("askpass challenge").target(),
                }
            }
        };
        let result = Client::ssh_with_platform_and_profile(
            ssh,
            host.server_path.as_deref().unwrap_or(""),
            host.port,
            auth,
            host.platform,
            host.timeout_profile,
        )
        .await;
        drop(challenge);
        if result.is_ok() {
            let mut passwords = state.passwords.lock().await;
            if let Some(secret) = secret {
                passwords.insert(
                    host.id.clone(),
                    CachedPassword {
                        ssh: ssh.clone(),
                        port: host.port,
                        value: secret,
                    },
                );
            } else {
                passwords.remove(&host.id);
            }
        }
        result.map_err(|e| format!("{e:#}"))
    } else {
        Client::local_with_profile(&local_binary(app)?, None, host.timeout_profile)
            .await
            .map_err(|e| format!("{e:#}"))
    }?;
    Ok(client)
}
async fn reconnect_for_cleanup(
    app: &tauri::AppHandle,
    state: &Connections,
    host_id: &str,
) -> Result<Client, String> {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        if host_id == "local" {
            return Client::local_cleanup(&local_binary(app)?, None)
                .await
                .map_err(|e| format!("{e:#}"));
        }
        let host = state
            .host_targets
            .lock()
            .await
            .get(host_id)
            .cloned()
            .ok_or_else(|| format!("{host_id} 的连接信息不可用"))?;
        open_host_client(app, state, &host, None).await
    })
    .await
    .map_err(|_| format!("{host_id} 重连超时"))?
}
fn local_binary(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    if cfg!(debug_assertions)
        && let Ok(path) = std::env::var("LATTE_WORK_SERVER")
    {
        return Ok(PathBuf::from(path));
    }
    let name = format!("latte-continue-server{}", std::env::consts::EXE_SUFFIX);
    let mut binary = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(&name);
    if !binary.is_file() {
        let resource = app.path().resource_dir().map_err(|e| e.to_string())?;
        binary = resource.join(&name);
    }
    if !binary.is_file() && cfg!(debug_assertions) {
        // `cargo run` does not run Tauri's sidecar copy; fall back to the
        // prepared external-binaries directory so dev builds stay usable.
        let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("binaries")
            .join(format!(
                "latte-continue-server-{}{}",
                env!("TAURI_ENV_TARGET_TRIPLE"),
                std::env::consts::EXE_SUFFIX
            ));
        if bundled.is_file() {
            binary = bundled;
        }
    }
    if cfg!(debug_assertions)
        && let Ok(path) = std::env::var("CONTINUE_SERVER")
    {
        binary = PathBuf::from(path);
    }
    Ok(binary)
}
async fn connect_local(app: &tauri::AppHandle) -> Result<Client, String> {
    Client::local(&local_binary(app)?, None)
        .await
        .map_err(|e| format!("{e:#}"))
}
async fn local_client(
    app: &tauri::AppHandle,
    state: &Connections,
) -> Result<Arc<Mutex<Client>>, String> {
    let existing = state.clients.lock().await.get("local").cloned();
    if let Some(client) = existing {
        return Ok(client);
    }
    let connected = connect_local(app).await?;
    let server_id = connected.server_id().to_owned();
    let mux_template = connected.try_clone_multiplexed();
    let events_rx = connected.subscribe_events();
    let candidate = Arc::new(Mutex::new(connected));
    let (client, inserted_new) = {
        let mut clients = state.clients.lock().await;
        if let Some(existing) = clients.get("local").cloned() {
            (existing, false)
        } else {
            state
                .server_ids
                .lock()
                .await
                .insert("local".into(), server_id.clone());
            state.request_channels.lock().await.insert(
                "local".into(),
                Arc::new(request_channels::Channels::new_with_mux(
                    candidate.clone(),
                    mux_template,
                )),
            );
            clients.insert("local".into(), candidate.clone());
            (candidate, true)
        }
    };
    if inserted_new {
        let _ = client
            .lock()
            .await
            .enable_peer_bridge(
                "local".into(),
                "本机".into(),
                peer_handler_for_host(app.clone(), "local".into()),
            )
            .await;
        if let Some(rx) = events_rx {
            spawn_host_event_bridge(
                app.clone(),
                state,
                "local".into(),
                server_id,
                client.clone(),
                rx,
            )
            .await;
        }
    }
    Ok(client)
}

fn peer_query_selector(query: &continue_protocol::peer::Query) -> (Option<&str>, bool, bool) {
    use continue_protocol::peer::Query;
    match query {
        Query::Hosts => (None, false, true),
        Query::List { host_id, .. } | Query::Search { host_id, .. } => {
            let single = host_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && *s != "*");
            (single, false, false)
        }
        Query::Overview { host_id, .. }
        | Query::Turn { host_id, .. }
        | Query::Snapshot { host_id, .. }
        | Query::Status { host_id, .. } => (Some(host_id.as_str()), false, false),
        Query::DeliverNotice { host_id, .. }
        | Query::DeliverMessage { host_id, .. }
        | Query::Watch { host_id, .. } => (Some(host_id.as_str()), true, false),
    }
}

fn selector_matches_host(selector: &str, origin: &str, host_id: &str, host_name: &str) -> bool {
    let trimmed = selector.trim();
    let effective = if trimmed.eq_ignore_ascii_case("self") {
        origin
    } else if trimmed.eq_ignore_ascii_case("local") || trimmed == "本机" {
        "local"
    } else {
        trimmed
    };
    host_id == effective || host_name.eq_ignore_ascii_case(effective)
}

fn peer_handler_for_host(
    app: tauri::AppHandle,
    origin_host_id: String,
) -> continue_client::PeerHandler {
    Arc::new(move |envelope| {
        let app = app.clone();
        let origin = origin_host_id.clone();
        Box::pin(async move {
            let continue_client::PeerRequestEnvelope {
                query,
                start_deadline,
            } = envelope;
            let state = app.state::<Connections>();
            if state.quitting.load(Ordering::SeqCst) {
                return continue_protocol::peer::QueryResult::Error {
                    code: "app_quitting".into(),
                    message: "桌面端正在退出".into(),
                };
            }
            let (target_selector, is_mutation, hosts_only) = peer_query_selector(&query);
            let mut descriptors = Vec::new();
            let local_name = state
                .host_targets
                .lock()
                .await
                .get("local")
                .map(|h| h.name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "本机".to_owned());
            let need_local = !hosts_only
                && target_selector
                    .is_none_or(|sel| selector_matches_host(sel, &origin, "local", &local_name));
            let local_primary = state.clients.lock().await.get("local").cloned();
            let local_lane = if hosts_only {
                local_primary
            } else if need_local {
                match local_primary {
                    Some(primary) if is_mutation => {
                        if tokio::time::Instant::now() >= start_deadline {
                            return continue_protocol::peer::QueryResult::Error {
                                code: "peer_timeout".into(),
                                message: "目标主机连接准备超时，请求未发送；请稍后重试".into(),
                            };
                        }
                        match tokio::time::timeout_at(
                            start_deadline,
                            request_client(
                                &app,
                                &state,
                                "local",
                                primary,
                                request_channels::Lane::Peer,
                            ),
                        )
                        .await
                        {
                            Ok(Ok(resolved)) => Some(resolved.client),
                            Ok(Err(_)) => None,
                            Err(_) => {
                                return continue_protocol::peer::QueryResult::Error {
                                    code: "peer_timeout".into(),
                                    message: "目标主机连接准备超时，请求未发送；请稍后重试".into(),
                                };
                            }
                        }
                    }
                    Some(primary) => {
                        request_client(&app, &state, "local", primary, request_channels::Lane::Peer)
                            .await
                            .ok()
                            .map(|resolved| resolved.client)
                    }
                    None => None,
                }
            } else {
                None
            };
            let app_local = app.clone();
            descriptors.push(continue_client::peer_router::PeerHostDescriptor {
                host_id: "local".into(),
                host_name: local_name,
                client: local_lane,
                launch_config: Some(Arc::new(move |info| {
                    let app = app_local.clone();
                    Box::pin(async move {
                        providers::with_readonly_store(app, move |store| {
                            store.launch_for_host_session(
                                "local",
                                info.session_id.as_deref(),
                                &info.agent,
                                info.provider_selection.as_ref(),
                                info.provider_name.as_deref(),
                            )
                        })
                        .await
                    })
                })),
            });
            let mut known: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();
            if let Ok(saved) = load_hosts(app.clone()) {
                for host in saved {
                    if host.id != "local" {
                        known.insert(host.id, host.name);
                    }
                }
            }
            for (id, host) in state.host_targets.lock().await.iter() {
                if id != "local" {
                    known.insert(id.clone(), host.name.clone());
                }
            }
            for (host_id, host_name) in known {
                let effective_name = if host_name.trim().is_empty() {
                    "SSH 主机".to_owned()
                } else {
                    host_name
                };
                let need_this_host = !hosts_only
                    && target_selector.is_none_or(|sel| {
                        selector_matches_host(sel, &origin, &host_id, &effective_name)
                    });
                let primary = state.clients.lock().await.get(&host_id).cloned();
                let lane = if hosts_only {
                    primary
                } else if need_this_host {
                    match primary {
                        Some(primary) if is_mutation => {
                            if tokio::time::Instant::now() >= start_deadline {
                                return continue_protocol::peer::QueryResult::Error {
                                    code: "peer_timeout".into(),
                                    message: "目标主机连接准备超时，请求未发送；请稍后重试".into(),
                                };
                            }
                            match tokio::time::timeout_at(
                                start_deadline,
                                request_client(
                                    &app,
                                    &state,
                                    &host_id,
                                    primary,
                                    request_channels::Lane::Peer,
                                ),
                            )
                            .await
                            {
                                Ok(Ok(resolved)) => Some(resolved.client),
                                Ok(Err(_)) => None,
                                Err(_) => {
                                    return continue_protocol::peer::QueryResult::Error {
                                        code: "peer_timeout".into(),
                                        message: "目标主机连接准备超时，请求未发送；请稍后重试"
                                            .into(),
                                    };
                                }
                            }
                        }
                        Some(primary) => request_client(
                            &app,
                            &state,
                            &host_id,
                            primary,
                            request_channels::Lane::Peer,
                        )
                        .await
                        .ok()
                        .map(|resolved| resolved.client),
                        None => None,
                    }
                } else {
                    None
                };
                let app_remote = app.clone();
                let provider_host = host_id.clone();
                descriptors.push(continue_client::peer_router::PeerHostDescriptor {
                    host_id,
                    host_name: effective_name,
                    client: lane,
                    launch_config: Some(Arc::new(move |info| {
                        let app = app_remote.clone();
                        let provider_host = provider_host.clone();
                        Box::pin(async move {
                            providers::with_readonly_store(app, move |store| {
                                store.launch_for_host_session(
                                    &provider_host,
                                    info.session_id.as_deref(),
                                    &info.agent,
                                    info.provider_selection.as_ref(),
                                    info.provider_name.as_deref(),
                                )
                            })
                            .await
                        })
                    })),
                });
            }
            continue_client::peer_router::execute_query_with_deadline(
                &origin,
                descriptors,
                query,
                start_deadline,
            )
            .await
        })
    })
}
#[derive(Clone, Serialize)]
struct HostStreamEventPayload {
    host_id: String,
    server_id: String,
    event: continue_protocol::ServerEvent,
}
#[derive(Clone, Serialize)]
struct HostDisconnectedEventPayload {
    host_id: String,
    server_id: String,
    reason: String,
}
async fn remember_server_event_agents(
    state: &Connections,
    host_id: &str,
    event: &continue_protocol::ServerEvent,
) {
    match event {
        continue_protocol::ServerEvent::SessionStates { upserts, .. } => {
            if upserts.is_empty() {
                return;
            }
            let mut cache = state.session_agents.lock().await;
            for entry in upserts {
                cache.insert(
                    (host_id.to_owned(), entry.session.id.clone()),
                    continue_client::SessionLaunchTarget::from_session(&entry.session),
                );
            }
        }
        continue_protocol::ServerEvent::SessionEvents { session, .. } => {
            state.session_agents.lock().await.insert(
                (host_id.to_owned(), session.id.clone()),
                continue_client::SessionLaunchTarget::from_session(session),
            );
        }
        continue_protocol::ServerEvent::SessionResyncRequired { .. } => {}
    }
}
async fn spawn_host_event_bridge(
    app: tauri::AppHandle,
    state: &Connections,
    host_id: String,
    server_id: String,
    primary: Arc<Mutex<Client>>,
    mut rx: tokio::sync::broadcast::Receiver<continue_client::TransportEvent>,
) {
    let emit_app = app.clone();
    let task_host_id = host_id.clone();
    let task = tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        let disconnect_reason = loop {
            match rx.recv().await {
                Ok(continue_client::TransportEvent::Server(event)) => {
                    let state = emit_app.state::<Connections>();
                    remember_server_event_agents(&state, &task_host_id, &event).await;
                    let _ = emit_app.emit_to(
                        "main",
                        "continue:host-event",
                        HostStreamEventPayload {
                            host_id: task_host_id.clone(),
                            server_id: server_id.clone(),
                            event,
                        },
                    );
                }
                Ok(continue_client::TransportEvent::Disconnected(reason)) => {
                    break reason;
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        target: "continue_desktop::events",
                        host_id = %task_host_id,
                        skipped = skipped,
                        "host push event receiver lagged; requesting frontend resync"
                    );
                    let _ = emit_app.emit_to(
                        "main",
                        "continue:host-event",
                        HostStreamEventPayload {
                            host_id: task_host_id.clone(),
                            server_id: server_id.clone(),
                            event: continue_protocol::ServerEvent::SessionResyncRequired {
                                session_id: String::new(),
                            },
                        },
                    );
                }
                Err(RecvError::Closed) => {
                    break "Host 连接已关闭".to_owned();
                }
            }
        };
        let state = emit_app.state::<Connections>();
        let is_current = state
            .clients
            .lock()
            .await
            .get(&task_host_id)
            .is_some_and(|current| Arc::ptr_eq(current, &primary));
        if is_current && !state.quitting.load(Ordering::SeqCst) {
            tracing::warn!(
                target: "continue_desktop::events",
                host_id = %task_host_id,
                server_id = %server_id,
                reason = %disconnect_reason,
                "host transport disconnected"
            );
            let _ = emit_app.emit_to(
                "main",
                "continue:host-disconnected",
                HostDisconnectedEventPayload {
                    host_id: task_host_id,
                    server_id,
                    reason: disconnect_reason,
                },
            );
        }
    });
    if let Some(prev) = state.event_tasks.lock().await.insert(host_id, task) {
        prev.abort();
    }
}
async fn claim_resource(
    state: &Connections,
    host: &str,
    client: &Arc<Mutex<Client>>,
    resource: continue_protocol::lifecycle::Resource,
) -> Result<(), String> {
    let server_id = state
        .server_ids
        .lock()
        .await
        .get(host)
        .cloned()
        .ok_or("缺少 Server 实例信息")?;
    {
        let mut owned = state.owned_instances.lock().await;
        if state.quitting.load(Ordering::SeqCst) {
            return Err("正在退出，任务未发送".into());
        }
        owned.insert((host.to_owned(), resource.clone()), server_id);
    }
    let mut client = client.lock().await;
    client
        .claim_resources(state.owner_id().to_owned(), vec![resource])
        .await
        .map_err(|e| format!("{e:#}"))
}
struct ResolvedRequestClient {
    channels: Arc<request_channels::Channels<Client>>,
    client: Arc<Mutex<Client>>,
    uses_shared_mux: bool,
}
// Extra lanes connect to the existing daemon only. They do not initialize projects,
// restore sessions or upgrade a local daemon, and survive ordinary navigation.
async fn request_client(
    app: &tauri::AppHandle,
    state: &Connections,
    host_id: &str,
    primary: Arc<Mutex<Client>>,
    lane: request_channels::Lane,
) -> Result<ResolvedRequestClient, String> {
    if !state
        .clients
        .lock()
        .await
        .get(host_id)
        .is_some_and(|current| Arc::ptr_eq(current, &primary))
    {
        return Err("HOST_CONNECTION_LOST:连接已更新，请重试".into());
    }
    let channels = {
        let mut hosts = state.request_channels.lock().await;
        if !hosts
            .get(host_id)
            .is_some_and(|c| Arc::ptr_eq(&c.primary, &primary))
        {
            hosts.insert(
                host_id.to_owned(),
                Arc::new(request_channels::Channels::new_with_mux(
                    primary.clone(),
                    None,
                )),
            );
        }
        hosts.get(host_id).unwrap().clone()
    };
    if let Some(template) = channels.multiplexed_template() {
        // Clone a fresh multiplexed handle directly from the immutable template without
        // acquiring `primary`'s mutex, so long-polls never block Send/Cancel/Read/Metadata.
        let cloned = template
            .try_clone_multiplexed()
            .ok_or_else(|| "HOST_CONNECTION_LOST:连接已失效，请重新连接".to_owned())?;
        return Ok(ResolvedRequestClient {
            channels,
            client: Arc::new(Mutex::new(cloned)),
            uses_shared_mux: true,
        });
    }
    let expected = state.server_ids.lock().await.get(host_id).cloned();
    let client = channels
        .client_checked(
            lane,
            |c| !c.is_broken(),
            || async {
                let client = reconnect_for_cleanup(app, state, host_id).await?;
                if expected.as_deref() != Some(client.server_id()) {
                    tracing::warn!(
                        target: "continue_desktop::channels",
                        host_id = host_id,
                        lane = lane.as_str(),
                        expected_server_id = ?expected,
                        observed_server_id = %client.server_id(),
                        "host server_id changed while initializing auxiliary lane"
                    );
                    return Err("HOST_CONNECTION_LOST:后台实例已变化，请重新连接".to_owned());
                }
                Ok(client)
            },
        )
        .await?;
    if !state
        .clients
        .lock()
        .await
        .get(host_id)
        .is_some_and(|current| Arc::ptr_eq(current, &primary))
    {
        return Err("HOST_CONNECTION_LOST:连接已更新，请重试".into());
    }
    Ok(ResolvedRequestClient {
        channels,
        client,
        uses_shared_mux: false,
    })
}
fn request_method_name(request: &Request) -> &'static str {
    match request {
        Request::Hello { .. } => "hello",
        Request::Projects => "projects",
        Request::AddProject { .. } => "add_project",
        Request::RenameProject { .. } => "rename_project",
        Request::UpdateProject { .. } => "update_project",
        Request::RemoveProject { .. } => "remove_project",
        Request::BrowseDirectories { .. } => "browse_directories",
        Request::Sessions { .. } => "sessions",
        Request::PinnedSessions => "pinned_sessions",
        Request::RecentSessions { .. } => "recent_sessions",
        Request::SyncSessionStates { .. } => "sync_session_states",
        Request::SubscribeHost { .. } => "subscribe_host",
        Request::SetFocusSession { .. } => "set_focus_session",
        Request::LocalSessionCatalog { .. } => "local_session_catalog",
        Request::LocalSessionOverview { .. } => "local_session_overview",
        Request::LocalSessionTurnDetail { .. } => "local_session_turn_detail",
        Request::LocalSessionSearch { .. } => "local_session_search",
        Request::LocalSessionSnapshot { .. } => "local_session_snapshot",
        Request::LocalSessionLiveStatus { .. } => "local_session_live_status",
        Request::StagePeerSessionSnapshots { .. } => "stage_peer_session_snapshots",
        Request::DeliverPeerSessionNotice { .. } => "deliver_peer_session_notice",
        Request::DeliverPeerSessionMessage { .. } => "deliver_peer_session_message",
        Request::WatchPeerSession { .. } => "watch_peer_session",
        Request::CreateSession { .. } => "create_session",
        Request::RenameSession { .. } => "rename_session",
        Request::PinSession { .. } => "pin_session",
        Request::MarkSessionUnread { .. } => "mark_session_unread",
        Request::ArchiveSession { .. } => "archive_session",
        Request::OpenSideChat { .. } => "open_side_chat",
        Request::SideChats { .. } => "side_chats",
        Request::SideChatHistory { .. } => "side_chat_history",
        Request::ProjectAgentSessions { .. } => "project_agent_sessions",
        Request::Sources { .. } => "sources",
        Request::AgentCommands { .. } => "agent_commands",
        Request::AgentPermissions { .. } => "agent_permissions",
        Request::Skills { .. } => "skills",
        Request::SkillDetail { .. } => "skill_detail",
        Request::SetSkillState { .. } => "set_skill_state",
        Request::InstallSkill { .. } => "install_skill",
        Request::ImportSkillFiles { .. } => "import_skill_files",
        Request::SkillInfo { .. } => "skill_info",
        Request::Models { .. } => "models",
        Request::Session { .. } => "session",
        Request::OpenAgentSession { .. } => "open_agent_session",
        Request::CloseAgentSession { .. } => "close_agent_session",
        Request::ConfirmSideWritesEnded { .. } => "confirm_side_writes_ended",
        Request::ConfirmAgentClosed { .. } => "confirm_agent_closed",
        Request::Send { .. } => "send",
        Request::SendQueued { .. } => "send_queued",
        Request::MessageQueue { .. } => "message_queue",
        Request::TakeQueuedMessage { .. } => "take_queued_message",
        Request::DispatchQueuedMessage { .. } => "dispatch_queued_message",
        Request::ReorderMessageQueue { .. } => "reorder_message_queue",
        Request::EditQueuedMessage { .. } => "edit_queued_message",
        Request::CancelQueuedMessage { .. } => "cancel_queued_message",
        Request::ClearMessageQueue { .. } => "clear_message_queue",
        Request::ResumeMessageQueue { .. } => "resume_message_queue",
        Request::Approve { .. } => "approve",
        Request::AnswerQuestion { .. } => "answer_question",
        Request::Cancel { .. } => "cancel",
        Request::Poll { .. } => "poll",
        Request::PollSync { .. } => "poll_sync",
        Request::History { .. } => "history",
        Request::EventContent { .. } => "event_content",
        Request::Subagents { .. } => "subagents",
        Request::SubagentHistory { .. } => "subagent_history",
        Request::SubagentTranscript { .. } => "subagent_transcript",
        Request::Files { .. } => "files",
        Request::BeginAttachment { .. } => "begin_attachment",
        Request::AttachmentChunk { .. } => "attachment_chunk",
        Request::AttachmentChunkBase64 { .. } => "attachment_chunk_base64",
        Request::FinishAttachment { .. } => "finish_attachment",
        Request::AbortAttachment { .. } => "abort_attachment",
        Request::ResolveReference { .. } => "resolve_reference",
        Request::ReferenceAccess { .. } => "reference_access",
        Request::RevokeReferenceAccess { .. } => "revoke_reference_access",
        Request::ReadFile { .. } => "read_file",
        Request::Changes { .. } => "changes",
        Request::ChangeSummary { .. } => "change_summary",
        Request::LastTurnChanges { .. } => "last_turn_changes",
        Request::TurnChangeSummary { .. } => "turn_change_summary",
        Request::TaskChangeDiff { .. } => "task_change_diff",
        Request::TurnChangeDiff { .. } => "turn_change_diff",
        Request::PreviewChange { .. } => "preview_change",
        Request::PreviewSource { .. } => "preview_source",
        Request::PreviewMessageImage { .. } => "preview_message_image",
        Request::UndoTurnChanges { .. } => "undo_turn_changes",
        Request::ChangeDiff { .. } => "change_diff",
        Request::Diff { .. } => "diff",
        Request::GitRepositories { .. } => "git_repositories",
        Request::GitInfo { .. } => "git_info",
        Request::GitCommits { .. } => "git_commits",
        Request::GitReview { .. } => "git_review",
        Request::GitReviewDiff { .. } => "git_review_diff",
        Request::ComposerPrediction { .. } => "composer_prediction",
        Request::Terminals { .. } => "terminals",
        Request::TerminalWorkdir { .. } => "terminal_workdir",
        Request::CreateTerminal { .. } => "create_terminal",
        Request::WriteTerminal { .. } => "write_terminal",
        Request::ResizeTerminal { .. } => "resize_terminal",
        Request::ReadTerminal { .. } => "read_terminal",
        Request::CloseTerminal { .. } => "close_terminal",
        Request::Providers
        | Request::SaveProvider { .. }
        | Request::DeleteProvider { .. }
        | Request::BindAgentProvider { .. }
        | Request::ProvidersForHost { .. }
        | Request::BindHostAgentProvider { .. }
        | Request::ForgetHostProviders { .. }
        | Request::ExportHostAgentProvider { .. }
        | Request::SyncAgentProvider { .. }
        | Request::ModelsForProvider { .. } => "provider",
    }
}
async fn format_rpc_failure(
    host_id: &str,
    method: &'static str,
    lane: request_channels::Lane,
    resolved: &ResolvedRequestClient,
    elapsed_ms: u64,
    error: anyhow::Error,
) -> String {
    let detail = format!("{error:#}");
    let broken = resolved.client.lock().await.is_broken();
    // On legacy sequential servers, breaking an auxiliary lane (Metadata/Control/Sync)
    // evicts only that lane for lazy reconnect + server_id verification instead of
    // marking the entire host offline while the primary Read lane stays healthy.
    let evicted_aux_lane =
        if broken && !resolved.uses_shared_mux && lane != request_channels::Lane::Read {
            resolved.channels.evict_lane(lane, &resolved.client).await
        } else {
            false
        };
    let host_lost = broken && (resolved.uses_shared_mux || lane == request_channels::Lane::Read);
    tracing::error!(
        target: "continue_desktop::rpc",
        host_id = host_id,
        rpc_method = method,
        lane = lane.as_str(),
        elapsed_ms = elapsed_ms,
        broken = broken,
        evicted_aux_lane = evicted_aux_lane,
        host_lost = host_lost,
        "host_request failed: {detail}"
    );
    if host_lost {
        format!("HOST_CONNECTION_LOST:{detail}")
    } else {
        detail
    }
}
#[derive(Serialize)]
#[serde(untagged)]
enum HostIpcResponse {
    Parsed(Box<Response>),
    Raw(Box<serde_json::value::RawValue>),
}

async fn remember_session_agents(state: &Connections, host_id: &str, response: &Response) {
    let mut cache = state.session_agents.lock().await;
    match response {
        Response::Session { session }
        | Response::Events { session, .. }
        | Response::History { session, .. } => {
            cache.insert(
                (host_id.to_owned(), session.id.clone()),
                continue_client::SessionLaunchTarget::from_session(session),
            );
        }
        Response::Sessions { sessions }
        | Response::SideChatHistory { sessions, .. }
        | Response::ProjectAgentSessions { sessions, .. } => {
            for session in sessions {
                cache.insert(
                    (host_id.to_owned(), session.id.clone()),
                    continue_client::SessionLaunchTarget::from_session(session),
                );
            }
        }
        Response::RecentSessions { sessions, .. } => {
            for entry in sessions {
                cache.insert(
                    (host_id.to_owned(), entry.session.id.clone()),
                    continue_client::SessionLaunchTarget::from_session(&entry.session),
                );
            }
        }
        Response::SessionStates { upserts, .. } => {
            for entry in upserts {
                cache.insert(
                    (host_id.to_owned(), entry.session.id.clone()),
                    continue_client::SessionLaunchTarget::from_session(&entry.session),
                );
            }
        }
        _ => {}
    }
}

#[tauri::command]
async fn host_request(
    app: tauri::AppHandle,
    state: State<'_, Connections>,
    host_id: String,
    request: Request,
) -> Result<HostIpcResponse, String> {
    let _admission = state.admission.read().await;
    if state.quitting.load(Ordering::SeqCst) && !matches!(request, Request::CloseTerminal { .. }) {
        return Err("正在停止任务并退出，请稍候".into());
    }
    if state.quitting.load(Ordering::SeqCst)
        && let Request::CloseTerminal { terminal_id } = &request
    {
        let terminal_id = terminal_id.clone();
        lifecycle::close_resource(&state, &host_id, request, &|host| {
            let app = app.clone();
            let state = &*state;
            async move { reconnect_for_cleanup(&app, state, &host).await }
        })
        .await?;
        state
            .terminals
            .lock()
            .await
            .remove(&(host_id.clone(), terminal_id.clone()));
        state.owned_instances.lock().await.remove(&(
            host_id,
            continue_protocol::lifecycle::Resource::Terminal(terminal_id),
        ));
        return Ok(HostIpcResponse::Parsed(Box::new(Response::Ok)));
    }
    if matches!(
        request,
        Request::Providers
            | Request::ProvidersForHost { .. }
            | Request::SaveProvider { .. }
            | Request::DeleteProvider { .. }
            | Request::BindAgentProvider { .. }
            | Request::BindHostAgentProvider { .. }
            | Request::ForgetHostProviders { .. }
            | Request::ExportHostAgentProvider { .. }
            | Request::SyncAgentProvider { .. }
            | Request::ModelsForProvider { .. }
    ) {
        return Err("Provider 配置由 App 管理，请使用 App 设置入口".into());
    }
    if matches!(
        request,
        Request::DeliverPeerSessionNotice { .. }
            | Request::DeliverPeerSessionMessage { .. }
            | Request::WatchPeerSession { .. }
    ) {
        return Err("此内部请求仅限后台服务桥接调用".into());
    }
    let rpc_started = std::time::Instant::now();
    let rpc_method = request_method_name(&request);
    let lane = request_channels::lane(&request);
    let client = state
        .clients
        .lock()
        .await
        .get(&host_id)
        .cloned()
        .ok_or("HOST_CONNECTION_LOST:Host 未连接")?;
    let primary = client.clone();
    let resolved = request_client(&app, &state, &host_id, client, lane).await?;
    let client = resolved.client.clone();
    let host_admission = if matches!(
        request,
        Request::Send { .. }
            | Request::SendQueued { .. }
            | Request::DispatchQueuedMessage { .. }
            | Request::ResumeMessageQueue { .. }
            | Request::OpenAgentSession { .. }
            | Request::CloseAgentSession { .. }
            | Request::ConfirmSideWritesEnded { .. }
            | Request::ConfirmAgentClosed { .. }
            | Request::ArchiveSession { archived: true, .. }
            | Request::UpdateProject { .. }
    ) {
        Some(state.host_agent_admission(&host_id).await)
    } else {
        None
    };
    let _agents = match &host_admission {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    if state.quitting.load(Ordering::SeqCst) {
        return Err("正在退出，任务未发送".into());
    }
    let resource = match &request {
        Request::OpenAgentSession { session_id, .. }
        | Request::Send { session_id, .. }
        | Request::SendQueued { session_id, .. }
        | Request::DispatchQueuedMessage { session_id, .. }
        | Request::ResumeMessageQueue { session_id, .. } => Some(
            continue_protocol::lifecycle::Resource::AgentSession(session_id.clone()),
        ),
        Request::CreateTerminal { terminal_id, .. } => Some(
            continue_protocol::lifecycle::Resource::Terminal(terminal_id.clone()),
        ),
        _ => None,
    };
    if let Some(resource) = resource {
        claim_resource(&state, &host_id, &client, resource).await?;
        if state.quitting.load(Ordering::SeqCst) {
            return Err("正在退出，任务未发送".into());
        }
    }
    if let Request::OpenAgentSession { session_id, .. }
    | Request::DispatchQueuedMessage { session_id, .. }
    | Request::ResumeMessageQueue { session_id, .. } = &request
    {
        state
            .turns
            .lock()
            .await
            .entry((host_id.clone(), session_id.clone()))
            .or_insert_with(|| "open".into());
    }
    let confirms_side_writes = matches!(request, Request::ConfirmSideWritesEnded { .. });
    let archive_targets = if let Request::ArchiveSession {
        session_id,
        archived: true,
    } = &request
    {
        Some(archive_targets(&client, session_id).await?)
    } else {
        None
    };
    let closed_agent = match &request {
        Request::CloseAgentSession { session_id, .. }
        | Request::ConfirmSideWritesEnded { session_id, .. }
        | Request::ConfirmAgentClosed { session_id, .. } => {
            Some((host_id.clone(), session_id.clone()))
        }
        _ => None,
    };
    if let Request::Send {
        session_id,
        request_id,
        ..
    }
    | Request::SendQueued {
        session_id,
        request_id,
        ..
    } = &request
    {
        // Track before transport: an ambiguous send response may still mean it ran.
        state
            .turns
            .lock()
            .await
            .insert((host_id.clone(), session_id.clone()), request_id.clone());
    }
    // Keep ownership even if creation's transport response is lost.
    let created_terminal = if let Request::CreateTerminal { terminal_id, .. } = &request {
        let key = (host_id.clone(), terminal_id.clone());
        let fresh = state.terminals.lock().await.insert(key.clone());
        Some((key, fresh))
    } else {
        None
    };
    let closed_terminal = if let Request::CloseTerminal { terminal_id } = &request {
        Some((host_id.clone(), terminal_id.clone()))
    } else {
        None
    };
    let can_passthrough_raw = match &request {
        Request::EventContent { .. }
        | Request::ReadTerminal { .. }
        | Request::ReadFile { .. }
        | Request::Diff { .. }
        | Request::ChangeDiff { .. }
        | Request::TurnChangeDiff { .. }
        | Request::TaskChangeDiff { .. }
        | Request::GitReview { .. }
        | Request::GitReviewDiff { .. }
        | Request::GitCommits { .. }
        | Request::GitInfo { .. }
        | Request::GitRepositories { .. }
        | Request::Changes { .. }
        | Request::ChangeSummary { .. }
        | Request::LastTurnChanges { .. }
        | Request::TurnChangeSummary { .. }
        | Request::Subagents { .. }
        | Request::SubagentTranscript { .. }
        | Request::PreviewChange { .. }
        | Request::PreviewSource { .. }
        | Request::PreviewMessageImage { .. }
        | Request::Files { .. }
        | Request::BrowseDirectories { .. }
        | Request::MessageQueue { .. } => true,
        Request::Poll { session_id, .. }
        | Request::PollSync { session_id, .. }
        | Request::History { session_id, .. } => state
            .session_agents
            .lock()
            .await
            .contains_key(&(host_id.clone(), session_id.clone())),
        _ => false,
    };
    if can_passthrough_raw {
        let raw_result = client.lock().await.request_raw(request).await;
        let raw = match raw_result {
            Ok(raw) => raw,
            Err(error) => {
                return Err(format_rpc_failure(
                    &host_id,
                    rpc_method,
                    lane,
                    &resolved,
                    rpc_started.elapsed().as_millis() as u64,
                    error,
                )
                .await);
            }
        };
        if !state
            .clients
            .lock()
            .await
            .get(&host_id)
            .is_some_and(|current| Arc::ptr_eq(current, &primary))
        {
            return Err("HOST_CONNECTION_LOST:连接已更新；请求结果待确认，任务不会自动重发".into());
        }
        return ui_raw_response(raw);
    }

    let response = if matches!(
        request,
        Request::AgentCommands { .. }
            | Request::SkillInfo { .. }
            | Request::Models { .. }
            | Request::Send { .. }
            | Request::SendQueued { .. }
            | Request::DispatchQueuedMessage { .. }
            | Request::ResumeMessageQueue { .. }
            | Request::OpenAgentSession { .. }
            | Request::SubagentHistory { .. }
            | Request::RenameSession { .. }
    ) {
        let known_session = match &request {
            Request::Send { session_id, .. }
            | Request::SendQueued { session_id, .. }
            | Request::DispatchQueuedMessage { session_id, .. }
            | Request::ResumeMessageQueue { session_id, .. }
            | Request::OpenAgentSession { session_id, .. }
            | Request::SkillInfo { session_id, .. }
            | Request::RenameSession { session_id, .. }
            | Request::SubagentHistory { session_id, .. } => state
                .session_agents
                .lock()
                .await
                .get(&(host_id.clone(), session_id.clone()))
                .cloned(),
            _ => None,
        };
        let provider_host = host_id.clone();
        let outcome = continue_client::request_with_known_session_config(
            &client,
            known_session,
            request,
            |info| async move {
                providers::with_readonly_store(app, move |store| {
                    store.launch_for_host_session(
                        &provider_host,
                        info.session_id.as_deref(),
                        &info.agent,
                        info.provider_selection.as_ref(),
                        info.provider_name.as_deref(),
                    )
                })
                .await
                .map_err(anyhow::Error::msg)
            },
        )
        .await;
        match outcome {
            Ok((resp, learned)) => {
                if let Some((sid, info)) = learned {
                    state
                        .session_agents
                        .lock()
                        .await
                        .insert((host_id.clone(), sid), info);
                }
                Ok(resp)
            }
            Err(err) => Err(err),
        }
    } else if let Request::CreateSession {
        project_id,
        agent,
        provider_selection,
        provider_name,
    } = request
    {
        let (effective_selection, effective_name) = providers::prepare_create_session(
            app.clone(),
            host_id.clone(),
            agent.clone(),
            provider_selection,
            provider_name,
        )
        .await?;
        let created = client
            .lock()
            .await
            .request(Request::CreateSession {
                project_id,
                agent,
                provider_selection: Some(effective_selection.clone()),
                provider_name: effective_name,
            })
            .await;
        match created {
            Ok(Response::Session { session }) => {
                providers::verify_and_record_created_session(
                    app.clone(),
                    host_id.clone(),
                    effective_selection,
                    &session,
                )
                .await?;
                Ok(Response::Session { session })
            }
            other => other,
        }
    } else if let Request::OpenSideChat {
        session_id: parent_id,
        side_id,
    } = request
    {
        let requested_side_id = side_id.clone();
        let opened = client
            .lock()
            .await
            .request(Request::OpenSideChat {
                session_id: parent_id.clone(),
                side_id,
            })
            .await;
        match opened {
            Ok(Response::Session { session }) => {
                providers::verify_and_record_side_chat(
                    app.clone(),
                    host_id.clone(),
                    parent_id,
                    requested_side_id,
                    &session,
                )
                .await?;
                Ok(Response::Session { session })
            }
            other => other,
        }
    } else {
        client.lock().await.request(request).await
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return Err(format_rpc_failure(
                &host_id,
                rpc_method,
                lane,
                &resolved,
                rpc_started.elapsed().as_millis() as u64,
                error,
            )
            .await);
        }
    };
    if !state
        .clients
        .lock()
        .await
        .get(&host_id)
        .is_some_and(|current| Arc::ptr_eq(current, &primary))
    {
        return Err("HOST_CONNECTION_LOST:连接已更新；请求结果待确认，任务不会自动重发".into());
    }
    if matches!(response, Response::Error { .. })
        && let Some((key, true)) = created_terminal
    {
        state.terminals.lock().await.remove(&key);
        state.owned_instances.lock().await.remove(&(
            key.0,
            continue_protocol::lifecycle::Resource::Terminal(key.1),
        ));
    }
    if matches!(response, Response::Ok)
        && let Some(key) = closed_terminal
    {
        state.terminals.lock().await.remove(&key);
        state.owned_instances.lock().await.remove(&(
            key.0,
            continue_protocol::lifecycle::Resource::Terminal(key.1),
        ));
    }
    if let Some(key) = closed_agent
        && acknowledges_agent_close(&response, confirms_side_writes)
    {
        state.turns.lock().await.remove(&key);
        state.owned_instances.lock().await.remove(&(
            key.0,
            continue_protocol::lifecycle::Resource::AgentSession(key.1),
        ));
    }
    if let Some(ids) = archive_targets
        && matches!(&response, Response::Session { session } if session.archived && session.agent_session_open == Some(false))
    {
        forget_archived_sessions(&state, &host_id, &ids).await;
    }
    if let Response::ProjectUpdated {
        closed_session_ids,
        closed_terminal_ids,
        ..
    } = &response
        && (!closed_session_ids.is_empty() || !closed_terminal_ids.is_empty())
    {
        forget_project_update_resources(&state, &host_id, closed_session_ids, closed_terminal_ids)
            .await;
    }
    remember_session_agents(&state, &host_id, &response).await;
    ui_response(response).map(|r| HostIpcResponse::Parsed(Box::new(r)))
}
async fn archive_targets(client: &Arc<Mutex<Client>>, parent: &str) -> Result<Vec<String>, String> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut ids = vec![parent.to_owned()];
        let mut before = None;
        let mut cursors = std::collections::HashSet::new();
        loop {
            let response = client
                .lock()
                .await
                .request(Request::SideChatHistory {
                    session_id: parent.to_owned(),
                    before,
                })
                .await
                .map_err(|e| format!("{e:#}"))?;
            match response {
                Response::SideChatHistory { sessions, next } => {
                    if let Some(cursor) = &next
                        && (sessions.is_empty() || !cursors.insert(cursor.clone()))
                    {
                        return Err("侧边聊天历史分页未前进，未归档".into());
                    }
                    ids.extend(sessions.into_iter().map(|s| s.id));
                    before = next;
                    if before.is_none() {
                        return Ok(ids);
                    }
                }
                // Older hosts without side chats still support main archive.
                Response::Error { code, .. } if code == "invalid_request" => return Ok(ids),
                Response::Error { message, .. } => return Err(message),
                _ => return Err("无法核对归档会话，未归档".into()),
            }
        }
    })
    .await
    .map_err(|_| "读取归档会话超时，未归档".to_owned())?
}
async fn forget_archived_sessions(state: &Connections, host: &str, ids: &[String]) {
    let mut turns = state.turns.lock().await;
    let mut owned = state.owned_instances.lock().await;
    for id in ids {
        turns.remove(&(host.to_owned(), id.clone()));
        owned.remove(&(
            host.to_owned(),
            continue_protocol::lifecycle::Resource::AgentSession(id.clone()),
        ));
    }
}
async fn forget_project_update_resources(
    state: &Connections,
    host: &str,
    session_ids: &[String],
    terminal_ids: &[String],
) {
    if !session_ids.is_empty() {
        forget_archived_sessions(state, host, session_ids).await;
    }
    if !terminal_ids.is_empty() {
        {
            let mut terminals = state.terminals.lock().await;
            for id in terminal_ids {
                terminals.remove(&(host.to_owned(), id.clone()));
            }
        }
        let mut owned = state.owned_instances.lock().await;
        for id in terminal_ids {
            owned.remove(&(
                host.to_owned(),
                continue_protocol::lifecycle::Resource::Terminal(id.clone()),
            ));
        }
    }
}
fn acknowledges_agent_close(response: &Response, confirms_side_writes: bool) -> bool {
    if confirms_side_writes {
        return matches!(response, Response::Session { session }
            if session.agent_closed_by_confirmation == Some(true));
    }
    matches!(
        response,
        Response::Ok | Response::SideChatClosed | Response::Session { .. }
    )
}
pub fn ui_response(response: Response) -> Result<Response, String> {
    if matches!(response, Response::ProviderSnapshot { .. }) {
        return Err("Provider 凭据不能返回界面".into());
    }
    Ok(response)
}
fn ui_raw_response(raw: Box<serde_json::value::RawValue>) -> Result<HostIpcResponse, String> {
    #[derive(Deserialize)]
    struct KindProbe<'a> {
        #[serde(borrow)]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    if serde_json::from_str::<KindProbe<'_>>(raw.get())
        .ok()
        .and_then(|p| p.kind)
        .as_deref()
        == Some("provider_snapshot")
    {
        return Err("Provider 凭据不能返回界面".into());
    }
    Ok(HostIpcResponse::Raw(raw))
}
#[tauri::command]
async fn disconnect_host(state: State<'_, Connections>, host_id: String) -> Result<(), String> {
    if let Some(task) = state.event_tasks.lock().await.remove(&host_id) {
        task.abort();
    }
    state.clients.lock().await.remove(&host_id);
    state.request_channels.lock().await.remove(&host_id);
    state.agent_admission.lock().await.remove(&host_id);
    state.passwords.lock().await.remove(&host_id);
    state
        .session_agents
        .lock()
        .await
        .retain(|(hid, _), _| hid != &host_id);
    Ok(())
}
pub(crate) fn ensure_private_dir(path: &std::path::Path, label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    latte_work_platform::fs::PrivateDir::prepare(path)
        .map(|_| ())
        .map_err(|error| format!("{label}: {error}"))
}
pub(crate) fn storage_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let root = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())?
        .join(".latte/continue");
    ensure_private_dir(&root, "本地存储目录")?;
    Ok(root)
}
pub(crate) fn app_config_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = storage_root(app)?.join("config");
    ensure_private_dir(&dir, "应用配置目录")?;
    Ok(dir)
}
pub(crate) fn app_cache_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = storage_root(app)?.join("cache");
    ensure_private_dir(&dir, "应用缓存目录")?;
    Ok(dir)
}
pub(crate) fn app_log_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = storage_root(app)?.join("logs");
    ensure_private_dir(&dir, "应用日志目录")?;
    Ok(dir)
}

#[derive(Default)]
struct FrontendLogLimiter {
    window: std::sync::Mutex<Option<(std::time::Instant, u32)>>,
}

impl FrontendLogLimiter {
    fn allow(&self) -> bool {
        let now = std::time::Instant::now();
        let Ok(mut state) = self.window.lock() else {
            return false;
        };
        let Some((started, count)) = state.as_mut() else {
            *state = Some((now, 1));
            return true;
        };
        if now.duration_since(*started) >= std::time::Duration::from_secs(10) {
            *started = now;
            *count = 1;
            return true;
        }
        if *count >= 30 {
            return false;
        }
        *count += 1;
        true
    }
}

#[tauri::command]
fn log_frontend_error(
    view: tauri::Webview,
    limiter: State<'_, FrontendLogLimiter>,
    level: String,
    source: String,
    message: String,
    stack: Option<String>,
) -> Result<(), String> {
    if view.label() != "main" {
        return Err("日志仅接受主工作台界面上报".into());
    }
    if !limiter.allow() {
        return Ok(());
    }
    let clean_source = continue_log::clip_utf8(&continue_log::redact_secrets(&source), 128);
    let clean_msg = continue_log::clip_utf8(&continue_log::redact_secrets(&message), 2048);
    let clean_stack = stack
        .as_deref()
        .map(|s| continue_log::clip_utf8(&continue_log::redact_secrets(s), 4096));
    if level.eq_ignore_ascii_case("warn") {
        tracing::warn!(
            target: "webview",
            source = %clean_source,
            stack = ?clean_stack,
            "{clean_msg}"
        );
    } else {
        tracing::error!(
            target: "webview",
            source = %clean_source,
            stack = ?clean_stack,
            "{clean_msg}"
        );
    }
    Ok(())
}

fn host_file(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app_config_dir(app)?.join("hosts.json"))
}
#[tauri::command]
fn load_hosts(app: tauri::AppHandle) -> Result<Vec<Host>, String> {
    let path = host_file(&app)?;
    if !path.exists() {
        return Ok(vec![]);
    }
    if !path
        .symlink_metadata()
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("SSH 主机配置文件无效".into());
    }
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&data).map_err(|e| e.to_string())
}
fn changed_host_ids(previous: &[Host], hosts: &[Host]) -> Vec<String> {
    let mut changed = std::collections::BTreeSet::new();
    for old in previous {
        match hosts.iter().find(|host| host.id == old.id) {
            Some(next) if next == old => {}
            _ => {
                changed.insert(old.id.clone());
            }
        }
    }
    for next in hosts {
        if !previous.iter().any(|old| old.id == next.id) {
            changed.insert(next.id.clone());
        }
    }
    changed.into_iter().collect()
}
#[tauri::command]
async fn save_hosts(app: tauri::AppHandle, hosts: Vec<Host>) -> Result<Vec<String>, String> {
    let previous = load_hosts(app.clone())?;
    let changed = changed_host_ids(&previous, &hosts);
    let removed: Vec<_> = previous
        .into_iter()
        .filter(|old| !hosts.iter().any(|host| host.id == old.id))
        .collect();
    if !removed.is_empty() {
        providers::with_store(app.clone(), move |store| {
            for host in removed {
                store.forget_host(&host.id)?;
            }
            Ok(())
        })
        .await?;
    }
    let path = host_file(&app)?;
    let directory = latte_work_platform::fs::PrivateDir::prepare(
        path.parent().ok_or("Invalid host configuration path")?,
    )
    .map_err(|e| e.to_string())?;
    let mut temp = directory
        .tempfile(".hosts-", ".tmp")
        .map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(temp.as_file_mut(), &hosts).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(changed)
}
#[tauri::command]
async fn choose_reference_path(
    app: tauri::AppHandle,
    directory: bool,
) -> Result<Option<String>, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    let dialog = app.dialog().file().set_title(if directory {
        "引用文件夹"
    } else {
        "引用文件"
    });
    let callback = move |file: Option<tauri_plugin_dialog::FilePath>| {
        let result = file
            .map(|p| {
                p.into_path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| e.to_string())
            })
            .transpose();
        let _ = send.send(result);
    };
    if directory {
        dialog.pick_folder(callback);
    } else {
        dialog.pick_file(callback);
    }
    receive.await.map_err(|e| e.to_string())?
}
#[tauri::command]
async fn choose_project_folder(
    app: tauri::AppHandle,
) -> Result<Option<project_folder::ProjectFolder>, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择项目文件夹")
        .pick_folder(move |folder| {
            let result = folder
                .map(|p| {
                    p.into_path()
                        .map_err(|e| e.to_string())
                        .and_then(project_folder::ProjectFolder::try_from)
                })
                .transpose();
            let _ = send.send(result);
        });
    receive.await.map_err(|e| e.to_string())?
}
#[tauri::command]
async fn choose_identity_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择 SSH 身份文件")
        .pick_file(move |file| {
            let result = file
                .map(|p| {
                    p.into_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string())
                })
                .transpose();
            let _ = send.send(result);
        });
    receive.await.map_err(|e| e.to_string())?
}
#[tauri::command]
async fn reveal_project(
    app: tauri::AppHandle,
    state: State<'_, Connections>,
    host_id: String,
    project_id: String,
) -> Result<(), String> {
    if host_id != "local" {
        return Err("仅本机项目可在文件管理器中显示".into());
    }
    let client = state
        .clients
        .lock()
        .await
        .get(&host_id)
        .cloned()
        .ok_or("Host 未连接")?;
    let response = client
        .lock()
        .await
        .request(Request::Projects)
        .await
        .map_err(|e| e.to_string())?;
    let Response::Projects { projects } = response else {
        return Err("项目列表不可用".into());
    };
    let project = projects
        .into_iter()
        .find(|p| p.id == project_id)
        .ok_or("项目不存在")?;
    let path = PathBuf::from(project.path)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !path.is_dir() {
        return Err("项目目录不存在".into());
    }
    app.opener()
        .reveal_item_in_dir(&path)
        .map_err(|e| format!("无法在文件管理器中显示项目：{e}"))
}
#[tauri::command]
fn desktop_platform() -> &'static str {
    std::env::consts::OS
}
/// Expand `~/` and require a bounded absolute path before any file-manager call.
fn resolve_reveal_path(raw: &str, home: &std::path::Path) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("路径为空".into());
    }
    if raw.len() > 1024 {
        return Err("路径超出限制".into());
    }
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        if rest.is_empty() {
            return Err("路径无效".into());
        }
        home.join(rest)
    } else if raw.starts_with('~') {
        // `~` and `~user` forms have no meaning on this host.
        return Err("路径无效".into());
    } else {
        PathBuf::from(raw)
    };
    if !expanded.is_absolute() {
        return Err("仅支持绝对路径".into());
    }
    if expanded.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("路径无效".into());
    }
    Ok(expanded)
}
/// Reveal one validated local absolute path through the platform file manager.
#[tauri::command]
async fn reveal_path(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let path = local_target(&path)?;
    app.opener()
        .reveal_item_in_dir(&path)
        .map_err(|error| error.to_string())
}
fn reveal_home() -> Result<PathBuf, String> {
    latte_work_platform::dirs::home_dir().map_err(|error| error.to_string())
}
fn local_target(raw: &str) -> Result<PathBuf, String> {
    let path = resolve_reveal_path(raw, &reveal_home()?)?;
    if !path.exists() {
        return Err("文件不存在或已移动".into());
    }
    Ok(path)
}
/// Keep path validation and symlink resolution, while letting the OS choose how
/// to open every existing target (including apps, installers and executables).
fn resolve_open_target(raw: &str) -> Result<PathBuf, String> {
    local_target(raw)?
        .canonicalize()
        .map_err(|_| "无法解析路径".to_string())
}
/// Refuse saving onto the source itself: `fs::copy` truncates same-inode
/// targets (plain duplicates, hard links and symlinks alike), and a
/// post-failure cleanup would then delete the original.
fn guard_save_destination(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let same = match (source.metadata(), destination.metadata()) {
        (Ok(s), Ok(d)) => (s.dev(), s.ino()) == (d.dev(), d.ino()),
        _ => false,
    };
    #[cfg(windows)]
    let same = if destination.exists() {
        let source = std::fs::File::open(source).map_err(|error| error.to_string())?;
        let destination = std::fs::File::open(destination).map_err(|error| error.to_string())?;
        latte_work_platform::fs::file_identity(&source).map_err(|error| error.to_string())?
            == latte_work_platform::fs::file_identity(&destination)
                .map_err(|error| error.to_string())?
    } else {
        false
    };
    if same {
        return Err("保存目标与源文件相同，已保留原文件".into());
    }
    Ok(())
}
#[cfg(not(windows))]
async fn run_bounded(mut command: tokio::process::Command, failure: &str) -> Result<(), String> {
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        command.kill_on_drop(true).status(),
    )
    .await
    .map_err(|_| format!("{failure}超时"))?
    .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(failure.to_string());
    }
    Ok(())
}
/// Open the explicitly selected local path with its platform default handler.
#[tauri::command]
async fn open_path(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let path = resolve_open_target(&path)?;
    #[cfg(windows)]
    return app
        .opener()
        .open_path(path.to_str().ok_or("Path is not UTF-8")?, None::<&str>)
        .map_err(|error| error.to_string());
    #[cfg(not(windows))]
    let _ = app;
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = tokio::process::Command::new("/usr/bin/open");
        command.arg(&path);
        command
    };
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    let command = {
        let mut command = tokio::process::Command::new("xdg-open");
        command.arg(&path);
        command
    };
    #[cfg(not(windows))]
    run_bounded(command, "无法打开该文件").await
}
#[cfg(windows)]
fn strip_windows_verbatim_prefix(path: &std::path::Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}
#[cfg(windows)]
fn windows_vscode_url(path: &std::path::Path) -> Result<tauri::Url, String> {
    let clean = strip_windows_verbatim_prefix(path);
    let normalized = clean.to_string_lossy().replace('\\', "/");
    let mut url = tauri::Url::parse("vscode://file/").map_err(|error| error.to_string())?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "无法构造 VS Code 链接".to_string())?;
        segments.clear();
        for segment in normalized.split('/').filter(|part| !part.is_empty()) {
            segments.push(segment);
        }
    }
    Ok(url)
}
#[cfg(windows)]
fn find_windows_vscode_in(
    path_env: Option<&std::ffi::OsStr>,
    standard_roots: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let direct = dir.join("Code.exe");
            if direct.is_file() {
                return Some(direct);
            }
            if dir.join("code.cmd").is_file()
                && let Some(parent) = dir.parent()
            {
                let sibling = parent.join("Code.exe");
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
    }
    standard_roots
        .iter()
        .map(|root| root.join("Microsoft VS Code").join("Code.exe"))
        .find(|candidate| candidate.is_file())
}
#[cfg(windows)]
fn find_windows_vscode() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs"));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir));
        }
    }
    find_windows_vscode_in(std::env::var_os("PATH").as_deref(), &roots)
}
/// Open one local path in VS Code when it is installed.
#[tauri::command]
async fn open_in_vscode(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let path = local_target(&path)?;
    #[cfg(windows)]
    {
        let clean = strip_windows_verbatim_prefix(&path);
        if let Some(exe) = find_windows_vscode()
            && std::process::Command::new(&exe)
                .arg(&clean)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_ok()
        {
            return Ok(());
        }
        let url = windows_vscode_url(&clean)?;
        app.opener()
            .open_url(url.as_str(), None::<&str>)
            .map_err(|_| "未找到 VS Code，请安装后重试".to_string())
    }
    #[cfg(not(windows))]
    let _ = app;
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = tokio::process::Command::new("/usr/bin/open");
        command.arg("-a").arg("Visual Studio Code").arg(&path);
        command
    };
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    let command = {
        let mut command = tokio::process::Command::new("code");
        command.arg(&path);
        command
    };
    #[cfg(not(windows))]
    run_bounded(command, "未找到 VS Code，请安装后重试").await
}
/// Copy one local file to a user-chosen destination through a save dialog.
#[tauri::command]
async fn save_local_file_as(
    app: tauri::AppHandle,
    path: String,
    name: String,
) -> Result<Option<String>, String> {
    let source = local_target(&path)?;
    if !source.is_file() {
        return Err("仅支持保存文件".into());
    }
    let bound = source.metadata().map_err(|e| e.to_string())?.len();
    if bound > 512 * 1024 * 1024 {
        return Err("文件超出 512MB，不支持另存".into());
    }
    let Some(destination) = browser_downloads::choose_save(&app, &name, None).await? else {
        return Ok(None);
    };
    guard_save_destination(&source, &destination)?;
    // Cleanup may only remove output this run created; a pre-existing file
    // the copy merely failed to overwrite stays untouched.
    let pre_existing = destination.exists();
    let copied = tokio::fs::copy(&source, &destination)
        .await
        .map_err(|e| e.to_string())?;
    if copied != bound {
        if !pre_existing {
            let _ = tokio::fs::remove_file(&destination).await;
        }
        return Err("文件在复制期间发生变化，请重试".into());
    }
    Ok(Some(destination.to_string_lossy().into_owned()))
}
/// Write bounded bytes to a user-chosen destination through a save dialog.
#[tauri::command]
async fn save_file_as(
    app: tauri::AppHandle,
    name: String,
    data: Vec<u8>,
) -> Result<Option<String>, String> {
    if data.len() > 32 * 1024 * 1024 {
        return Err("内容超出 32MB，不支持另存".into());
    }
    let Some(destination) = browser_downloads::choose_save(&app, &name, None).await? else {
        return Ok(None);
    };
    tokio::fs::write(&destination, &data)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(destination.to_string_lossy().into_owned()))
}
/// Read a bounded plain-text local file for clipboard copy; binary content is refused.
#[tauri::command]
async fn read_local_text(path: String) -> Result<String, String> {
    let path = local_target(&path)?;
    if !path.is_file() {
        return Err("仅支持复制文件内容".into());
    }
    let bound = path.metadata().map_err(|e| e.to_string())?.len();
    if bound > 2 * 1024 * 1024 {
        return Err("文件超过 2MB，不支持复制内容".into());
    }
    let data = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
    let sniff = data.len().min(8192);
    if data[..sniff].contains(&0) {
        return Err("二进制文件不支持复制内容".into());
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}
#[cfg(test)]
mod reveal_path_tests {
    use super::resolve_reveal_path;
    #[cfg(unix)]
    use std::path::PathBuf;
    #[cfg(unix)]
    #[test]
    fn expands_home_and_keeps_absolute_paths() {
        let home = std::path::Path::new("/Users/dev");
        assert_eq!(
            resolve_reveal_path("~/Downloads/a.dmg", home).unwrap(),
            PathBuf::from("/Users/dev/Downloads/a.dmg")
        );
        assert_eq!(
            resolve_reveal_path(" /tmp/x/y.bin ", home).unwrap(),
            PathBuf::from("/tmp/x/y.bin")
        );
    }
    #[cfg(windows)]
    #[test]
    fn windows_local_paths_and_save_identity_preserve_native_semantics() {
        let home = std::path::Path::new(r"C:\Users\fixture");
        assert_eq!(
            resolve_reveal_path("~/Downloads/test.txt", home).unwrap(),
            home.join("Downloads/test.txt")
        );
        for path in [r"C:\project\file.txt", r"\\?\C:\project\file.txt"] {
            assert_eq!(
                resolve_reveal_path(path, home).unwrap(),
                std::path::PathBuf::from(path)
            );
        }
        let directory = std::env::temp_dir().join(format!("lw-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let source = directory.join("source.txt");
        let alias = directory.join("alias.txt");
        std::fs::write(&source, b"original").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        assert!(super::guard_save_destination(&source, &source).is_err());
        assert!(super::guard_save_destination(&source, &alias).is_err());
        assert!(super::guard_save_destination(&source, &directory.join("new.txt")).is_ok());
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn rejects_relative_tilde_and_hostile_paths() {
        let home = std::path::Path::new("/Users/dev");
        for raw in [
            "",
            "relative/path.txt",
            "~",
            "~carol/notes.md",
            "~/",
            "/tmp/\0hidden",
            &format!("/tmp/{}", "x".repeat(1024)),
            "./local",
        ] {
            assert!(resolve_reveal_path(raw, home).is_err(), "{raw} 被放行");
        }
    }
    #[cfg(unix)]
    #[test]
    fn resolves_open_targets_without_file_type_restrictions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("latte-open-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Tool.app/Contents")).unwrap();
        for name in [
            "installer.dmg",
            "installer.pkg",
            "installer.PKG",
            "job.terminal",
            "job.command",
            "job.desktop",
            "notes.txt",
            "executable",
        ] {
            let file = dir.join(name);
            std::fs::write(&file, b"fixture only; never launched").unwrap();
            if name == "executable" {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            assert_eq!(
                super::resolve_open_target(file.to_str().unwrap()).unwrap(),
                file.canonicalize().unwrap(),
            );
        }
        symlink(dir.join("Tool.app"), dir.join("report.txt")).unwrap();
        for name in ["Tool.app", "report.txt", ""] {
            let path = dir.join(name);
            assert_eq!(
                super::resolve_open_target(path.to_str().unwrap()).unwrap(),
                path.canonicalize().unwrap(),
            );
        }
        symlink(dir.join("missing"), dir.join("broken.txt")).unwrap();
        for name in ["missing", "broken.txt"] {
            assert!(super::resolve_open_target(dir.join(name).to_str().unwrap()).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn saves_refuse_the_source_identity() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("latte-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.txt");
        std::fs::write(&source, b"original").unwrap();
        let hardlink = dir.join("hardlink.txt");
        std::fs::hard_link(&source, &hardlink).unwrap();
        let symlink = dir.join("symlink.txt");
        std::os::unix::fs::symlink(&source, &symlink).unwrap();
        let other = dir.join("other.txt");
        std::fs::write(&other, b"other").unwrap();
        for destination in [&source, &hardlink, &symlink] {
            assert!(
                super::guard_save_destination(&source, destination).is_err(),
                "{} 与源同 inode 却被放行",
                destination.display()
            );
        }
        assert!(super::guard_save_destination(&source, &other).is_ok());
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        let _ = std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn acknowledges_legacy_and_current_side_chat_close_responses() {
        use continue_protocol::Response;
        assert!(super::acknowledges_agent_close(&Response::Ok, false));
        assert!(super::acknowledges_agent_close(
            &Response::SideChatClosed,
            false
        ));
        assert!(!super::acknowledges_agent_close(
            &Response::Error {
                code: "busy".into(),
                message: "busy".into(),
            },
            false
        ));
    }
    #[test]
    fn changed_host_ids_reports_only_added_removed_or_modified_hosts() {
        use super::{Host, SshAuthMode, changed_host_ids};
        use continue_protocol::TimeoutProfile;
        let host = |id: &str, ssh: &str| Host {
            id: id.into(),
            name: id.into(),
            ssh: Some(ssh.into()),
            server_path: None,
            auth: SshAuthMode::None,
            identity_file: None,
            port: None,
            platform: Default::default(),
            timeout_profile: TimeoutProfile::Standard,
        };
        let previous = vec![host("alpha", "dev@alpha"), host("beta", "dev@beta")];
        let next = vec![
            host("alpha", "dev@alpha"),
            host("beta", "ops@beta"),
            host("gamma", "dev@gamma"),
        ];
        assert_eq!(changed_host_ids(&previous, &next), vec!["beta", "gamma"]);
        assert_eq!(
            changed_host_ids(&next, &[host("alpha", "dev@alpha")]),
            vec!["beta", "gamma"]
        );
        let mut slow_alpha = host("alpha", "dev@alpha");
        slow_alpha.timeout_profile = TimeoutProfile::SlowDisk;
        assert_eq!(
            changed_host_ids(&[host("alpha", "dev@alpha")], &[slow_alpha]),
            vec!["alpha"]
        );
    }
}
#[cfg(any(target_os = "macos", test))]
const WEB_CONTENT_RECOVERY_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(any(target_os = "macos", test))]
const WEB_CONTENT_RECOVERY_MAX_ATTEMPTS: usize = 4;
#[cfg(any(target_os = "macos", test))]
const WEB_CONTENT_RECOVERY_BACKOFFS_MS: [u64; WEB_CONTENT_RECOVERY_MAX_ATTEMPTS] =
    [150, 500, 1500, 3000];
#[cfg(target_os = "macos")]
const WEB_CONTENT_NAVIGATE_FALLBACK_DELAY: std::time::Duration =
    std::time::Duration::from_millis(800);

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct WebContentRecoveryGuard {
    recent: std::sync::Mutex<std::collections::VecDeque<std::time::Instant>>,
    main_load_epoch: std::sync::atomic::AtomicU64,
    last_main_url: std::sync::Mutex<Option<tauri::Url>>,
}

#[cfg(any(target_os = "macos", test))]
impl WebContentRecoveryGuard {
    fn note_main_page_load_started(&self, url: &tauri::Url) {
        self.main_load_epoch.fetch_add(1, Ordering::SeqCst);
        if url.as_str() != "about:blank"
            && let Ok(mut saved) = self.last_main_url.lock()
        {
            *saved = Some(url.clone());
        }
    }

    fn main_load_epoch(&self) -> u64 {
        self.main_load_epoch.load(Ordering::SeqCst)
    }

    fn fallback_url(&self, live_url: Option<tauri::Url>) -> Option<tauri::Url> {
        if let Some(url) = live_url
            && url.as_str() != "about:blank"
        {
            return Some(url);
        }
        self.last_main_url
            .lock()
            .ok()
            .and_then(|saved| saved.clone())
    }

    fn record_and_backoff_at(
        &self,
        now: std::time::Instant,
    ) -> Option<(usize, std::time::Duration)> {
        let Ok(mut recent) = self.recent.lock() else {
            return None;
        };
        while recent.front().is_some_and(|stamp| {
            now.saturating_duration_since(*stamp) >= WEB_CONTENT_RECOVERY_WINDOW
        }) {
            recent.pop_front();
        }
        if recent.len() >= WEB_CONTENT_RECOVERY_MAX_ATTEMPTS {
            return None;
        }
        recent.push_back(now);
        let attempt = recent.len();
        let delay_ms = WEB_CONTENT_RECOVERY_BACKOFFS_MS[attempt - 1];
        Some((attempt, std::time::Duration::from_millis(delay_ms)))
    }

    #[cfg(target_os = "macos")]
    fn record_and_backoff(&self) -> Option<(usize, std::time::Duration)> {
        self.record_and_backoff_at(std::time::Instant::now())
    }
}

#[cfg(target_os = "macos")]
fn handle_web_content_process_terminated(webview: &tauri::Webview) {
    let label = webview.label().to_owned();
    let app = webview.app_handle().clone();
    if label != "main" {
        tracing::warn!(
            target: "continue_desktop::webview",
            label = %label,
            "child WebContent process terminated; deferring reload until revisited"
        );
        return;
    }
    if app.state::<Connections>().quitting.load(Ordering::SeqCst) {
        return;
    }
    // Reclaim child browser WKWebViews immediately to shed WebKit memory before
    // reloading the main workbench surface.
    browser::close_all(&app);
    let guard = app.state::<WebContentRecoveryGuard>();
    let epoch_before = guard.main_load_epoch();
    let fallback_url = guard.fallback_url(webview.url().ok());
    let Some((attempt, delay)) = guard.record_and_backoff() else {
        tracing::error!(
            target: "continue_desktop::webview",
            max_attempts = WEB_CONTENT_RECOVERY_MAX_ATTEMPTS,
            "main WebContent process terminated repeatedly within recovery window; halting auto-reload"
        );
        return;
    };
    tracing::error!(
        target: "continue_desktop::webview",
        attempt = attempt,
        delay_ms = delay.as_millis() as u64,
        url = ?fallback_url.as_ref().map(tauri::Url::as_str),
        "main WebContent process terminated; scheduling asynchronous workbench recovery"
    );
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if app.state::<Connections>().quitting.load(Ordering::SeqCst)
            || app.state::<WebContentRecoveryGuard>().main_load_epoch() != epoch_before
        {
            return;
        }
        let app_for_reload = app.clone();
        let url_for_reload = fallback_url.clone();
        let _ = app.run_on_main_thread(move || {
            if app_for_reload
                .state::<Connections>()
                .quitting
                .load(Ordering::SeqCst)
                || app_for_reload
                    .state::<WebContentRecoveryGuard>()
                    .main_load_epoch()
                    != epoch_before
            {
                return;
            }
            let Some(main_view) = app_for_reload.get_webview("main") else {
                return;
            };
            if let Err(reload_err) = main_view.reload() {
                tracing::warn!(
                    target: "continue_desktop::webview",
                    error = %reload_err,
                    "main webview reload failed after WebContent termination; attempting navigate"
                );
                if let Some(url) = url_for_reload
                    && let Err(nav_err) = main_view.navigate(url)
                {
                    tracing::error!(
                        target: "continue_desktop::webview",
                        error = %nav_err,
                        "main webview navigate fallback failed after WebContent termination"
                    );
                }
            }
        });
        // WKWebView.reload() can silently no-op after a Jetsam termination on a
        // custom scheme URL. If PageLoadEvent::Started never fired, force a fresh
        // navigation to respawn the WebContent process.
        tokio::time::sleep(WEB_CONTENT_NAVIGATE_FALLBACK_DELAY).await;
        if app.state::<Connections>().quitting.load(Ordering::SeqCst)
            || app.state::<WebContentRecoveryGuard>().main_load_epoch() != epoch_before
        {
            return;
        }
        let Some(url) = fallback_url else {
            return;
        };
        let app_for_nav = app.clone();
        let _ = app.run_on_main_thread(move || {
            if app_for_nav
                .state::<Connections>()
                .quitting
                .load(Ordering::SeqCst)
                || app_for_nav
                    .state::<WebContentRecoveryGuard>()
                    .main_load_epoch()
                    != epoch_before
            {
                return;
            }
            if let Some(main_view) = app_for_nav.get_webview("main") {
                tracing::warn!(
                    target: "continue_desktop::webview",
                    url = %url,
                    "main webview reload did not start page load; forcing navigate recovery"
                );
                if let Err(nav_err) = main_view.navigate(url) {
                    tracing::error!(
                        target: "continue_desktop::webview",
                        error = %nav_err,
                        "main webview forced navigate recovery failed"
                    );
                }
            }
        });
    });
}

pub fn run() {
    let askpass_mode = std::env::var("CONTINUE_SSH_ASKPASS").as_deref() == Ok("1")
        || std::env::var("LATTE_WORK_SSH_ASKPASS").as_deref() == Ok("1");
    if askpass_mode {
        let result = std::env::var_os("CONTINUE_SSH_ASKPASS_SOCKET")
            .or_else(|| std::env::var_os("LATTE_WORK_SSH_ASKPASS_SOCKET"))
            .ok_or_else(|| "missing askpass socket".to_string())
            .and_then(|path| askpass_helper(PathBuf::from(path)));
        if let Err(error) = &result {
            eprintln!("continue-desktop askpass: {error}");
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Connections::default())
        .manage(FrontendLogLimiter::default())
        .manage(browser::Tools::default())
        .manage(browser_downloads::Downloads::default());
    #[cfg(target_os = "macos")]
    let builder = builder
        .manage(WebContentRecoveryGuard::default())
        .on_web_content_process_terminate(handle_web_content_process_terminated);
    builder
        .setup(|app| {
            if let Ok(log_dir) = app_log_dir(app.handle()) {
                let mut cfg = continue_log::LogConfig::new(log_dir, "desktop.log");
                cfg.mirror_stderr = cfg!(debug_assertions)
                    || std::env::var("CONTINUE_LOG_STDERR").as_deref() == Ok("1");
                let _ = continue_log::init_global(cfg, "continue-desktop");
                tracing::info!(target: "continue_desktop", "Continue desktop initialized");
            }
            Ok(())
        })
        .menu(|app| {
            let menu = tauri::menu::Menu::default(app)?;
            #[cfg(target_os = "macos")]
            if let Some(tauri::menu::MenuItemKind::Submenu(application)) = menu.items()?.first() {
                // Tauri's default macOS app submenu ends in native terminate:.
                // Replace it with an event-backed item also invoked by macos_quit.m.
                let position = application.items()?.len() - 1;
                application.remove_at(position)?;
                let quit = tauri::menu::MenuItem::with_id(
                    app,
                    "latte-quit",
                    "退出 Continue",
                    true,
                    Some("CmdOrCtrl+Q"),
                )?;
                application.insert(&quit, position)?;
            }
            let tools = tauri::menu::Submenu::with_id(app, "browser-menu", "浏览器", true)?;
            for (id, title, shortcut) in [
                ("find", "在页面中查找", "CmdOrCtrl+F"),
                ("print", "打印…", "CmdOrCtrl+P"),
                ("zoom-in", "放大", "CmdOrCtrl+Plus"),
                ("zoom-out", "缩小", "CmdOrCtrl+-"),
                ("zoom-reset", "实际大小", "CmdOrCtrl+0"),
                ("history", "历史记录", "CmdOrCtrl+Y"),
            ] {
                tools.append(&tauri::menu::MenuItem::with_id(
                    app,
                    format!("browser-{id}"),
                    title,
                    true,
                    Some(shortcut),
                )?)?;
            }
            menu.append(&tools)?;
            Ok(menu)
        })
        .on_menu_event(|app, event| {
            if event.id().as_ref() == "latte-quit" {
                app.exit(0);
            } else if let Some(action) = event.id().as_ref().strip_prefix("browser-") {
                let _ = app.emit_to("main", "browser-shortcut", action);
            }
        })
        .on_page_load(|webview, payload| {
            if webview.label() == "main"
                && matches!(payload.event(), tauri::webview::PageLoadEvent::Started)
            {
                // Reclaim any child browser WKWebViews orphaned by a main WebView reload or crash.
                browser::close_all(webview.app_handle());
                #[cfg(target_os = "macos")]
                webview
                    .app_handle()
                    .state::<WebContentRecoveryGuard>()
                    .note_main_page_load_started(payload.url());
            }
        })
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Closing the window must preserve its WebView and in-memory drafts.
                // Explicit application Quit is deliberately not intercepted.
                if window.hide().is_ok() {
                    api.prevent_close();
                }
            }
            #[cfg(windows)]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<Connections>();
                if window.label() == "main" {
                    state.request_quit(
                        || api.prevent_close(),
                        || lifecycle::quit(window.app_handle().clone()),
                    );
                }
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            lifecycle::app_close_ready,
            browser::browser_create,
            browser::browser_sync,
            browser::browser_site_info,
            browser::browser_site_data,
            browser::browser_action,
            browser::browser_close,
            browser::browser_find,
            browser::browser_capture,
            browser::browser_preview,
            browser::browser_clear_data,
            browser_downloads::browser_downloads,
            browser_downloads::browser_clear_downloads,
            browser_downloads::browser_reveal_download,
            browser::open_external_url,
            browser::browser_open_external_app,
            browser::browser_dismiss_external_app,
            connect_host,
            disconnect_host,
            host_request,
            log_frontend_error,
            providers::provider_request,
            providers::agent_environments,
            providers::save_agent_environment,
            providers::fetch_provider_models,
            providers::bind_agent_provider,
            providers::authorize_host_provider,
            providers::agent_providers,
            load_hosts,
            save_hosts,
            choose_project_folder,
            choose_reference_path,
            source_preview::system_preview,
            source_preview::preview_pdf,
            paste::clipboard_file_paths,
            paste::copy_image,
            paste::paste_stage,
            paste::finish_paste_upload,
            paste::import_clipboard_file,
            choose_identity_file,
            reveal_project,
            reveal_path,
            open_path,
            open_in_vscode,
            save_local_file_as,
            save_file_as,
            read_local_text,
            desktop_platform
        ])
        .build(tauri::generate_context!())
        .expect("failed to build Continue desktop")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = &event {
                let state = app.state::<Connections>();
                state.request_quit(|| api.prevent_exit(), || lifecycle::quit(app.clone()));
            }
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event
                && let Some(window) = app.get_window("main")
            {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_then_exit_preserves_the_window_until_one_cleanup_finishes() {
        let state = Connections::default();
        let mut prevented = 0;
        let mut started = 0;
        for _ in 0..2 {
            state.request_quit(|| prevented += 1, || started += 1);
        }
        state.exit_ready.store(true, Ordering::SeqCst);
        state.request_quit(|| prevented += 1, || started += 1);
        assert_eq!((prevented, started), (2, 1));
    }
    #[tokio::test]
    async fn archived_family_is_removed_from_quit_tracking_without_touching_other_hosts() {
        use continue_protocol::lifecycle::Resource;
        let state = Connections::default();
        let ids: Vec<_> = (0..129).map(|n| format!("family-{n}")).collect();
        for host in ["local", "remote"] {
            for id in &ids {
                state
                    .turns
                    .lock()
                    .await
                    .insert((host.into(), id.clone()), "request".into());
                state.owned_instances.lock().await.insert(
                    (host.into(), Resource::AgentSession(id.clone())),
                    "server".into(),
                );
            }
        }
        state
            .turns
            .lock()
            .await
            .insert(("remote".into(), "other".into()), "request".into());
        forget_archived_sessions(&state, "remote", &ids).await;
        assert_eq!(state.turns.lock().await.len(), 130);
        assert_eq!(state.owned_instances.lock().await.len(), 129);
        assert!(
            !state
                .turns
                .lock()
                .await
                .contains_key(&("remote".into(), ids[0].clone()))
        );
        assert!(matches!(
            request_channels::lane(&Request::ArchiveSession {
                session_id: "parent".into(),
                archived: true
            }),
            request_channels::Lane::Control
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_update_forgets_closed_sessions_and_terminals_only_for_target_host() {
        use continue_protocol::lifecycle::Resource;
        let state = Connections::default();
        for host in ["local", "remote"] {
            state
                .turns
                .lock()
                .await
                .insert((host.into(), "session-1".into()), "req".into());
            state.owned_instances.lock().await.insert(
                (host.into(), Resource::AgentSession("session-1".into())),
                "srv".into(),
            );
            state
                .terminals
                .lock()
                .await
                .insert((host.into(), "term-1".into()));
            state
                .terminals
                .lock()
                .await
                .insert((host.into(), "term-keep".into()));
            state.owned_instances.lock().await.insert(
                (host.into(), Resource::Terminal("term-1".into())),
                "srv".into(),
            );
            state.owned_instances.lock().await.insert(
                (host.into(), Resource::Terminal("term-keep".into())),
                "srv".into(),
            );
        }

        forget_project_update_resources(
            &state,
            "remote",
            &["session-1".into()],
            &["term-1".into()],
        )
        .await;

        let turns = state.turns.lock().await;
        let terminals = state.terminals.lock().await;
        let owned = state.owned_instances.lock().await;
        assert!(!turns.contains_key(&("remote".into(), "session-1".into())));
        assert!(turns.contains_key(&("local".into(), "session-1".into())));
        assert!(!terminals.contains(&("remote".into(), "term-1".into())));
        assert!(terminals.contains(&("remote".into(), "term-keep".into())));
        assert!(terminals.contains(&("local".into(), "term-1".into())));
        assert!(
            !owned.contains_key(&("remote".into(), Resource::AgentSession("session-1".into())))
        );
        assert!(!owned.contains_key(&("remote".into(), Resource::Terminal("term-1".into()))));
        assert!(owned.contains_key(&("remote".into(), Resource::Terminal("term-keep".into()))));
        assert!(owned.contains_key(&("local".into(), Resource::Terminal("term-1".into()))));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn archive_snapshot_reads_all_child_pages_without_opening_or_sending() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("ct-archive-pages-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let binary = directory.join("bridge");
        std::fs::write(&binary, r#"#!/usr/bin/env python3
import sys,json
for line in sys.stdin:
    r=json.loads(line)
    if r['method']=='hello': out={'kind':'hello','version':1,'server_id':'fixture','agents':[]}
    elif r['method']=='side_chat_history':
        assert r['session_id']=='parent'
        start=0 if r['before'] is None else 100
        end=100 if start==0 else 129
        rows=[{'id':f'side-{n}','project_id':'p','title':'side','agent':'codex','status':'completed','created_at':0} for n in range(start,end)]
        out={'kind':'side_chat_history','sessions':rows,'next':'side-99' if start==0 else None}
    else: raise AssertionError(r)
    print(json.dumps(out),flush=True)
"#).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let client = Arc::new(Mutex::new(
            Client::local(&binary, Some(&directory)).await.unwrap(),
        ));
        let ids = archive_targets(&client, "parent").await.unwrap();
        assert_eq!(ids.len(), 130);
        assert_eq!(ids[0], "parent");
        assert_eq!(ids[129], "side-128");
        drop(client);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn side_write_confirmation_releases_ownership_only_with_a_close_acknowledgement() {
        let response: Response = serde_json::from_value(serde_json::json!({
            "kind": "session",
            "session": {
                "id": "side", "project_id": "project", "title": "Side", "agent": "codex",
                "status": "completed", "created_at": 0,
            },
        }))
        .unwrap();
        let Response::Session { mut session } = response else {
            panic!("session response");
        };
        assert!(!acknowledges_agent_close(
            &Response::Session {
                session: session.clone()
            },
            true
        ));
        session.agent_closed_by_confirmation = Some(false);
        assert!(!acknowledges_agent_close(
            &Response::Session {
                session: session.clone()
            },
            true
        ));
        session.agent_closed_by_confirmation = Some(true);
        assert!(acknowledges_agent_close(
            &Response::Session { session },
            true
        ));
    }

    #[test]
    fn native_provider_snapshots_cannot_reach_the_webview() {
        let response: Response = serde_json::from_value(serde_json::json!({
            "kind": "provider_snapshot",
            "snapshot": {
                "provider": {
                    "id": "provider", "name": "Fixture", "protocol": "anthropic_messages",
                    "base_url": "https://example.test", "model": "model", "auth": "api_key",
                    "has_credential": true
                },
                "credential": "native-only-secret"
            }
        }))
        .unwrap();
        assert!(!format!("{response:?}").contains("native-only-secret"));
        let error = ui_response(response).unwrap_err();
        assert!(!error.contains("native-only-secret"));
        assert!(
            ui_response(Response::Providers {
                providers: vec![],
                bindings: vec![]
            })
            .is_ok()
        );
    }

    #[test]
    fn old_host_records_default_to_openssh_and_password_is_not_serialized() {
        let host: Host = serde_json::from_str(
            r#"{"id":"remote","name":"devbox","ssh":"devbox","server_path":"/server","password":"secret"}"#,
        )
        .unwrap();
        assert!(matches!(host.auth, SshAuthMode::None));
        assert_eq!(host.platform, continue_client::SshPlatform::Unix);
        assert_eq!(
            host.timeout_profile,
            continue_protocol::TimeoutProfile::Standard
        );
        let json = serde_json::to_string(&Host {
            auth: SshAuthMode::Password,
            platform: continue_client::SshPlatform::Windows,
            ..host
        })
        .unwrap();
        assert!(json.contains("\"auth\":\"password\""));
        let restored: Host = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.platform, continue_client::SshPlatform::Windows);
        assert!(!json.contains("password\":\"secret"));
    }

    #[test]
    fn cached_password_is_only_reused_for_the_same_ssh_target() {
        let saved = CachedPassword {
            ssh: "user@old-host".into(),
            port: Some(2222),
            value: "test-secret".into(),
        };
        assert_eq!(
            saved.for_target("user@old-host", Some(2222)),
            Some("test-secret")
        );
        assert_eq!(saved.for_target("user@new-host", Some(2222)), None);
        assert_eq!(saved.for_target("user@old-host", Some(22)), None);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_creates_private_latte_continue_subdirs_and_rejects_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!(
            "continue-storage-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let root = home.join(".latte/continue");
        let config_dir = root.join("config");
        let cache_dir = root.join("cache");
        ensure_private_dir(&root, "本地存储目录").unwrap();
        ensure_private_dir(&config_dir, "应用配置目录").unwrap();
        ensure_private_dir(&cache_dir, "应用缓存目录").unwrap();
        for dir in [&root, &config_dir, &cache_dir] {
            assert_eq!(
                std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let symlink_dir = root.join("symlink-config");
        std::os::unix::fs::symlink(&config_dir, &symlink_dir).unwrap();
        assert!(ensure_private_dir(&symlink_dir, "应用配置目录").is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn web_content_recovery_guard_backs_off_caps_crash_loops_and_tracks_main_url() {
        let guard = WebContentRecoveryGuard::default();
        let start = std::time::Instant::now();
        assert_eq!(guard.main_load_epoch(), 0);
        let app_url = tauri::Url::parse("tauri://localhost/").unwrap();
        let blank_url = tauri::Url::parse("about:blank").unwrap();
        guard.note_main_page_load_started(&app_url);
        assert_eq!(guard.main_load_epoch(), 1);
        guard.note_main_page_load_started(&blank_url);
        assert_eq!(guard.main_load_epoch(), 2);
        assert_eq!(guard.fallback_url(Some(blank_url)).as_ref(), Some(&app_url));
        assert_eq!(guard.fallback_url(None).as_ref(), Some(&app_url));

        for (index, expected_ms) in WEB_CONTENT_RECOVERY_BACKOFFS_MS.iter().enumerate() {
            let result =
                guard.record_and_backoff_at(start + std::time::Duration::from_secs(index as u64));
            assert_eq!(
                result,
                Some((index + 1, std::time::Duration::from_millis(*expected_ms)))
            );
        }
        assert_eq!(
            guard.record_and_backoff_at(start + std::time::Duration::from_secs(5)),
            None
        );
        // Once the sliding recovery window elapses, automatic recovery resumes.
        assert_eq!(
            guard.record_and_backoff_at(
                start + WEB_CONTENT_RECOVERY_WINDOW + std::time::Duration::from_secs(10)
            ),
            Some((
                1,
                std::time::Duration::from_millis(WEB_CONTENT_RECOVERY_BACKOFFS_MS[0])
            ))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_vscode_resolution_and_url_encoding_handle_verbatim_and_special_chars() {
        let url =
            windows_vscode_url(std::path::Path::new(r"\\?\C:\Users\test\my#repo\a b%.rs")).unwrap();
        assert_eq!(
            url.as_str(),
            "vscode://file/C:/Users/test/my%23repo/a%20b%25.rs"
        );

        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("Microsoft VS Code");
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = install.join("Code.exe");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(bin.join("code.cmd"), b"").unwrap();

        let from_bin = std::env::join_paths([&bin]).unwrap();
        assert_eq!(
            find_windows_vscode_in(Some(&from_bin), &[]),
            Some(exe.clone())
        );
        assert_eq!(
            find_windows_vscode_in(None, &[root.path().to_path_buf()]),
            Some(exe)
        );
    }

    #[tokio::test]
    async fn host_agent_admission_isolates_locks_across_hosts_while_serializing_same_host() {
        let connections = Connections::default();
        let slow_host = connections.host_agent_admission("sandbox").await;
        let _slow_guard = slow_host.lock().await;

        let same_host = connections.host_agent_admission("sandbox").await;
        assert!(same_host.try_lock().is_err());

        let healthy_host = connections.host_agent_admission("devbox").await;
        assert!(healthy_host.try_lock().is_ok());
    }
}
