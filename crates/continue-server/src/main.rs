// A single host daemon; `connect` is a disposable local/SSH byte bridge.
mod admission;
mod agent_environment;
mod agent_workdir;
mod agents;
mod attachments;
mod cli_tools;
mod files;
mod git_review;
mod host_paths;
mod image_preview;
mod managed_recovery;
mod message_queue;
mod peer_sessions;
mod predictions;
mod providers;
mod questions;
mod redaction;
mod runtime;
mod skill_staging;
mod skill_worker;
mod skills;
mod snapshot_migration;
mod snapshot_storage;
mod sources;
mod store;
mod task_changes;
mod terminal;
mod timeouts;
mod upgrade;
#[cfg(windows)]
mod windows_daemon;
use anyhow::{Context, Result, bail};
use continue_protocol::{AgentInfo, MAX_FRAME, Request, Response, VERSION};
use futures_util::StreamExt;
use latte_work_platform::{
    fs::prepare_state_dir,
    ipc::{self, Endpoint, Stream},
    process::{self, Shutdown},
};
use runtime::{Control, Database, Runs, db};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, sync::oneshot};
use tokio_util::codec::{FramedRead, LinesCodec};

use agents::CommandSkillCache;

type BinaryStamp = (u64, i64, i64, u64);

#[derive(Default)]
struct ProbeCache {
    permissions: HashMap<
        (String, BinaryStamp),
        (
            std::time::Instant,
            Vec<continue_protocol::AgentPermissionMode>,
        ),
    >,
}

#[cfg(unix)]
fn binary_stamp(binary: &str) -> BinaryStamp {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(binary) {
        Ok(meta) => (meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.len()),
        Err(_) => (0, 0, 0, 0),
    }
}

#[cfg(windows)]
fn binary_stamp(binary: &str) -> BinaryStamp {
    use std::os::windows::fs::MetadataExt;
    match std::fs::metadata(binary) {
        Ok(meta) => {
            let (secs, nanos) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| (d.as_secs() as i64, d.subsec_nanos() as i64))
                .unwrap_or((0, 0));
            (meta.creation_time(), secs, nanos, meta.file_size())
        }
        Err(_) => (0, 0, 0, 0),
    }
}

async fn discover_agents_with_env() -> Vec<(String, AgentInfo)> {
    let environment_warning = agent_environment::initialize().await;
    let mut agents = agents::discover().await;
    if let Some(warning) = environment_warning {
        for (_, agent) in &mut agents {
            agent.detail = format!("{} · {warning}", agent.detail);
        }
    }
    agents
}

#[derive(Clone)]
pub(crate) struct Service {
    attachments: Arc<Mutex<attachments::Attachments>>,
    skills: Arc<skills::Skills>,
    skill_worker: skill_worker::Worker,
    lifecycle: Arc<upgrade::Lifecycle>,
    terminals: terminal::SharedTerminals,
    pub(crate) database: Database,
    pub(crate) read_pool: Arc<store::ReadPool>,
    pub(crate) state_hub: Arc<store::StateHub>,
    pub(crate) runs: Runs,
    title_refresh: Arc<Mutex<runtime::TitleRefreshCache>>,
    command_skill_paths: Arc<Mutex<CommandSkillCache>>,
    command_probes: Arc<tokio::sync::Semaphore>,
    admission_probes: Arc<tokio::sync::Semaphore>,
    probe_cache: Arc<Mutex<ProbeCache>>,
    file_admission: Arc<tokio::sync::RwLock<()>>,
    agents: Arc<tokio::sync::OnceCell<Vec<(String, AgentInfo)>>>,
    server_id: String,
    pub(crate) providers: Arc<Mutex<providers::ProviderStore>>,
    pub(crate) peer_hub: peer_sessions::PeerHub,
}
impl Service {
    async fn agents_list(&self) -> &[(String, AgentInfo)] {
        self.agents
            .get_or_init(discover_agents_with_env)
            .await
            .as_slice()
    }
    async fn cached_permission_modes(
        &self,
        agent: &str,
        binary: &str,
        for_admission: bool,
    ) -> Result<Vec<continue_protocol::AgentPermissionMode>> {
        let key = (agent.to_owned(), binary_stamp(binary));
        if let Ok(mut cache) = self.probe_cache.lock() {
            if let Some((saved_at, modes)) = cache.permissions.get(&key)
                && saved_at.elapsed() < Duration::from_secs(60)
            {
                return Ok(modes.clone());
            }
            cache
                .permissions
                .retain(|_, (t, _)| t.elapsed() < Duration::from_secs(60));
        }
        let semaphore = if for_admission {
            &self.admission_probes
        } else {
            &self.command_probes
        };
        let _permit = semaphore.try_acquire().context(if for_admission {
            "权限能力正在加载，请稍后重试"
        } else {
            "权限选项正在加载，请稍后重试"
        })?;
        let modes = agents::permission_modes(agent, binary).await?;
        if let Ok(mut cache) = self.probe_cache.lock()
            && cache.permissions.len() < 128
        {
            cache
                .permissions
                .insert(key, (std::time::Instant::now(), modes.clone()));
        }
        Ok(modes)
    }
    async fn cached_native_models(
        &self,
        agent: &str,
        binary: &str,
        project_path: Option<&str>,
        model: Option<&str>,
        environment: &continue_protocol::AgentEnvironment,
    ) -> Result<Response> {
        let _permit = self
            .command_probes
            .try_acquire()
            .context("模型列表正在加载，请稍后重试")?;
        agents::native_models(agent, binary, project_path, model, environment).await
    }
    async fn resolve_native_model(
        &self,
        agent: &str,
        path: &str,
        config: &mut providers::LaunchConfig,
    ) -> Result<()> {
        if !agents::has_native_models(agent) || config.provider.is_some() {
            return Ok(());
        }
        // OpenCode validates its selection in the same ACP session that will
        // run the prompt, before writing session/prompt. No second launch.
        if agent == "opencode" {
            return Ok(());
        }
        let binary = self.agent_binary(agent).await?;
        let _permit = self
            .admission_probes
            .try_acquire()
            .context("模型能力正在加载，请稍后重试")?;
        if agent == "codex" {
            agents::codex::validate_selection(
                &binary,
                Some(path),
                config.model.as_deref(),
                config.effort,
                &config.environment,
            )
            .await
        } else if agent == "cursor" {
            agents::cursor::validate_selection(
                &binary,
                Some(path),
                config.model.as_deref(),
                config.effort,
                &config.environment,
            )
            .await
        } else {
            config.traex_model = agents::traex::validate_selection(
                &binary,
                Some(path),
                config.model.as_deref(),
                config.effort,
                &config.environment,
            )
            .await?;
            Ok(())
        }
    }
    async fn agent_entry(&self, id: &str) -> Result<(String, AgentInfo)> {
        self.agents_list()
            .await
            .iter()
            .find(|(_, info)| info.id == id)
            .cloned()
            .context("此 Agent 尚未实现")
    }
    async fn agent_binary(&self, id: &str) -> Result<String> {
        let (binary, info) = self.agent_entry(id).await?;
        if !info.available {
            bail!(
                "{} CLI 不可用；请在此 Host 安装并登录后重启 Server",
                info.name
            );
        }
        Ok(binary)
    }
}
fn main() -> std::process::ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "__terminal")
    {
        return match terminal::helper() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("terminal helper: {error:#}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let bridge = std::env::args_os().nth(1).is_some_and(|command| {
        command == "connect" || command == "connect-local" || command == "connect-existing"
    });
    let runtime = if bridge {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    };
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("latte-continue-server: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(entry());
    if bridge {
        // `connect` / `connect-local` / `connect-existing` read via `tokio::io::stdin()`,
        // whose blocking reader thread waits indefinitely until stdin closes. Detach the
        // runtime once `forward` returns and stdout is flushed so disconnects close stdout immediately.
        let _ = std::io::Write::flush(&mut std::io::stdout());
        runtime.shutdown_background();
    } else {
        // The daemon retains normal runtime shutdown after its owned cleanup.
        drop(runtime);
    }
    if let Err(error) = result {
        eprintln!("latte-continue-server: {error:#}");
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}
fn is_cli_shim(path: &Path) -> bool {
    path.file_stem().is_some_and(|stem| {
        if cfg!(windows) {
            stem.eq_ignore_ascii_case("latte-continue")
        } else {
            stem == "latte-continue"
        }
    })
}
async fn entry() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let cli = std::env::args_os()
        .next()
        .map(PathBuf::from)
        .is_some_and(|path| is_cli_shim(&path));
    let explicit = args.first().is_some_and(|arg| arg == "internal-cli");
    if cli || explicit {
        let args = args
            .into_iter()
            .skip(usize::from(explicit && !cli))
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| anyhow::anyhow!("Invalid CLI argument"))
            })
            .collect::<Result<Vec<_>>>()?;
        return cli_tools::run_cli(args).await;
    }
    if args.is_empty() || args[0] == "--help" {
        println!(
            "latte-continue-server 0.1.0\nUsage: latte-continue-server <serve|connect|connect-local|connect-existing> [--state-dir PATH]\nWindows: daemon <install|uninstall|start|stop|status> [--state-dir PATH]. Windows connect-existing can start a registered user task.\nCONTINUE_CLAUDE / CONTINUE_TRAEX / CONTINUE_CODEX: CLI path overrides (default auto-detected claude / traex / codex)."
        );
        return Ok(());
    }
    if args[0] == "daemon" {
        #[cfg(windows)]
        return windows_daemon::run(&args[1..]).await;
        #[cfg(not(windows))]
        bail!(
            "User Task Scheduler management is available on Windows. Use serve or connect on this platform."
        );
    }
    let dir = if args.len() == 3 && args[1] == "--state-dir" {
        PathBuf::from(&args[2])
    } else if args.len() == 1 {
        host_paths::default_state_dir().context("无法确定状态目录")?
    } else {
        bail!("无效参数；使用 --help 查看用法");
    };
    let dir = prepare_dir(&dir)?;
    let endpoint = Endpoint::prepare(&dir)?;
    match args[0].to_str().context("命令名称不是 UTF-8")? {
        "serve" => {
            if let Err(error) = serve(&endpoint).await {
                continue_log::write_bootstrap_error(&dir, &format!("{error:#}"));
                tracing::error!(
                    target: "continue_server::bootstrap",
                    state_dir = %dir.display(),
                    "server daemon terminated with error: {error:#}"
                );
                return Err(error);
            }
            Ok(())
        }
        "connect" => bridge(&endpoint).await,
        "connect-existing" => match existing_remote(&endpoint).await {
            Ok(stream) => forward(stream).await,
            Err(error) => {
                let response = Response::Error {
                    code: "server_unavailable".into(),
                    #[cfg(windows)]
                    message: format!(
                        "无法连接 Server；请在远端用户会话运行 latte-continue-server.exe daemon install，然后运行 latte-continue-server.exe daemon start：{error:#}"
                    ),
                    #[cfg(not(windows))]
                    message: format!(
                        "无法连接 Server；请在远端同一用户会话运行 latte-continue-server serve：{error:#}"
                    ),
                };
                let mut bytes = serde_json::to_vec(&response)?;
                bytes.push(b'\n');
                let mut output = tokio::io::stdout();
                output.write_all(&bytes).await?;
                output.flush().await?;
                Ok(())
            }
        },
        "connect-local" => match upgrade::connect_local(&endpoint).await {
            Ok(stream) => forward(stream).await,
            Err(error) => {
                continue_log::write_bootstrap_error(
                    &dir,
                    &format!("connect-local failed: {error:#}"),
                );
                let response = Response::Error {
                    code: "local_upgrade_required".into(),
                    message: error.to_string(),
                };
                let mut bytes = serde_json::to_vec(&response)?;
                bytes.push(b'\n');
                let mut output = tokio::io::stdout();
                output.write_all(&bytes).await?;
                output.flush().await?;
                Ok(())
            }
        },
        _ => bail!("未知命令"),
    }
}
async fn existing_remote(endpoint: &Endpoint) -> Result<Stream> {
    #[cfg(windows)]
    {
        windows_daemon::connect_remote(endpoint).await
    }
    #[cfg(not(windows))]
    {
        Ok(endpoint.connect(Duration::from_secs(3)).await?)
    }
}
fn prepare_dir(dir: &Path) -> Result<PathBuf> {
    Ok(prepare_state_dir(dir)?)
}
async fn bridge(endpoint: &Endpoint) -> Result<()> {
    forward(connect_server(endpoint).await?).await
}
async fn connect_server(endpoint: &Endpoint) -> Result<Stream> {
    match endpoint.connect(Duration::from_secs(3)).await {
        Ok(stream) => return Ok(stream),
        Err(error) if ipc::daemon_absent(&error) => {}
        Err(error) => return Err(error).context("无法验证或连接 Host Server"),
    }
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        .arg("--state-dir")
        .arg(endpoint.state_dir());
    let mut daemon = process::spawn_daemon(&mut command).context("无法启动 Host Server")?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("无法连接 Server；请运行 latte-work-server serve 查看诊断");
        }
        match endpoint
            .connect(remaining.min(Duration::from_secs(3)))
            .await
        {
            Ok(stream) => return Ok(stream),
            Err(error)
                if ipc::daemon_absent(&error) || error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(error) => return Err(error).context("无法验证或连接 Host Server"),
        }
        // A concurrent bridge may win the singleton lock; wait for its endpoint.
        let _ = daemon.try_wait();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
async fn forward(stream: Stream) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    let result = tokio::select! {
        result = tokio::io::copy(&mut input, &mut writer) => result,
        result = tokio::io::copy(&mut reader, &mut output) => result,
    };
    // Close both IPC halves before the binary bounds its stdio runtime lifetime.
    drop(reader);
    drop(writer);
    drop(input);
    result?;
    let _ = tokio::time::timeout(Duration::from_secs(1), output.flush()).await;
    Ok(())
}
fn orphan_check_interval() -> Duration {
    std::env::var("CONTINUE_ORPHAN_CHECK_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms >= 25)
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(30))
}

struct ActiveConnectionGuard {
    count: Arc<std::sync::atomic::AtomicUsize>,
    done: Arc<tokio::sync::Notify>,
}
impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        if self.count.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            self.done.notify_waiters();
        }
    }
}

struct InFlightResponseGuard(Arc<upgrade::Lifecycle>);
impl InFlightResponseGuard {
    fn enter(lifecycle: &Arc<upgrade::Lifecycle>) -> Self {
        lifecycle
            .in_flight_responses
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(Arc::clone(lifecycle))
    }
}
impl Drop for InFlightResponseGuard {
    fn drop(&mut self) {
        if self
            .0
            .in_flight_responses
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            self.0.response_done.notify_waiters();
        }
    }
}

struct InFlightFrameGuard(Arc<std::sync::atomic::AtomicUsize>);
impl InFlightFrameGuard {
    fn acquire(counter: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter.clone())
    }
}
impl Drop for InFlightFrameGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct PrebufferedFrame {
    line: String,
    received_at: tokio::time::Instant,
    frame_guard: InFlightFrameGuard,
}

async fn serve(endpoint: &Endpoint) -> Result<()> {
    let mut shutdown = Shutdown::new().context("无法注册 Host 退出通知")?;
    // Binding owns the singleton lease and validates transport before recovery/probes.
    let listener = endpoint
        .bind()
        .await
        .context("无法绑定 Host Server 控制通道")?;
    let dir = endpoint.state_dir();
    let mirror_stderr = std::io::IsTerminal::is_terminal(&std::io::stderr())
        || std::env::var("CONTINUE_LOG_STDERR").as_deref() == Ok("1");
    let mut log_cfg = continue_log::LogConfig::new(dir.join("logs"), "server.log");
    log_cfg.mirror_stderr = mirror_stderr;
    let _ = continue_log::init_global(log_cfg, "latte-continue-server");
    let gc_cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(std::time::UNIX_EPOCH);
    let opened_store = store::Store::open_with_options(&dir.join("state.sqlite"), true)?;
    let read_pool = opened_store.open_read_pool(4)?;
    let state_hub = opened_store.state_hub();
    let database = Arc::new(Mutex::new(opened_store));
    let agents = Arc::new(tokio::sync::OnceCell::new());
    let service = Service {
        skills: Arc::new(skills::Skills::new(dir)?),
        skill_worker: skill_worker::Worker::new(),
        attachments: Arc::new(Mutex::new(attachments::Attachments::new(dir)?)),
        lifecycle: Arc::new(upgrade::Lifecycle::new()?),
        terminals: Arc::new(Mutex::new(terminal::Terminals::default())),
        providers: Arc::new(Mutex::new(providers::ProviderStore::open(dir)?)),
        database,
        read_pool,
        state_hub,
        runs: Arc::new(Mutex::new(HashMap::new())),
        title_refresh: Arc::new(Mutex::new(runtime::TitleRefreshCache::default())),
        command_skill_paths: Arc::new(Mutex::new(CommandSkillCache::default())),
        command_probes: Arc::new(tokio::sync::Semaphore::new(2)),
        admission_probes: Arc::new(tokio::sync::Semaphore::new(4)),
        probe_cache: Arc::default(),
        file_admission: Arc::new(tokio::sync::RwLock::new(())),
        agents,
        server_id: uuid::Uuid::new_v4().to_string(),
        peer_hub: peer_sessions::PeerHub::default(),
    };
    let cli_listener = cli_tools::provision_and_bind(dir).await?;
    let canonical_dir = dir.canonicalize()?;
    if db(&service.database, peer_sessions::has_any_watchers).unwrap_or(false) {
        service.peer_hub.activate_watchers();
    }
    let watcher_task = tokio::spawn(cli_tools::run_watcher_loop(service.clone()));
    snapshot_storage::begin_startup_gc_window();
    {
        let agents_warmup = service.agents.clone();
        tokio::spawn(async move {
            let _ = agents_warmup.get_or_init(discover_agents_with_env).await;
        });
        let gc_read_pool = service.read_pool.clone();
        tokio::spawn(async move {
            if let Err(error) = gc_read_pool
                .read(move |store| store.run_deferred_snapshot_gc(gc_cutoff))
                .await
            {
                tracing::warn!(
                    target: "continue_server::store",
                    "deferred snapshot GC skipped: {error:#}"
                );
            }
        });
    }
    let mut clients = tokio::task::JoinSet::new();
    let mut controls = tokio::task::JoinSet::new();
    let (cancel, _) = tokio::sync::watch::channel(());
    let active_connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let active_connections_done = Arc::new(tokio::sync::Notify::new());
    let control_connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let control_connections_done = Arc::new(tokio::sync::Notify::new());
    let in_flight_frames = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tracing::info!(
        target: "continue_server",
        server_id = %service.server_id,
        endpoint = %endpoint.address(),
        "Continue server listening"
    );
    eprintln!(
        "Continue server {} listening at {}",
        service.server_id,
        endpoint.address()
    );
    let check_period = orphan_check_interval();
    let mut orphan_check =
        tokio::time::interval_at(tokio::time::Instant::now() + check_period, check_period);
    orphan_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut upgrade_shutdown = false;
    let accept_result: Result<()> = loop {
        tokio::select! {
            result=listener.accept()=>{
                let stream = match result { Ok(stream) => stream, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => continue, Err(e) => break Err(e.into()) };
                let service=service.clone();
                active_connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                control_connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let guard = ActiveConnectionGuard {
                    count: active_connections.clone(),
                    done: active_connections_done.clone(),
                };
                let control_guard = ActiveConnectionGuard {
                    count: control_connections.clone(),
                    done: control_connections_done.clone(),
                };
                let frames = in_flight_frames.clone();
                let mut cancelled = cancel.subscribe();
                controls.spawn(async move {
                    let _guard = guard;
                    let _control_guard = control_guard;
                    if let Err(e) = connection_until(stream, service, frames, cancelled.changed()).await {
                        tracing::warn!(
                            target: "continue_server::connection",
                            "client connection ended with error: {e:#}"
                        );
                    }
                });
            },
            cli_res=cli_listener.accept()=>{
                let stream = match cli_res { Ok(stream) => stream, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => continue, Err(e) => break Err(e.into()) };
                let dir_clone = canonical_dir.clone();
                let srv_clone = service.clone();
                active_connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let guard = ActiveConnectionGuard {
                    count: active_connections.clone(),
                    done: active_connections_done.clone(),
                };
                clients.spawn(async move {
                    let _guard = guard;
                    let _ = cli_tools::handle_cli_connection(stream, dir_clone, srv_clone).await;
                });
            },
            _=orphan_check.tick()=>{
                if !listener.is_current()
                    && active_connections.load(std::sync::atomic::Ordering::SeqCst) == 0
                    && service.runs.lock().is_ok_and(|runs| {
                        runs.values()
                            .all(|run| run.safe_to_close.load(std::sync::atomic::Ordering::SeqCst))
                    })
                    && service.terminals.lock().is_ok_and(|terminals| terminals.is_empty())
                    && agents::codex_jobs::registry().inventory().is_empty()
                {
                    tracing::info!(
                        target: "continue_server",
                        server_id = %service.server_id,
                        "control socket removed while idle; exiting"
                    );
                    break Ok(());
                }
            },
            _=controls.join_next(), if !controls.is_empty()=>{},
            _=clients.join_next(), if !clients.is_empty()=>{},
            _=shutdown.recv()=>break Ok(()),
            _=service.lifecycle.shutdown.notified()=>{
                upgrade_shutdown = true;
                break Ok(());
            },
        }
    };
    // Fence requests on existing connections as well as new accepts. If an
    // in-flight dispatch will not yield, cancel its connection before fencing.
    if let Ok(mut admission) =
        tokio::time::timeout(Duration::from_secs(2), service.lifecycle.draining.write()).await
    {
        *admission = true;
    } else {
        cancel.send_replace(());
        clients.shutdown().await;
        while controls.join_next().await.is_some() {}
        *service.lifecycle.draining.write().await = true;
    }
    watcher_task.abort();
    let _ = watcher_task.await;
    let drained = drain_service(&service, &active_connections, &active_connections_done).await;
    if upgrade_shutdown {
        // Give already-connected local bridges (`connect-local`) a bounded window
        // to forward concurrent requests in transit and flush structured
        // `server_upgrading` replies before closing sockets and exiting.
        let grace_deadline = tokio::time::Instant::now() + Duration::from_millis(750);
        while tokio::time::Instant::now() < grace_deadline {
            if control_connections.load(std::sync::atomic::Ordering::SeqCst) == 0
                && in_flight_frames.load(std::sync::atomic::Ordering::SeqCst) == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let flush_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while in_flight_frames.load(std::sync::atomic::Ordering::SeqCst) > 0
            && tokio::time::Instant::now() < flush_deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    cancel.send_replace(());
    clients.shutdown().await;
    while controls.join_next().await.is_some() {}
    cli_tools::cleanup_token(dir);
    drained?;
    accept_result
}
async fn drain_service(
    service: &Service,
    active_connections: &Arc<std::sync::atomic::AtomicUsize>,
    active_connections_done: &Arc<tokio::sync::Notify>,
) -> Result<()> {
    let jobs = agents::codex_jobs::registry();
    jobs.begin_drain();
    service.lifecycle.drain_wake.notify_waiters();
    *service.lifecycle.draining.write().await = true;
    service.lifecycle.drain_wake.notify_waiters();
    if let Err(error) = terminal::drain_closing(&service.terminals, Duration::from_secs(2)).await {
        tracing::error!(
            target: "continue_server::drain",
            server_id = %service.server_id,
            "terminal shutdown remains unconfirmed: {error:#}"
        );
    }
    let mut failures = Vec::new();
    let controls: Vec<_> = match service.runs.lock() {
        Ok(runs) => runs.values().map(|run| run.control.clone()).collect(),
        Err(error) => {
            tracing::error!(
                target: "continue_server::drain",
                server_id = %service.server_id,
                "agent shutdown inventory unavailable: {error}"
            );
            failures.push(format!("Agent shutdown inventory unavailable: {error}"));
            Vec::new()
        }
    };
    let mut closing: futures_util::stream::FuturesUnordered<_> = controls
        .into_iter()
        .map(|control| async move {
            tokio::time::timeout(Duration::from_secs(5), async move {
                let (reply, receive) = oneshot::channel();
                control
                    .send(Control::Cancel {
                        reply: Some(reply),
                        only_if_idle: false,
                    })
                    .await?;
                receive.await?.map_err(anyhow::Error::msg)
            })
            .await
            .context("停止时 Agent 关闭结果待确认")?
        })
        .collect();
    while let Some(result) = closing.next().await {
        if let Err(error) = result {
            tracing::error!(
                target: "continue_server::drain",
                server_id = %service.server_id,
                "agent shutdown remains unconfirmed: {error:#}"
            );
            failures.push(format!("Agent shutdown remains unconfirmed: {error}"));
        }
    }
    // An observation deadline cannot destroy a resource owner. Keep the runtime
    // alive until direct children are reaped; forced OS termination is best effort.
    while !jobs.wait_drained(Duration::from_secs(5)).await {
        tracing::warn!(
            target: "continue_server::drain",
            server_id = %service.server_id,
            "Codex auxiliary cleanup remains unconfirmed; continuing drain"
        );
    }
    // Give already-connected clients a brief drain window so racing requests that
    // arrived alongside `PrepareUpgrade` receive an explicit `server_upgrading`
    // response before the daemon closes its sockets and exits.
    if active_connections.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        let notified = active_connections_done.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if active_connections.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            let _ = tokio::time::timeout(Duration::from_millis(150), notified).await;
        }
    }
    if service
        .lifecycle
        .in_flight_responses
        .load(std::sync::atomic::Ordering::SeqCst)
        > 0
    {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while service
            .lifecycle
            .in_flight_responses
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let notified = service.lifecycle.response_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if service
                .lifecycle
                .in_flight_responses
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                break;
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }
    if let Err(error) = terminal::close_all(&service.terminals).await {
        failures.push(format!("Terminal shutdown remains unconfirmed: {error}"));
    }
    if !failures.is_empty() {
        bail!(failures.join("; "));
    }
    Ok(())
}
const MAX_CONNECTION_PROVIDER_CACHE: usize = 32;

#[derive(serde::Deserialize)]
struct MultiplexedRequestEnvelope {
    id: u64,
    request: Box<serde_json::value::RawValue>,
}

#[derive(serde::Serialize)]
struct MultiplexedResponseEnvelope<'a> {
    id: u64,
    response: &'a serde_json::value::RawValue,
}

#[derive(serde::Serialize)]
struct MultiplexedEventEnvelope<'a> {
    event: &'a continue_protocol::ServerEvent,
}

#[derive(Clone)]
struct FocusSub {
    session_id: String,
    last_sent_seq: f64,
    last_session_rev: String,
    last_prediction_key: Option<String>,
    prediction_pending: bool,
    resync_emitted: bool,
}

#[derive(Default)]
struct ConnectionSubscriptions {
    host_subscribed: bool,
    sent_state_seq: u64,
    sent_runtime_seq: u64,
    focus: Option<FocusSub>,
}

type ConnectionSubHandle = (
    Arc<Mutex<ConnectionSubscriptions>>,
    Arc<tokio::sync::Notify>,
);

fn compute_events_revisions(
    session: &continue_protocol::Session,
    composer_prediction: &Option<continue_protocol::ComposerPredictionSnapshot>,
) -> (String, Option<String>, bool) {
    use sha2::{Digest, Sha256};
    let s_rev = serde_json::to_vec(session)
        .map(|b| format!("{:x}", Sha256::digest(b)))
        .unwrap_or_default();
    let (p_key, p_pending) = match composer_prediction {
        Some(p) => {
            let status_str = serde_json::to_value(&p.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            (
                Some(format!(
                    "{status_str}:{}:{}",
                    p.source_request_id.as_deref().unwrap_or(""),
                    p.generation_id.as_deref().unwrap_or("")
                )),
                p.status == continue_protocol::ComposerPredictionStatus::Pending,
            )
        }
        None => (None, false),
    };
    (s_rev, p_key, p_pending)
}

enum PostSendSubAction {
    ActivateHost { state_seq: u64, runtime_seq: u64 },
    SetFocus(Option<FocusSub>),
}

impl PostSendSubAction {
    fn apply(self, sub_handle: &ConnectionSubHandle) {
        let (subs, wake) = sub_handle;
        if let Ok(mut guard) = subs.lock() {
            match self {
                Self::ActivateHost {
                    state_seq,
                    runtime_seq,
                } => {
                    guard.host_subscribed = true;
                    guard.sent_state_seq = guard.sent_state_seq.max(state_seq);
                    guard.sent_runtime_seq = guard.sent_runtime_seq.max(runtime_seq);
                }
                Self::SetFocus(focus) => {
                    guard.focus = focus;
                }
            }
        }
        wake.notify_one();
    }
}

type OutFrame = (Vec<u8>, Option<oneshot::Sender<Result<()>>>);
type OutFrameSender = tokio::sync::mpsc::UnboundedSender<OutFrame>;

async fn send_pushed_event(
    out_tx: &OutFrameSender,
    lifecycle: &upgrade::Lifecycle,
    event: &continue_protocol::ServerEvent,
) -> std::result::Result<bool, ()> {
    let Ok(mut bytes) = serde_json::to_vec(&MultiplexedEventEnvelope { event }) else {
        return Ok(false);
    };
    if bytes.len() > MAX_FRAME {
        return Ok(false);
    }
    bytes.push(b'\n');
    let (ack_tx, mut ack_rx) = oneshot::channel();
    if out_tx.send((bytes, Some(ack_tx))).is_err() {
        return Err(());
    }
    // Wait for `writer_task` (which owns the 15s socket write deadline) instead of
    // imposing a shorter timeout here that would kill healthy push loops during slow
    // SSH/devbox writes, while still exiting immediately when the daemon begins draining.
    loop {
        let drain_notified = lifecycle.drain_wake.notified();
        tokio::pin!(drain_notified);
        drain_notified.as_mut().enable();
        if *lifecycle.draining.read().await {
            return Err(());
        }
        tokio::select! {
            res = &mut ack_rx => {
                return match res {
                    Ok(Ok(())) => Ok(true),
                    Ok(Err(_)) | Err(_) => Err(()),
                };
            }
            _ = drain_notified => {
                if *lifecycle.draining.read().await {
                    return Err(());
                }
            }
        }
    }
}

fn spawn_connection_push_task(
    workers: &mut tokio::task::JoinSet<()>,
    service: Service,
    subs: Arc<Mutex<ConnectionSubscriptions>>,
    sub_wake: Arc<tokio::sync::Notify>,
    out_tx: OutFrameSender,
) -> tokio::task::AbortHandle {
    workers.spawn(async move {
        let mut immediate_focus_poll = false;
        let mut retry_backoff = false;
        loop {
            let state_notified = service.state_hub.notify.notified();
            let sub_notified = sub_wake.notified();
            let drain_notified = service.lifecycle.drain_wake.notified();
            tokio::pin!(state_notified);
            tokio::pin!(sub_notified);
            tokio::pin!(drain_notified);
            state_notified.as_mut().enable();
            sub_notified.as_mut().enable();
            drain_notified.as_mut().enable();

            if retry_backoff {
                retry_backoff = false;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                    _ = drain_notified.as_mut() => {
                        if *service.lifecycle.draining.read().await {
                            return;
                        }
                    }
                }
            }

            let (host_pending, focus_pending_pred, has_sub) = {
                let guard = match subs.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                let host_pending = guard.host_subscribed
                    && service.state_hub.current_watermarks()
                        != (guard.sent_state_seq, guard.sent_runtime_seq);
                let pred = guard
                    .focus
                    .as_ref()
                    .is_some_and(|f| !f.resync_emitted && f.prediction_pending);
                let has_sub = guard.host_subscribed || guard.focus.is_some();
                (host_pending, pred, has_sub)
            };

            if !host_pending && !immediate_focus_poll {
                tokio::select! {
                    _ = state_notified => {
                        if has_sub {
                            // Short coalescing window collapses rapid token/event bursts
                            // into a single pushed batch per frame.
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                    }
                    _ = sub_notified => {}
                    _ = drain_notified => {
                        if *service.lifecycle.draining.read().await {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(650)), if focus_pending_pred => {}
                }
            }
            immediate_focus_poll = false;

            if *service.lifecycle.draining.read().await {
                return;
            }

            // Layer 1 (Host-wide): lightweight state/unread/metadata deltas ONLY.
            // Never pushes message bodies, diffs, or subagent logs for unopened chats.
            let host_cursor = {
                let guard = match subs.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if guard.host_subscribed {
                    Some((guard.sent_state_seq, guard.sent_runtime_seq))
                } else {
                    None
                }
            };
            if let Some((after_seq, after_rt)) = host_cursor
                && service.state_hub.current_watermarks() != (after_seq, after_rt)
            {
                let srv_id = service.server_id.clone();
                match service
                    .read_pool
                    .read(move |d| d.sync_session_states(&srv_id, after_seq, after_rt))
                    .await
                {
                    Ok(mut resp) => {
                        let _ = runtime::project_session_state(&service.runs, &mut resp);
                        if let Response::SessionStates {
                            server_id,
                            state_seq,
                            runtime_seq,
                            reset,
                            patches,
                            upserts,
                        } = resp
                        {
                            let non_empty = reset || !patches.is_empty() || !upserts.is_empty();
                            if non_empty {
                                let ev = continue_protocol::ServerEvent::SessionStates {
                                    server_id,
                                    state_seq,
                                    runtime_seq,
                                    reset,
                                    patches,
                                    upserts,
                                };
                                match send_pushed_event(&out_tx, &service.lifecycle, &ev).await {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        // Oversized frame: instruct client to run watermark resync.
                                        let resync =
                                            continue_protocol::ServerEvent::SessionResyncRequired {
                                                session_id: String::new(),
                                            };
                                        if send_pushed_event(&out_tx, &service.lifecycle, &resync)
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    Err(()) => return,
                                }
                            }
                            let mut advanced = false;
                            if let Ok(mut guard) = subs.lock()
                                && guard.host_subscribed
                            {
                                let prev = (guard.sent_state_seq, guard.sent_runtime_seq);
                                guard.sent_state_seq = guard.sent_state_seq.max(state_seq);
                                guard.sent_runtime_seq = guard.sent_runtime_seq.max(runtime_seq);
                                advanced = (guard.sent_state_seq, guard.sent_runtime_seq) != prev;
                            }
                            if !advanced
                                && service.state_hub.current_watermarks() != (after_seq, after_rt)
                            {
                                retry_backoff = true;
                            }
                        }
                    }
                    Err(_) => {
                        retry_backoff = true;
                    }
                }
            }

            // Layer 2 (Focused conversation ONLY): live events + session/prediction updates.
            let focus_snapshot = {
                let guard = match subs.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.focus.clone()
            };
            if let Some(cur) = focus_snapshot
                && !cur.resync_emitted
            {
                runtime::touch_session(&service.runs, &cur.session_id);
                let sid = cur.session_id.clone();
                let after = cur.last_sent_seq;
                let read_res = service
                    .read_pool
                    .read(move |d| {
                        let mut session = d.session(&sid)?;
                        d.project_session_recovery(&mut session)?;
                        let (events, has_more) = d.events(&sid, after)?;
                        let composer_prediction = d
                            .side_parent(&sid)
                            .ok()
                            .and_then(|parent| predictions::snapshot(&session, parent.is_some()));
                        Ok(Response::Events {
                            session,
                            events,
                            has_more,
                            composer_prediction,
                            session_rev: None,
                            prediction_unchanged: None,
                        })
                    })
                    .await;
                match read_res {
                    Ok(mut resp) => {
                        let _ = runtime::project_session_state(&service.runs, &mut resp);
                        if let Response::Events {
                            session,
                            events,
                            has_more,
                            composer_prediction,
                            ..
                        } = resp
                        {
                            let (s_rev, p_key, p_pending) =
                                compute_events_revisions(&session, &composer_prediction);
                            let changed = !events.is_empty()
                                || s_rev != cur.last_session_rev
                                || p_key != cur.last_prediction_key;
                            if changed {
                                let next_seq =
                                    events.last().map(|e| e.seq).unwrap_or(cur.last_sent_seq);
                                let ev = continue_protocol::ServerEvent::SessionEvents {
                                    session_id: cur.session_id.clone(),
                                    session: Box::new(session),
                                    events,
                                    has_more,
                                    composer_prediction,
                                };
                                match send_pushed_event(&out_tx, &service.lifecycle, &ev).await {
                                    Ok(true) => {
                                        if let Ok(mut guard) = subs.lock()
                                            && let Some(active) = guard.focus.as_mut()
                                            && active.session_id == cur.session_id
                                        {
                                            active.last_sent_seq =
                                                active.last_sent_seq.max(next_seq);
                                            active.last_session_rev = s_rev;
                                            active.last_prediction_key = p_key;
                                            active.prediction_pending = p_pending;
                                        }
                                        if has_more {
                                            immediate_focus_poll = true;
                                        }
                                    }
                                    Ok(false) => {
                                        let resync =
                                            continue_protocol::ServerEvent::SessionResyncRequired {
                                                session_id: cur.session_id.clone(),
                                            };
                                        if send_pushed_event(&out_tx, &service.lifecycle, &resync)
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                        if let Ok(mut guard) = subs.lock()
                                            && let Some(active) = guard.focus.as_mut()
                                            && active.session_id == cur.session_id
                                        {
                                            active.resync_emitted = true;
                                        }
                                    }
                                    Err(()) => return,
                                }
                            } else if let Ok(mut guard) = subs.lock()
                                && let Some(active) = guard.focus.as_mut()
                                && active.session_id == cur.session_id
                            {
                                active.prediction_pending = p_pending;
                            }
                        }
                    }
                    Err(_) => {
                        if let Ok(mut guard) = subs.lock()
                            && guard
                                .focus
                                .as_ref()
                                .is_some_and(|f| f.session_id == cur.session_id)
                        {
                            guard.focus = None;
                        }
                    }
                }
            }
        }
    })
}

fn resolve_connection_provider(
    cache: &Mutex<HashMap<String, continue_protocol::TurnProvider>>,
    slot: &mut Option<continue_protocol::TurnProvider>,
) -> Result<()> {
    use continue_protocol::TurnProvider;
    use sha2::{Digest, Sha256};
    let Some(current) = slot.as_ref() else {
        return Ok(());
    };
    match current {
        TurnProvider::Cli => Ok(()),
        TurnProvider::Cached { digest } => {
            let resolved = cache
                .lock()
                .map_err(|_| anyhow::anyhow!("连接 Provider 缓存锁异常"))?
                .get(digest)
                .cloned()
                .context("连接级 Provider 缓存未命中，请重新连接后重试")?;
            *slot = Some(resolved);
            Ok(())
        }
        TurnProvider::Snapshot(_) | TurnProvider::Configured { .. } => {
            if let Ok(bytes) = serde_json::to_vec(current) {
                let digest = format!("{:x}", Sha256::digest(bytes));
                if let Ok(mut map) = cache.lock()
                    && (map.len() < MAX_CONNECTION_PROVIDER_CACHE || map.contains_key(&digest))
                {
                    map.insert(digest, current.clone());
                }
            }
            Ok(())
        }
    }
}

fn resolve_request_provider_cache(
    cache: &Mutex<HashMap<String, continue_protocol::TurnProvider>>,
    request: &mut Request,
) -> Result<()> {
    match request {
        Request::Send { provider, .. }
        | Request::SendQueued { provider, .. }
        | Request::DeliverPeerSessionMessage { provider, .. }
        | Request::DispatchQueuedMessage { provider, .. }
        | Request::ResumeMessageQueue { provider, .. }
        | Request::OpenAgentSession { provider, .. }
        | Request::AgentCommands { provider, .. }
        | Request::SkillInfo { provider, .. }
        | Request::RenameSession { provider, .. }
        | Request::SubagentHistory { provider, .. } => resolve_connection_provider(cache, provider),
        _ => Ok(()),
    }
}

fn validate_locked_session_provider(
    session: &continue_protocol::Session,
    config: &providers::LaunchConfig,
) -> Result<()> {
    match &session.provider_selection {
        None => Ok(()),
        Some(continue_protocol::ProviderSelection::Cli) => {
            if config.provider.is_some() {
                bail!("当前对话已锁定为沿用 Agent CLI 配置，运行过程中不能切换 Provider");
            }
            Ok(())
        }
        Some(continue_protocol::ProviderSelection::Provider { provider_id }) => {
            match &config.provider {
                Some(p) if &p.metadata.id == provider_id => Ok(()),
                _ => bail!("当前对话已锁定 Provider，运行过程中不能切换其他 Provider"),
            }
        }
    }
}

type HelloAnchorSlot = Mutex<Option<(tokio::time::Instant, std::time::SystemTime)>>;

fn bridge_writer_adapter(
    workers: &mut tokio::task::JoinSet<()>,
    out_tx: OutFrameSender,
) -> (peer_sessions::BridgeWriter, tokio::task::AbortHandle) {
    let (peer_tx, mut peer_rx) =
        tokio::sync::mpsc::channel::<(Vec<u8>, Option<oneshot::Sender<()>>)>(64);
    let task = workers.spawn(async move {
        while let Some((bytes, ack)) = peer_rx.recv().await {
            let (out_ack_tx, out_ack_rx) = oneshot::channel();
            if out_tx.send((bytes, Some(out_ack_tx))).is_err() {
                break;
            }
            if let Some(done) = ack
                && matches!(out_ack_rx.await, Ok(Ok(())))
            {
                let _ = done.send(());
            }
        }
    });
    (peer_tx, task)
}

#[allow(clippy::too_many_arguments)]
async fn execute_decoded_request(
    service: &Service,
    ready: &std::sync::atomic::AtomicBool,
    hello_anchor_slot: &HelloAnchorSlot,
    conn_timeout_policy: &Mutex<continue_protocol::TimeoutPolicy>,
    claims: &Mutex<upgrade::ConnectionClaims>,
    decoded: std::result::Result<Request, serde_json::Error>,
    provider_err: Option<anyhow::Error>,
    admission: Result<Option<admission::Guard>>,
    received_at: tokio::time::Instant,
    caller_liveness: &peer_sessions::CallerLiveness,
    raw_len: usize,
    use_base64: bool,
) -> Result<(Vec<u8>, Option<PostSendSubAction>)> {
    let rpc_started = std::time::Instant::now();
    let (method_name, req_session_id, req_id) = match &decoded {
        Ok(req) => request_telemetry(req),
        Err(_) => ("invalid_json", None, None),
    };
    // Read-only long-poll RPCs must not hold the draining read fence across their
    // sleep window, otherwise PrepareUpgrade / CloseOwnedResources time out waiting
    // to acquire draining.write().
    let holds_admission_fence = !matches!(
        &decoded,
        Ok(Request::SyncSessionStates { .. } | Request::PollSync { .. })
    );
    let (is_draining, draining_guard) = if holds_admission_fence {
        let guard = service.lifecycle.draining.read().await;
        (*guard, Some(guard))
    } else {
        (*service.lifecycle.draining.read().await, None)
    };
    let mut post_action: Option<PostSendSubAction> = None;
    let mut response = if is_draining {
        Response::Error {
            code: "server_upgrading".into(),
            message: "本机后台正在更新，请重新连接；任务不会自动重发".into(),
        }
    } else if let Some(error) = provider_err {
        tracing::error!(
            target: "continue_server::rpc",
            server_id = %service.server_id,
            method = method_name,
            session_id = ?req_session_id,
            request_id = ?req_id,
            "connection provider digest resolution failed: {error:#}"
        );
        Response::Error {
            code: "provider_cache_miss".into(),
            message: error.to_string(),
        }
    } else {
        match decoded {
            Ok(Request::Hello {
                version,
                timeout_profile,
            }) => {
                if version == VERSION {
                    ready.store(true, std::sync::atomic::Ordering::SeqCst);
                    if let Ok(mut anchor) = hello_anchor_slot.lock() {
                        *anchor = Some((tokio::time::Instant::now(), std::time::SystemTime::now()));
                    }
                    let resolved = timeouts::negotiate_connection_policy(timeout_profile);
                    if let Ok(mut guard) = conn_timeout_policy.lock() {
                        *guard = resolved;
                    }
                    let discovered_agents = service.agents_list().await;
                    Response::Hello {
                        version: VERSION,
                        server_id: service.server_id.clone(),
                        agents: discovered_agents
                            .iter()
                            .map(|(_, agent)| agent.clone())
                            .collect(),
                        composer_predictions: true,
                        permission_settings: true,
                        custom_agent_environment: true,
                        history_window: true,
                        skill_management: true,
                        skill_file_import: true,
                        change_preview: true,
                        side_chat_controls: true,
                        claude_side_chat: true,
                        side_chat_inherit_permission: true,
                        peer_sessions: true,
                        incremental_sync: true,
                        binary_base64: true,
                        multiplexed_rpc: true,
                        long_poll: true,
                        event_stream: true,
                        path_syntax: Some(host_paths::PATH_SYNTAX),
                        terminal: terminal::SUPPORTED,
                        undo: task_changes::UNDO_SUPPORTED,
                    }
                } else {
                    tracing::error!(
                        target: "continue_server::rpc",
                        server_id = %service.server_id,
                        client_version = version,
                        server_version = VERSION,
                        "client protocol version mismatch"
                    );
                    Response::Error {
                        code: "version_mismatch".into(),
                        message: format!("Server 协议为 {VERSION}，客户端为 {version}"),
                    }
                }
            }
            Ok(Request::SubscribeHost {
                server_id,
                after_state_seq,
                after_runtime_seq,
            }) if ready.load(std::sync::atomic::Ordering::SeqCst) => {
                let after_rt = after_runtime_seq.unwrap_or(0);
                let effective_after = if server_id == service.server_id {
                    after_state_seq
                } else {
                    0
                };
                let srv_id = service.server_id.clone();
                let result = async {
                    let mut resp = service
                        .read_pool
                        .read(move |d| d.sync_session_states(&srv_id, effective_after, after_rt))
                        .await?;
                    runtime::project_session_state(&service.runs, &mut resp)?;
                    Ok::<Response, anyhow::Error>(resp)
                }
                .await;
                match result {
                    Ok(resp) => {
                        if let Response::SessionStates {
                            state_seq,
                            runtime_seq,
                            ..
                        } = &resp
                        {
                            post_action = Some(PostSendSubAction::ActivateHost {
                                state_seq: *state_seq,
                                runtime_seq: *runtime_seq,
                            });
                        }
                        resp
                    }
                    Err(error) => Response::Error {
                        code: "request_failed".into(),
                        message: error.to_string(),
                    },
                }
            }
            Ok(Request::SetFocusSession {
                session_id,
                after_seq,
            }) if ready.load(std::sync::atomic::Ordering::SeqCst) => {
                if let Some(sid) = session_id.as_deref() {
                    runtime::touch_session(&service.runs, sid);
                }
                post_action = Some(PostSendSubAction::SetFocus(session_id.map(|sid| {
                    FocusSub {
                        session_id: sid,
                        last_sent_seq: after_seq.unwrap_or(0.0),
                        last_session_rev: String::new(),
                        last_prediction_key: None,
                        prediction_pending: false,
                        resync_emitted: false,
                    }
                })));
                Response::Ok
            }
            Ok(request) if ready.load(std::sync::atomic::Ordering::SeqCst) => {
                let hello_anchor = hello_anchor_slot.lock().ok().and_then(|g| *g);
                let active_policy = conn_timeout_policy
                    .lock()
                    .ok()
                    .map(|g| *g)
                    .unwrap_or_else(timeouts::daemon_policy);
                let result = match admission {
                    Ok(admission) => {
                        timeouts::scope(
                            active_policy,
                            dispatch_reserved_at(
                                service,
                                request,
                                claims,
                                admission,
                                DispatchFrameContext {
                                    allow_queue: false,
                                    received_at,
                                    hello_anchor,
                                    send_start_deadline: None,
                                    caller_liveness,
                                },
                            ),
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
                match result {
                    Ok(response) => response,
                    Err(error) => {
                        let code = if error.is::<runtime::SendNotAdmitted>() {
                            "send_not_admitted"
                        } else if error.is::<runtime::AdmissionUnknown>() {
                            "admission_unknown"
                        } else if error.is::<files::NotGitRepository>() {
                            "not_git_repository"
                        } else {
                            "request_failed"
                        };
                        if code != "not_git_repository" {
                            tracing::error!(
                                target: "continue_server::rpc",
                                server_id = %service.server_id,
                                method = method_name,
                                session_id = ?req_session_id,
                                request_id = ?req_id,
                                error_code = code,
                                duration_ms = rpc_started.elapsed().as_millis() as u64,
                                "request failed: {error:#}"
                            );
                        }
                        Response::Error {
                            code: code.into(),
                            message: error.to_string(),
                        }
                    }
                }
            }
            Ok(_) => Response::Error {
                code: "handshake_required".into(),
                message: "请先发送 hello".into(),
            },
            Err(error) => {
                tracing::error!(
                    target: "continue_server::rpc",
                    server_id = %service.server_id,
                    frame_bytes = raw_len,
                    "invalid request JSON frame: {error}"
                );
                Response::Error {
                    code: "invalid_request".into(),
                    message: error.to_string(),
                }
            }
        }
    };
    drop(draining_guard);
    if use_base64 {
        response.encode_binary_base64();
    }
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() > MAX_FRAME {
        tracing::error!(
            target: "continue_server::rpc",
            server_id = %service.server_id,
            method = method_name,
            session_id = ?req_session_id,
            resp_bytes = bytes.len(),
            "serialized response exceeded MAX_FRAME"
        );
        bytes = serde_json::to_vec(&Response::Error {
            code: "response_too_large".into(),
            message: "响应超出限制".into(),
        })?;
    }
    let elapsed_ms = rpc_started.elapsed().as_millis() as u64;
    if elapsed_ms >= 2_000 || bytes.len() >= 512 * 1024 {
        tracing::warn!(
            target: "continue_server::rpc",
            server_id = %service.server_id,
            method = method_name,
            session_id = ?req_session_id,
            duration_ms = elapsed_ms,
            resp_bytes = bytes.len(),
            "slow or large RPC response"
        );
    }
    Ok((bytes, post_action))
}

#[cfg(test)]
async fn connection(stream: Stream, service: Service) -> Result<()> {
    connection_tracked(
        stream,
        service,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    )
    .await
}
#[cfg(test)]
async fn connection_tracked(
    stream: Stream,
    service: Service,
    in_flight_frames: Arc<std::sync::atomic::AtomicUsize>,
) -> Result<()> {
    connection_until(
        stream,
        service,
        in_flight_frames,
        std::future::pending::<()>(),
    )
    .await
}
async fn connection_until(
    stream: Stream,
    service: Service,
    in_flight_frames: Arc<std::sync::atomic::AtomicUsize>,
    cancelled: impl Future,
) -> Result<()> {
    let caller_liveness = peer_sessions::CallerLiveness::from_stream(&stream)?;
    let release = peer_sessions::ReleaseCallerLiveness(caller_liveness.clone());
    let mut workers = tokio::task::JoinSet::new();
    let mut mux_tasks = tokio::task::JoinSet::new();
    let result = tokio::select! {
        result = connection_io(stream, service, in_flight_frames, caller_liveness, &mut workers, &mut mux_tasks) => result,
        _ = cancelled => Ok(()),
    };
    drop(release);
    workers.abort_all();
    mux_tasks.shutdown().await;
    workers.shutdown().await;
    result
}

fn spawn_connection_worker(
    workers: &mut tokio::task::JoinSet<()>,
    future: impl Future<Output = Result<()>> + Send + 'static,
) -> oneshot::Receiver<Result<()>> {
    let (send, recv) = oneshot::channel();
    workers.spawn(async move {
        let _ = send.send(future.await);
    });
    recv
}

async fn connection_io(
    stream: Stream,
    service: Service,
    in_flight_frames: Arc<std::sync::atomic::AtomicUsize>,
    caller_liveness: peer_sessions::CallerLiveness,
    workers: &mut tokio::task::JoinSet<()>,
    mux_tasks: &mut tokio::task::JoinSet<()>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_FRAME));
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hello_anchor: Arc<HelloAnchorSlot> = Arc::new(Mutex::new(None));
    let conn_timeout_policy = Arc::new(Mutex::new(timeouts::host_base_policy()));
    let claims = Arc::new(Mutex::new(upgrade::ConnectionClaims::default()));
    let conn_providers: Arc<Mutex<HashMap<String, continue_protocol::TurnProvider>>> =
        Arc::default();
    let (out_tx, mut out_rx) =
        tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, Option<oneshot::Sender<Result<()>>>)>();
    let (seq_tx, mut seq_rx) = tokio::sync::mpsc::channel::<PrebufferedFrame>(32);
    let writer_server_id = service.server_id.clone();
    let writer_task = spawn_connection_worker(workers, async move {
        while let Some((bytes, ack)) = out_rx.recv().await {
            let outcome = match tokio::time::timeout(Duration::from_secs(15), async {
                writer.write_all(&bytes).await?;
                writer.flush().await
            })
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => {
                    tracing::error!(
                        target: "continue_server::rpc",
                        server_id = %writer_server_id,
                        resp_bytes = bytes.len(),
                        "failed writing response frame to client socket: {err}"
                    );
                    Err(anyhow::Error::from(err))
                }
                Err(timeout_err) => {
                    tracing::error!(
                        target: "continue_server::rpc",
                        server_id = %writer_server_id,
                        resp_bytes = bytes.len(),
                        "timed out after 15s writing response frame to client socket"
                    );
                    Err(anyhow::Error::from(timeout_err))
                }
            };
            let failed = outcome.is_err();
            if let Some(ack_tx) = ack {
                let _ = ack_tx.send(outcome);
            } else {
                outcome?;
            }
            if failed {
                return Ok(());
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    // Dedicated FIFO sequential worker preserves legacy/duplex clients while allowing
    // the socket reader loop to continuously consume reverse `peer::WireReply` frames.
    let seq_service = service.clone();
    let seq_ready = Arc::clone(&ready);
    let seq_anchor = Arc::clone(&hello_anchor);
    let seq_timeout_policy = Arc::clone(&conn_timeout_policy);
    let seq_claims = Arc::clone(&claims);
    let seq_providers = Arc::clone(&conn_providers);
    let seq_out = out_tx.clone();
    let seq_liveness = caller_liveness.clone();
    let seq_dispatch_task = spawn_connection_worker(workers, async move {
        while let Some(PrebufferedFrame {
            line,
            received_at,
            frame_guard,
        }) = seq_rx.recv().await
        {
            let in_flight = InFlightResponseGuard::enter(&seq_service.lifecycle);
            if let Ok(request) = serde_json::from_str::<upgrade::Request>(&line) {
                let response = upgrade::handle_shared(&seq_service, request, &seq_claims).await;
                let trigger_shutdown = matches!(response, upgrade::Response::UpgradeReady);
                let mut bytes = match serde_json::to_vec(&response) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        drop(frame_guard);
                        drop(in_flight);
                        if trigger_shutdown {
                            seq_service.lifecycle.shutdown.notify_one();
                        }
                        return Err(err.into());
                    }
                };
                bytes.push(b'\n');
                let (ack_tx, ack_rx) = oneshot::channel();
                let queued = seq_out.send((bytes, Some(ack_tx))).is_ok();
                if queued {
                    let _ = ack_rx.await;
                }
                drop(frame_guard);
                drop(in_flight);
                if trigger_shutdown {
                    seq_service.lifecycle.shutdown.notify_one();
                }
                if !queued {
                    break;
                }
                continue;
            }
            let mut decoded = serde_json::from_str::<Request>(&line);
            let provider_err = match &mut decoded {
                Ok(req) => resolve_request_provider_cache(&seq_providers, req).err(),
                Err(_) => None,
            };
            let admission = match (&decoded, &provider_err) {
                (Ok(request), None) if seq_ready.load(std::sync::atomic::Ordering::SeqCst) => {
                    reserve_send(&seq_service.database, request)
                }
                _ => Ok(None),
            };
            let (mut bytes, _) = execute_decoded_request(
                &seq_service,
                &seq_ready,
                &seq_anchor,
                &seq_timeout_policy,
                &seq_claims,
                decoded,
                provider_err,
                admission,
                received_at,
                &seq_liveness,
                line.len(),
                false,
            )
            .await?;
            bytes.push(b'\n');
            let (ack_tx, ack_rx) = oneshot::channel();
            let queued = seq_out.send((bytes, Some(ack_tx))).is_ok();
            if queued {
                let _ = ack_rx.await;
            }
            drop(frame_guard);
            drop(in_flight);
            if !queued {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    });

    let subs: Arc<Mutex<ConnectionSubscriptions>> = Arc::default();
    let sub_wake = Arc::new(tokio::sync::Notify::new());
    let sub_handle: ConnectionSubHandle = (Arc::clone(&subs), Arc::clone(&sub_wake));
    let push_task = spawn_connection_push_task(
        workers,
        service.clone(),
        Arc::clone(&subs),
        Arc::clone(&sub_wake),
        out_tx.clone(),
    );

    const MAX_PREBUFFERED_FRAMES: usize = 256;
    const MAX_PREBUFFERED_BYTES: usize = 4 * MAX_FRAME;
    let mut _peer_registration: Option<peer_sessions::BridgeRegistration> = None;
    let mut _peer_adapter_task: Option<tokio::task::AbortHandle> = None;
    let mut read_error: Option<anyhow::Error> = None;
    let mut pending_seq = std::collections::VecDeque::<PrebufferedFrame>::new();
    let mut pending_bytes = 0usize;
    let mut reader_eof = false;
    loop {
        while workers.try_join_next().is_some() {}
        while mux_tasks.try_join_next().is_some() {}
        if reader_eof && pending_seq.is_empty() {
            break;
        }
        let can_read = !reader_eof
            && pending_seq.len() < MAX_PREBUFFERED_FRAMES
            && pending_bytes < MAX_PREBUFFERED_BYTES;
        enum Step<'a> {
            Read(Option<Result<String, tokio_util::codec::LinesCodecError>>),
            Permit(
                Result<
                    tokio::sync::mpsc::Permit<'a, PrebufferedFrame>,
                    tokio::sync::mpsc::error::SendError<()>,
                >,
            ),
        }
        let step = match (can_read, !pending_seq.is_empty()) {
            (true, true) => {
                tokio::select! {
                    biased;
                    res = seq_tx.reserve() => Step::Permit(res),
                    next = lines.next() => Step::Read(next),
                }
            }
            (true, false) => Step::Read(lines.next().await),
            (false, true) => Step::Permit(seq_tx.reserve().await),
            (false, false) => break,
        };
        match step {
            Step::Permit(Ok(permit)) => {
                if let Some(item) = pending_seq.pop_front() {
                    pending_bytes = pending_bytes.saturating_sub(item.line.len());
                    permit.send(item);
                }
            }
            Step::Permit(Err(_)) => break,
            Step::Read(None) => {
                reader_eof = true;
            }
            Step::Read(Some(Err(error))) => {
                read_error = Some(error.into());
                break;
            }
            Step::Read(Some(Ok(line))) => {
                let received_at = tokio::time::Instant::now();
                let frame_guard = InFlightFrameGuard::acquire(&in_flight_frames);

                if let Ok(reply) = serde_json::from_str::<continue_protocol::peer::WireReply>(&line)
                {
                    service.peer_hub.complete_reply(reply);
                    drop(frame_guard);
                    continue;
                }

                if let Ok(mux_env) = serde_json::from_str::<MultiplexedRequestEnvelope>(&line) {
                    let req_id = mux_env.id;
                    let inner_raw = mux_env.request.get();
                    if let Ok(peer_req) =
                        serde_json::from_str::<continue_protocol::peer::Request>(inner_raw)
                    {
                        let reply = match peer_req {
                            continue_protocol::peer::Request::RegisterPeerBridge {
                                host_id,
                                host_name,
                            } => {
                                let (peer_writer, adapter_task) =
                                    bridge_writer_adapter(workers, out_tx.clone());
                                match service.peer_hub.register_bridge(
                                    host_id,
                                    host_name,
                                    peer_writer,
                                ) {
                                    Ok(guard) => {
                                        if let Some(prev) = _peer_adapter_task.replace(adapter_task)
                                        {
                                            prev.abort();
                                        }
                                        _peer_registration = Some(guard);
                                        continue_protocol::peer::Response::PeerBridgeRegistered
                                    }
                                    Err(error) => {
                                        adapter_task.abort();
                                        continue_protocol::peer::Response::Error {
                                            code: "invalid_bridge".into(),
                                            message: error.to_string(),
                                        }
                                    }
                                }
                            }
                        };
                        if let Ok(resp_str) = serde_json::to_string(&reply)
                            && let Ok(raw_val) = serde_json::value::RawValue::from_string(resp_str)
                            && let Ok(mut wrapped) =
                                serde_json::to_vec(&MultiplexedResponseEnvelope {
                                    id: req_id,
                                    response: &raw_val,
                                })
                        {
                            wrapped.push(b'\n');
                            let (ack_tx, ack_rx) = oneshot::channel();
                            let queued = out_tx.send((wrapped, Some(ack_tx))).is_ok();
                            if queued {
                                let _ = ack_rx.await;
                            }
                            drop(frame_guard);
                            if !queued {
                                break;
                            }
                        } else {
                            drop(frame_guard);
                        }
                        continue;
                    }
                    if let Ok(up_request) = serde_json::from_str::<upgrade::Request>(inner_raw) {
                        let svc = service.clone();
                        let claims_ref = Arc::clone(&claims);
                        let tx = out_tx.clone();
                        let in_flight = InFlightResponseGuard::enter(&svc.lifecycle);
                        mux_tasks.spawn(async move {
                            let _in_flight = in_flight;
                            let _frame = frame_guard;
                            let response =
                                upgrade::handle_shared(&svc, up_request, &claims_ref).await;
                            let trigger_shutdown =
                                matches!(response, upgrade::Response::UpgradeReady);
                            if let Ok(resp_str) = serde_json::to_string(&response)
                                && let Ok(raw_val) =
                                    serde_json::value::RawValue::from_string(resp_str)
                                && let Ok(mut wrapped) =
                                    serde_json::to_vec(&MultiplexedResponseEnvelope {
                                        id: req_id,
                                        response: &raw_val,
                                    })
                            {
                                wrapped.push(b'\n');
                                let (ack_tx, ack_rx) = oneshot::channel();
                                if tx.send((wrapped, Some(ack_tx))).is_ok() {
                                    let _ = ack_rx.await;
                                }
                            }
                            if trigger_shutdown {
                                svc.lifecycle.shutdown.notify_one();
                            }
                        });
                        continue;
                    }

                    // Synchronously decode, resolve connection provider digest, and reserve Send
                    // BEFORE spawning or suspending on any lifecycle/file gate.
                    let mut decoded = serde_json::from_str::<Request>(inner_raw);
                    let provider_err = match &mut decoded {
                        Ok(req) => resolve_request_provider_cache(&conn_providers, req).err(),
                        Err(_) => None,
                    };
                    let admission = match (&decoded, &provider_err) {
                        (Ok(request), None) if ready.load(std::sync::atomic::Ordering::SeqCst) => {
                            reserve_send(&service.database, request)
                        }
                        _ => Ok(None),
                    };
                    let raw_len = inner_raw.len();
                    let svc = service.clone();
                    let ready_ref = Arc::clone(&ready);
                    let anchor_ref = Arc::clone(&hello_anchor);
                    let timeout_ref = Arc::clone(&conn_timeout_policy);
                    let claims_ref = Arc::clone(&claims);
                    let liveness_ref = caller_liveness.clone();
                    let sub_ref = sub_handle.clone();
                    let tx = out_tx.clone();
                    let in_flight = InFlightResponseGuard::enter(&svc.lifecycle);
                    mux_tasks.spawn(async move {
                        let _in_flight = in_flight;
                        let _frame = frame_guard;
                        if let Ok((payload_bytes, post_action)) = execute_decoded_request(
                            &svc,
                            &ready_ref,
                            &anchor_ref,
                            &timeout_ref,
                            &claims_ref,
                            decoded,
                            provider_err,
                            admission,
                            received_at,
                            &liveness_ref,
                            raw_len,
                            true,
                        )
                        .await
                            && let Ok(payload_str) = String::from_utf8(payload_bytes)
                            && let Ok(raw_val) =
                                serde_json::value::RawValue::from_string(payload_str)
                        {
                            let mut wrapped =
                                match serde_json::to_vec(&MultiplexedResponseEnvelope {
                                    id: req_id,
                                    response: &raw_val,
                                }) {
                                    Ok(v) if v.len() <= MAX_FRAME => v,
                                    _ => serde_json::to_vec(&serde_json::json!({
                                        "id": req_id,
                                        "response": {
                                            "kind": "error",
                                            "code": "response_too_large",
                                            "message": "响应超出限制"
                                        }
                                    }))
                                    .unwrap_or_default(),
                                };
                            if !wrapped.is_empty() {
                                wrapped.push(b'\n');
                                let (ack_tx, ack_rx) = oneshot::channel();
                                if tx.send((wrapped, Some(ack_tx))).is_ok() {
                                    if let Some(action) = post_action {
                                        // Activate subscriptions strictly AFTER the RPC response is
                                        // enqueued in FIFO `out_tx` so pushed deltas can never overtake
                                        // `SubscribeHost`'s baseline or `SetFocusSession`'s `Ok`.
                                        action.apply(&sub_ref);
                                    }
                                    let _ = ack_rx.await;
                                }
                            }
                        }
                    });
                    continue;
                }

                if let Ok(peer_req) =
                    serde_json::from_str::<continue_protocol::peer::Request>(&line)
                {
                    let reply = match peer_req {
                        continue_protocol::peer::Request::RegisterPeerBridge {
                            host_id,
                            host_name,
                        } => {
                            let (peer_writer, adapter_task) =
                                bridge_writer_adapter(workers, out_tx.clone());
                            match service
                                .peer_hub
                                .register_bridge(host_id, host_name, peer_writer)
                            {
                                Ok(guard) => {
                                    if let Some(prev) = _peer_adapter_task.replace(adapter_task) {
                                        prev.abort();
                                    }
                                    _peer_registration = Some(guard);
                                    continue_protocol::peer::Response::PeerBridgeRegistered
                                }
                                Err(error) => {
                                    adapter_task.abort();
                                    continue_protocol::peer::Response::Error {
                                        code: "invalid_bridge".into(),
                                        message: error.to_string(),
                                    }
                                }
                            }
                        }
                    };
                    let mut bytes = serde_json::to_vec(&reply)?;
                    bytes.push(b'\n');
                    let (ack_tx, ack_rx) = oneshot::channel();
                    let queued = out_tx.send((bytes, Some(ack_tx))).is_ok();
                    if queued {
                        let _ = ack_rx.await;
                    }
                    drop(frame_guard);
                    if !queued {
                        break;
                    }
                    continue;
                }

                pending_bytes = pending_bytes.saturating_add(line.len());
                pending_seq.push_back(PrebufferedFrame {
                    line,
                    received_at,
                    frame_guard,
                });
            }
        }
    }

    drop(seq_tx);
    drop(_peer_registration);
    if let Some(task) = _peer_adapter_task.take() {
        task.abort();
    }
    push_task.abort();
    let seq_res = seq_dispatch_task.await?;
    while mux_tasks.join_next().await.is_some() {}
    drop(out_tx);
    let writer_res = writer_task.await?;
    if let Some(error) = read_error {
        return Err(error);
    }
    seq_res?;
    writer_res
}

fn request_telemetry(request: &Request) -> (&'static str, Option<String>, Option<String>) {
    match request {
        Request::Hello { .. } => ("hello", None, None),
        Request::Projects => ("projects", None, None),
        Request::AddProject { .. } => ("add_project", None, None),
        Request::RenameProject { .. } => ("rename_project", None, None),
        Request::UpdateProject { .. } => ("update_project", None, None),
        Request::RemoveProject { .. } => ("remove_project", None, None),
        Request::BrowseDirectories { .. } => ("browse_directories", None, None),
        Request::Sessions { .. } => ("sessions", None, None),
        Request::PinnedSessions => ("pinned_sessions", None, None),
        Request::RecentSessions { .. } => ("recent_sessions", None, None),
        Request::SyncSessionStates {
            active_session_id, ..
        } => ("sync_session_states", active_session_id.clone(), None),
        Request::SubscribeHost { .. } => ("subscribe_host", None, None),
        Request::SetFocusSession { session_id, .. } => {
            ("set_focus_session", session_id.clone(), None)
        }
        Request::LocalSessionCatalog { .. } => ("local_session_catalog", None, None),
        Request::LocalSessionOverview { session_id, .. } => {
            ("local_session_overview", Some(session_id.clone()), None)
        }
        Request::LocalSessionTurnDetail { session_id, .. } => {
            ("local_session_turn_detail", Some(session_id.clone()), None)
        }
        Request::LocalSessionSearch { session_id, .. } => {
            ("local_session_search", session_id.clone(), None)
        }
        Request::LocalSessionSnapshot { session_id } => {
            ("local_session_snapshot", Some(session_id.clone()), None)
        }
        Request::LocalSessionLiveStatus { session_id } => {
            ("local_session_live_status", Some(session_id.clone()), None)
        }
        Request::StagePeerSessionSnapshots { .. } => ("stage_peer_session_snapshots", None, None),
        Request::DeliverPeerSessionNotice { session_id, .. } => (
            "deliver_peer_session_notice",
            Some(session_id.clone()),
            None,
        ),
        Request::DeliverPeerSessionMessage {
            session_id,
            request_id,
            ..
        } => (
            "deliver_peer_session_message",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::WatchPeerSession { session_id, .. } => {
            ("watch_peer_session", Some(session_id.clone()), None)
        }
        Request::Session { session_id } => ("session", Some(session_id.clone()), None),
        Request::CreateSession { .. } => ("create_session", None, None),
        Request::RenameSession { session_id, .. } => {
            ("rename_session", Some(session_id.clone()), None)
        }
        Request::PinSession { session_id, .. } => ("pin_session", Some(session_id.clone()), None),
        Request::MarkSessionUnread { session_id, .. } => {
            ("mark_session_unread", Some(session_id.clone()), None)
        }
        Request::ArchiveSession { session_id, .. } => {
            ("archive_session", Some(session_id.clone()), None)
        }
        Request::OpenAgentSession { session_id, .. } => {
            ("open_agent_session", Some(session_id.clone()), None)
        }
        Request::CloseAgentSession { session_id, .. } => {
            ("close_agent_session", Some(session_id.clone()), None)
        }
        Request::ConfirmSideWritesEnded {
            session_id,
            request_id,
        } => (
            "confirm_side_writes_ended",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::ConfirmAgentClosed {
            session_id,
            close_id,
        } => (
            "confirm_agent_closed",
            Some(session_id.clone()),
            Some(close_id.clone()),
        ),
        Request::Send {
            session_id,
            request_id,
            ..
        } => ("send", Some(session_id.clone()), Some(request_id.clone())),
        Request::SendQueued {
            session_id,
            request_id,
            ..
        } => (
            "send_queued",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::Poll { session_id, .. } => ("poll", Some(session_id.clone()), None),
        Request::PollSync { session_id, .. } => ("poll_sync", Some(session_id.clone()), None),
        Request::History { session_id, .. } => ("history", Some(session_id.clone()), None),
        Request::EventContent { session_id, .. } => {
            ("event_content", Some(session_id.clone()), None)
        }
        Request::Cancel { session_id } => ("cancel", Some(session_id.clone()), None),
        Request::Approve {
            session_id,
            request_id,
            ..
        } => (
            "approve",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::AnswerQuestion {
            session_id,
            request_id,
            ..
        } => (
            "answer_question",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::UndoTurnChanges {
            session_id,
            request_id,
        } => (
            "undo_turn_changes",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::LastTurnChanges { session_id, .. } => {
            ("last_turn_changes", Some(session_id.clone()), None)
        }
        Request::TurnChangeSummary {
            session_id,
            request_id,
            ..
        } => (
            "turn_change_summary",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::TurnChangeDiff {
            session_id,
            request_id,
            ..
        } => (
            "turn_change_diff",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::ChangeSummary { session_id, .. } => ("change_summary", session_id.clone(), None),
        Request::Changes { .. } => ("changes", None, None),
        Request::ChangeDiff { .. } => ("change_diff", None, None),
        Request::PreviewChange { .. } => ("preview_change", None, None),
        Request::GitRepositories { .. } => ("git_repositories", None, None),
        Request::GitInfo { .. } => ("git_info", None, None),
        Request::GitCommits { .. } => ("git_commits", None, None),
        Request::GitReview { .. } => ("git_review", None, None),
        Request::GitReviewDiff { .. } => ("git_review_diff", None, None),
        Request::CreateTerminal { .. } => ("create_terminal", None, None),
        Request::ReadTerminal { .. } => ("read_terminal", None, None),
        Request::WriteTerminal { .. } => ("write_terminal", None, None),
        Request::ResizeTerminal { .. } => ("resize_terminal", None, None),
        Request::CloseTerminal { .. } => ("close_terminal", None, None),
        Request::Terminals { .. } => ("terminals", None, None),
        Request::TerminalWorkdir { session_id, .. } => {
            ("terminal_workdir", session_id.clone(), None)
        }
        Request::Models { .. } => ("models", None, None),
        Request::ModelsForProvider { .. } => ("models_for_provider", None, None),
        Request::AgentPermissions { .. } => ("agent_permissions", None, None),
        Request::AgentCommands { .. } => ("agent_commands", None, None),
        Request::Subagents { session_id, .. } => ("subagents", Some(session_id.clone()), None),
        Request::SubagentTranscript { session_id, .. } => {
            ("subagent_transcript", Some(session_id.clone()), None)
        }
        Request::SubagentHistory { session_id, .. } => {
            ("subagent_history", Some(session_id.clone()), None)
        }
        Request::MessageQueue { session_id } => ("message_queue", Some(session_id.clone()), None),
        Request::TakeQueuedMessage {
            session_id,
            request_id,
            ..
        } => (
            "take_queued_message",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::DispatchQueuedMessage {
            session_id,
            request_id,
            ..
        } => (
            "dispatch_queued_message",
            Some(session_id.clone()),
            Some(request_id.clone()),
        ),
        Request::ResumeMessageQueue { session_id, .. } => {
            ("resume_message_queue", Some(session_id.clone()), None)
        }
        _ => ("other", None, None),
    }
}
fn reserve_send(database: &Database, request: &Request) -> Result<Option<admission::Guard>> {
    match request {
        Request::Send { request_id, .. }
        | Request::SendQueued { request_id, .. }
        | Request::DeliverPeerSessionMessage { request_id, .. } => {
            admission::Guard::reserve(database, request_id).map(Some)
        }
        _ => Ok(None),
    }
}

pub(crate) async fn deliver_local_peer_message(
    s: &Service,
    session_id: String,
    request_id: String,
    caller: continue_protocol::PeerSessionCaller,
    text: String,
    provider: Option<continue_protocol::TurnProvider>,
    (admission, start_deadline, caller_liveness): (
        Option<admission::Guard>,
        Option<tokio::time::Instant>,
        &peer_sessions::CallerLiveness,
    ),
) -> Result<continue_protocol::SessionSendOutcome> {
    if caller_liveness.is_disconnected()
        || start_deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl)
    {
        drop(admission);
        bail!("目标主机准入等待超时，消息未投递；请稍后重试");
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("发送的消息内容不能为空");
    }
    if trimmed.len() > 64 * 1024 {
        bail!("跨会话消息内容过长（上限 64 KiB）");
    }
    let (self_id, _) = s.peer_hub.self_identity();
    let redactor = peer_sessions::host_redactor(&s.providers);
    let (target_session, is_side_chat) = db(&s.database, |d| {
        let sess = d.session(&session_id)?;
        let hidden: bool = d.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hidden_projects WHERE project_id=?1)",
            [&sess.project_id],
            |row| row.get(0),
        )?;
        if hidden {
            bail!("目标会话所属项目已隐藏或不可访问");
        }
        Ok((sess, d.side_parent(&session_id)?.is_some()))
    })?;
    if target_session.archived {
        bail!("目标对话已归档，无法发送消息");
    }
    if is_side_chat {
        bail!("侧边聊天不支持跨会话消息投递，请发送至主对话");
    }
    if caller.hop >= peer_sessions::MAX_AUTO_HOPS {
        drop(admission);
        return db(&s.database, |d| {
            peer_sessions::with_guarded_sqlite_write(
                d,
                start_deadline,
                caller_liveness,
                "目标主机准入等待超时，消息未投递；请稍后重试",
                |d| {
                    peer_sessions::deliver_local_notice_idempotent(
                        d,
                        &redactor,
                        &self_id,
                        &session_id,
                        &caller,
                        trimmed,
                        (true, Some(&request_id)),
                    )
                },
            )
        });
    }
    let Some(explicit_provider) = provider else {
        drop(admission);
        bail!(
            "桌面端桥接当前未连接，无法验证目标对话的 Provider 与账号配置；拒绝回退默认 CLI 执行"
        );
    };
    let effective_provider = Some(explicit_provider);
    if caller_liveness.is_disconnected()
        || start_deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl)
    {
        drop(admission);
        bail!("目标主机准入等待超时，消息未投递；请稍后重试");
    }
    let next_hop = caller.hop.saturating_add(1);
    db(&s.database, |d| {
        peer_sessions::record_provisional_inbound_grant(d, &session_id, &caller)?;
        peer_sessions::record_inter_session_turn(d, &session_id, &request_id, &caller, next_hop)
    })?;
    let formatted_prompt = peer_sessions::format_inter_session_prompt(&caller, trimmed);
    let guard = match admission {
        Some(g) => g,
        None => admission::Guard::reserve(&s.database, &request_id)?,
    };
    let claims = Mutex::new(upgrade::ConnectionClaims::default());
    let rollback_unadmitted = || {
        let _ = db(&s.database, |d| {
            let _ = d.db.execute(
                "DELETE FROM inter_session_turns WHERE request_id = ?1",
                [&request_id],
            );
            let _ = peer_sessions::rollback_provisional_inbound_grant(d, &session_id, &caller);
            Ok(())
        });
    };
    let resp = match Box::pin(dispatch_reserved_at(
        s,
        Request::SendQueued {
            provider: effective_provider,
            session_id: session_id.clone(),
            request_id: request_id.clone(),
            text: formatted_prompt,
            model: target_session.model.clone(),
            effort: target_session.effort,
            permission_mode: target_session.permission_mode.clone(),
        },
        &claims,
        Some(guard),
        DispatchFrameContext {
            allow_queue: false,
            received_at: tokio::time::Instant::now(),
            hello_anchor: None,
            send_start_deadline: start_deadline,
            caller_liveness,
        },
    ))
    .await
    {
        Ok(resp) => resp,
        Err(error) => {
            if error.is::<runtime::SendNotAdmitted>()
                || admission::confirmed_absent(&s.database, &request_id)
            {
                rollback_unadmitted();
            } else {
                let _ = db(&s.database, |d| {
                    peer_sessions::confirm_provisional_inbound_grant(d, &session_id, &caller)
                });
            }
            return Err(error);
        }
    };
    let (delivery, message) = match resp {
        Response::Accepted { .. } => (
            continue_protocol::PeerDeliveryKind::Started,
            "目标对话空闲，已直接启动新一轮执行".to_owned(),
        ),
        Response::MessageQueued { .. } => (
            continue_protocol::PeerDeliveryKind::Queued,
            "目标对话正在执行中，消息已加入排队列表".to_owned(),
        ),
        Response::Error { message, .. } => {
            if admission::confirmed_absent(&s.database, &request_id) {
                rollback_unadmitted();
            } else {
                let _ = db(&s.database, |d| {
                    peer_sessions::confirm_provisional_inbound_grant(d, &session_id, &caller)
                });
            }
            bail!("{message}")
        }
        _ => {
            if admission::confirmed_absent(&s.database, &request_id) {
                rollback_unadmitted();
            }
            bail!("消息投递响应状态异常")
        }
    };
    let _ = db(&s.database, |d| {
        let _ = peer_sessions::confirm_provisional_inbound_grant(d, &session_id, &caller);
        d.mark_session_unread(&session_id, true)
    });
    Ok(continue_protocol::SessionSendOutcome {
        target_host_id: self_id,
        target_session_id: session_id,
        target_title: peer_sessions::redact_title(&redactor, &target_session.title),
        request_id: Some(request_id),
        delivery,
        hop: next_hop,
        message,
    })
}

pub(crate) async fn deliver_caller_message(
    s: &Service,
    target_host_sel: Option<String>,
    target_session_id: String,
    explicit_request_id: Option<String>,
    caller: continue_protocol::PeerSessionCaller,
    text: String,
    (start_deadline, caller_liveness): (
        Option<tokio::time::Instant>,
        &peer_sessions::CallerLiveness,
    ),
) -> Result<continue_protocol::SessionSendOutcome> {
    let effective_deadline = start_deadline.unwrap_or_else(|| {
        tokio::time::Instant::now() + peer_sessions::PeerHub::MUTATION_START_BUDGET
    });
    if caller_liveness.is_disconnected() || tokio::time::Instant::now() >= effective_deadline {
        bail!("跨会话消息投递准备超时，消息未发送；请稍后重试");
    }
    let (self_id, self_name) = s.peer_hub.self_identity();
    let redactor = peer_sessions::host_redactor(&s.providers);
    let text = peer_sessions::redact_outbound_text(&redactor, &text);
    let mut caller = caller;
    caller.title = peer_sessions::redact_outbound_text(&redactor, &caller.title);
    let request_id = explicit_request_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let target_is_self = target_host_sel.as_deref().is_none_or(|sel| {
        sel.eq_ignore_ascii_case("self")
            || sel == self_id
            || sel.eq_ignore_ascii_case(&self_name)
            || (self_id == "local" && (sel.eq_ignore_ascii_case("local") || sel == "本机"))
    });

    if target_is_self {
        let local_exists = db(&s.database, |d| Ok(d.session(&target_session_id).is_ok()))?;
        if local_exists || target_host_sel.is_some() {
            if s.peer_hub.has_bridge() {
                return match s
                    .peer_hub
                    .query_with_deadline(
                        continue_protocol::peer::Query::DeliverMessage {
                            host_id: self_id,
                            session_id: target_session_id,
                            request_id,
                            caller,
                            text,
                        },
                        Some(effective_deadline),
                    )
                    .await?
                {
                    continue_protocol::peer::QueryResult::Delivered { outcome } => Ok(*outcome),
                    continue_protocol::peer::QueryResult::Error { message, .. } => {
                        bail!("{message}")
                    }
                    _ => bail!("跨会话消息投递响应格式不匹配"),
                };
            }
            return deliver_local_peer_message(
                s,
                target_session_id,
                request_id,
                caller,
                text,
                None,
                (None, Some(effective_deadline), caller_liveness),
            )
            .await;
        }
    }

    let Some(target_host) = target_host_sel else {
        bail!(
            "当前主机未找到对话 `{target_session_id}`；若为跨设备对话，请使用 `<host>/{target_session_id}`"
        );
    };
    if !s.peer_hub.has_bridge() {
        bail!("桌面端 SSH 桥接当前未连接，无法向主机 `{target_host}` 发送实时消息");
    }
    match s
        .peer_hub
        .query_with_deadline(
            continue_protocol::peer::Query::DeliverMessage {
                host_id: target_host,
                session_id: target_session_id,
                request_id,
                caller,
                text,
            },
            Some(effective_deadline),
        )
        .await?
    {
        continue_protocol::peer::QueryResult::Delivered { outcome } => Ok(*outcome),
        continue_protocol::peer::QueryResult::Error { message, .. } => bail!("{message}"),
        _ => bail!("跨设备消息投递响应格式不匹配"),
    }
}
fn compute_peer_mutation_deadline(
    received_at: tokio::time::Instant,
    hello_anchor: Option<(tokio::time::Instant, std::time::SystemTime)>,
    start_budget_ms: Option<u64>,
    sent_offset_ms: Option<u64>,
) -> Option<tokio::time::Instant> {
    let budget = start_budget_ms.map_or(peer_sessions::PeerHub::MUTATION_START_BUDGET, |ms| {
        Duration::from_millis(ms).min(peer_sessions::PeerHub::MUTATION_START_BUDGET)
    });
    let in_transit = match (hello_anchor, sent_offset_ms) {
        (Some((hi, hw)), Some(off)) => {
            peer_sessions::elapsed_since_anchor(hi, hw).saturating_sub(Duration::from_millis(off))
        }
        _ => Duration::ZERO,
    };
    let remaining = budget.checked_sub(in_transit).filter(|d| !d.is_zero())?;
    Some(received_at + remaining)
}

#[derive(Clone, Copy)]
struct DispatchFrameContext<'a> {
    allow_queue: bool,
    received_at: tokio::time::Instant,
    hello_anchor: Option<(tokio::time::Instant, std::time::SystemTime)>,
    send_start_deadline: Option<tokio::time::Instant>,
    caller_liveness: &'a peer_sessions::CallerLiveness,
}

#[cfg(test)]
async fn dispatch(
    s: &Service,
    request: Request,
    claims: &mut upgrade::ConnectionClaims,
) -> Result<Response> {
    let admission = reserve_send(&s.database, &request)?;
    let liveness = peer_sessions::CallerLiveness::none();
    let taken = std::mem::take(claims);
    let shared = Mutex::new(taken);
    let res = dispatch_reserved_at(
        s,
        request,
        &shared,
        admission,
        DispatchFrameContext {
            allow_queue: false,
            received_at: tokio::time::Instant::now(),
            hello_anchor: None,
            send_start_deadline: None,
            caller_liveness: &liveness,
        },
    )
    .await;
    if let Ok(inner) = shared.into_inner() {
        *claims = inner;
    }
    res
}
async fn dispatch_reserved_at(
    s: &Service,
    request: Request,
    claims: &Mutex<upgrade::ConnectionClaims>,
    admission: Option<admission::Guard>,
    mut ctx: DispatchFrameContext<'_>,
) -> Result<Response> {
    let DispatchFrameContext {
        received_at,
        hello_anchor,
        send_start_deadline,
        caller_liveness,
        ..
    } = ctx;
    if let Request::DeliverPeerSessionMessage {
        session_id,
        request_id,
        caller,
        text,
        provider,
        start_budget_ms,
        sent_offset_ms,
    } = request
    {
        let deadline = match send_start_deadline {
            Some(dl) => Some(dl),
            None => match compute_peer_mutation_deadline(
                received_at,
                hello_anchor,
                start_budget_ms,
                sent_offset_ms,
            ) {
                Some(dl) => Some(dl),
                None => {
                    drop(admission);
                    bail!("目标主机准入等待超时，消息未投递；请稍后重试");
                }
            },
        };
        let outcome = deliver_local_peer_message(
            s,
            session_id,
            request_id,
            caller,
            text,
            provider,
            (admission, deadline, caller_liveness),
        )
        .await?;
        return Ok(Response::PeerSessionDelivered {
            outcome: Box::new(outcome),
        });
    }
    ctx.allow_queue = matches!(&request, Request::SendQueued { .. });
    let request = match request {
        Request::SendQueued {
            provider,
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
        } => Request::Send {
            provider,
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
        },
        other => other,
    };
    // Capture before waiting on admission or the actor. Cleanup must never erase
    // a later ClaimResources/AdoptResources, including one from the same App.
    let closing_resource = match &request {
        Request::CloseAgentSession { session_id, .. }
        | Request::ConfirmSideWritesEnded { session_id, .. }
        | Request::ConfirmAgentClosed { session_id, .. }
        | Request::ArchiveSession {
            session_id,
            archived: true,
        } => Some(upgrade::Resource::AgentSession(session_id.clone())),
        Request::CloseTerminal { terminal_id } => {
            Some(upgrade::Resource::Terminal(terminal_id.clone()))
        }
        _ => None,
    };
    let closing_claim = closing_resource
        .as_ref()
        .map(|resource| s.lifecycle.claim_version(resource))
        .transpose()?
        .flatten();
    // Undo, archive, and write confirmation hold exclusive admission through their durable result.
    // Archive must not race a new open/send between closing and saving metadata.
    // Ordinary turns retain concurrent admission; no request is replayed.
    let exclusive = matches!(
        &request,
        Request::UndoTurnChanges { .. }
            | Request::ConfirmSideWritesEnded { .. }
            | Request::ConfirmAgentClosed { .. }
            | Request::CloseTerminal { .. }
            | Request::ArchiveSession { archived: true, .. }
            | Request::RenameSession { .. }
            | Request::UpdateProject { .. }
    );
    let _exclusive_guard = if exclusive {
        Some(s.file_admission.clone().write_owned().await)
    } else {
        None
    };
    let _write_guard = if matches!(
        &request,
        Request::Send { .. }
            | Request::OpenAgentSession { .. }
            | Request::CloseAgentSession { .. }
            | Request::CreateTerminal { .. }
            | Request::WriteTerminal { .. }
            | Request::Approve { .. }
            | Request::AnswerQuestion { .. }
            | Request::TakeQueuedMessage { .. }
            | Request::ReorderMessageQueue { .. }
            | Request::EditQueuedMessage { .. }
            | Request::CancelQueuedMessage { .. }
            | Request::ClearMessageQueue { .. }
            | Request::ResumeMessageQueue { .. }
            | Request::DispatchQueuedMessage { .. }
    ) {
        Some(s.file_admission.read().await)
    } else {
        None
    };
    let closed_resource = match &request {
        Request::CloseAgentSession { session_id, .. }
        | Request::ConfirmAgentClosed { session_id, .. }
        | Request::ArchiveSession {
            session_id,
            archived: true,
        } => Some(upgrade::Resource::AgentSession(session_id.clone())),
        Request::CloseTerminal { terminal_id } => {
            Some(upgrade::Resource::Terminal(terminal_id.clone()))
        }
        _ => None,
    };
    let admitted_resource = match &request {
        Request::OpenAgentSession { session_id, .. }
        | Request::Send { session_id, .. }
        | Request::DispatchQueuedMessage { session_id, .. }
        | Request::ResumeMessageQueue { session_id, .. } => {
            Some(upgrade::Resource::AgentSession(session_id.clone()))
        }
        Request::CreateTerminal { terminal_id, .. } => {
            Some(upgrade::Resource::Terminal(terminal_id.clone()))
        }
        _ => None,
    };
    let admitted_claim = admitted_resource
        .as_ref()
        .map(|resource| {
            let guard = claims
                .lock()
                .map_err(|_| anyhow::anyhow!("连接归属锁异常"))?;
            s.lifecycle.admit_claim(resource, &guard)
        })
        .transpose()?
        .flatten();
    let result = dispatch_admitted(
        s,
        request,
        claims,
        ctx,
        admission,
        (closed_resource, closing_claim),
        _exclusive_guard,
    )
    .await;
    if let Some(resource) = admitted_resource {
        s.lifecycle.finish_admission(&resource, admitted_claim)?;
    }
    result
}

async fn dispatch_admitted(
    s: &Service,
    request: Request,
    claims: &Mutex<upgrade::ConnectionClaims>,
    ctx: DispatchFrameContext<'_>,
    admission: Option<admission::Guard>,
    close_tracking: (Option<upgrade::Resource>, Option<uuid::Uuid>),
    _exclusive_guard: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
) -> Result<Response> {
    let (mut closed_resource, closing_claim) = close_tracking;
    let DispatchFrameContext {
        allow_queue,
        received_at,
        hello_anchor,
        send_start_deadline,
        caller_liveness,
    } = ctx;
    let mut response = match request {
        Request::Hello { .. } => unreachable!(),
        Request::ComposerPrediction { session_id } => {
            let (session, is_side) = s
                .read_pool
                .read(move |store| {
                    Ok((
                        store.session(&session_id)?,
                        store.side_parent(&session_id)?.is_some(),
                    ))
                })
                .await?;
            predictions::query(&session, is_side)?
        }
        Request::Providers => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .list(),
        Request::AgentPermissions { agent } => {
            let binary = s.agent_binary(&agent).await?;
            Response::AgentPermissions {
                modes: s.cached_permission_modes(&agent, &binary, false).await?,
            }
        }
        Request::AgentCommands {
            agent,
            project_id,
            provider_selection,
            provider,
        } => {
            let binary = s.agent_binary(&agent).await?;
            let project = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let _permit = s
                .command_probes
                .try_acquire()
                .context("命令列表正在加载，请稍后重试")?;
            let config = {
                let store = s
                    .providers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?;
                let effective_provider = match (provider, provider_selection) {
                    (Some(explicit), _) => Some(explicit),
                    (None, None) => None,
                    (None, Some(continue_protocol::ProviderSelection::Cli)) => {
                        Some(continue_protocol::TurnProvider::Cli)
                    }
                    (
                        None,
                        Some(continue_protocol::ProviderSelection::Provider { provider_id }),
                    ) => {
                        let snapshot = store.snapshot(&agent, &provider_id).with_context(|| {
                            format!("当前 Server 未配置 Provider「{provider_id}」")
                        })?;
                        Some(continue_protocol::TurnProvider::Snapshot(Box::new(
                            snapshot,
                        )))
                    }
                };
                store.turn_config(&agent, None, effective_provider)?
            };
            let (commands, skill_paths) =
                runtime::commands(&binary, &agent, &project.path, &config).await?;
            if let Some(paths) = skill_paths {
                agents::cache_command_skill_paths(
                    &s.command_skill_paths,
                    &agent,
                    &project.path,
                    &config.environment,
                    paths,
                )
                .await;
            }
            Response::AgentCommands { commands }
        }
        Request::Models {
            agent,
            model,
            project_id,
            provider_selection,
        } => {
            let project = match project_id {
                Some(id) => Some(s.read_pool.read(move |d| d.project(&id)).await?),
                None => None,
            };
            let mut response = s
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                .models_for_selection(&agent, model.as_deref(), provider_selection.as_ref())?;
            if agents::has_native_models(&agent)
                && matches!(&response, Response::Models { provider: None, .. })
            {
                let binary = s.agent_binary(&agent).await?;
                response = s
                    .cached_native_models(
                        &agent,
                        &binary,
                        project.as_ref().map(|p| p.path.as_str()),
                        model.as_deref(),
                        &Default::default(),
                    )
                    .await?;
            }
            if !agents::has_native_models(&agent)
                && let Response::Models {
                    provider: None,
                    model_labels,
                    ..
                } = &mut response
            {
                *model_labels = agents::model_labels(
                    &agent,
                    project.as_ref().map(|p| std::path::Path::new(&p.path)),
                    &Default::default(),
                );
            }
            response
        }
        Request::SaveProvider { provider } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .save(provider)?,
        Request::DeleteProvider { id } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .delete(&id)?,
        Request::BindAgentProvider {
            agent,
            provider_id,
            target,
        } => {
            if let Some(target) = target {
                let snapshot = provider_id
                    .as_deref()
                    .map(|id| {
                        s.providers
                            .lock()
                            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                            .snapshot(&agent, id)
                    })
                    .transpose()?;
                let mut client =
                    continue_client::Client::ssh(&target.ssh, &target.server_path).await?;
                let response = client
                    .request(Request::SyncAgentProvider { agent, snapshot })
                    .await?;
                match response {
                    Response::Providers { .. } => response,
                    Response::Error { message, .. } => bail!("远程同步失败：{message}"),
                    _ => bail!("远程 Provider 响应格式不匹配"),
                }
            } else {
                s.providers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                    .bind(&agent, provider_id)?
            }
        }
        Request::ProvidersForHost { host_id } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .list_for_host(&host_id)?,
        Request::BindHostAgentProvider {
            host_id,
            agent,
            provider_id,
        } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .bind_host(&host_id, &agent, provider_id)?,
        Request::ForgetHostProviders { host_id } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .forget_host(&host_id)?,
        Request::ExportHostAgentProvider { host_id, agent } => {
            let store = s
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?;
            Response::ProviderSnapshot {
                snapshot: store.snapshot_for_host(&host_id, &agent)?,
                configured: store.host_configured(&host_id),
            }
        }
        Request::ModelsForProvider {
            agent,
            model,
            project_id,
            provider,
            environment,
        } => {
            continue_config::validate_agent_environment_for(
                &environment,
                crate::host_paths::PATH_SYNTAX,
            )?;
            let project = match project_id {
                Some(id) => Some(s.read_pool.read(move |d| d.project(&id)).await?),
                None => None,
            };
            let mut response =
                providers::ProviderStore::models_for_provider(&agent, model.as_deref(), provider)?;
            if agents::has_native_models(&agent)
                && matches!(&response, Response::Models { provider: None, .. })
            {
                let binary = s.agent_binary(&agent).await?;
                response = s
                    .cached_native_models(
                        &agent,
                        &binary,
                        project.as_ref().map(|p| p.path.as_str()),
                        model.as_deref(),
                        &environment,
                    )
                    .await?;
            }
            if !agents::has_native_models(&agent)
                && let Response::Models {
                    provider: None,
                    model_labels,
                    ..
                } = &mut response
            {
                *model_labels = agents::model_labels(
                    &agent,
                    project.as_ref().map(|p| std::path::Path::new(&p.path)),
                    &environment,
                );
            }
            response
        }
        Request::Session { session_id } => Response::Session {
            session: s.read_pool.read(move |d| d.session(&session_id)).await?,
        },
        Request::SyncAgentProvider { agent, snapshot } => s
            .providers
            .lock()
            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
            .sync(&agent, snapshot)?,
        Request::WriteTerminal {
            terminal_id,
            data,
            only_if_idle,
        } => {
            terminal::write(
                &s.terminals,
                &terminal_id,
                data,
                only_if_idle.unwrap_or(false),
            )
            .await?
        }
        Request::CreateTerminal {
            project_id,
            terminal_id,
            cols,
            rows,
            session_id,
            repo_path,
            cwd,
        } => {
            let project = db(&s.database, |d| d.project(&project_id))?;
            let preferred_cwd =
                if let Some(explicit) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if explicit.len() > 4096 || explicit.contains('\0') {
                        bail!("终端目录路径无效");
                    }
                    let raw = Path::new(explicit);
                    if !raw.is_absolute() {
                        bail!("终端目录必须为绝对路径");
                    }
                    let canonical = tokio::fs::canonicalize(raw)
                        .await
                        .with_context(|| format!("终端目标目录不存在：{explicit}"))?;
                    let meta = tokio::fs::metadata(&canonical)
                        .await
                        .with_context(|| format!("无法读取终端目标目录：{explicit}"))?;
                    if !meta.is_dir() {
                        bail!("终端目标路径不是目录：{explicit}");
                    }
                    Some(canonical)
                } else {
                    agent_workdir::resolve_terminal_cwd(
                        s,
                        &project,
                        session_id.as_deref(),
                        repo_path.as_deref(),
                    )
                    .await
                };
            terminal::create(
                &s.terminals,
                project_id,
                Path::new(&project.path),
                preferred_cwd.as_deref(),
                terminal_id,
                cols,
                rows,
            )
            .await?
        }
        Request::TerminalWorkdir {
            project_id,
            session_id,
            repo_path,
        } => {
            let project = db(&s.database, |d| d.project(&project_id))?;
            let project_cwd = terminal::display_path(
                &tokio::fs::canonicalize(&project.path)
                    .await
                    .unwrap_or_else(|_| PathBuf::from(&project.path)),
            );
            let agent_cwd = agent_workdir::resolve_terminal_cwd(
                s,
                &project,
                session_id.as_deref(),
                repo_path.as_deref(),
            )
            .await
            .map(|p| terminal::display_path(&p))
            .filter(|resolved| resolved != &project_cwd);
            Response::TerminalWorkdir {
                project_cwd,
                agent_cwd,
            }
        }
        Request::Terminals { project_id } => {
            db(&s.database, |d| d.project(&project_id))?;
            terminal::list(&s.terminals, &project_id).await?
        }
        Request::ReadTerminal { terminal_id, after } => s
            .terminals
            .lock()
            .map_err(|_| anyhow::anyhow!("终端锁异常"))?
            .read(&terminal_id, after)?,
        Request::ResizeTerminal {
            terminal_id,
            cols,
            rows,
        } => terminal::resize(&s.terminals, &terminal_id, cols, rows).await?,
        Request::CloseTerminal { terminal_id } => {
            terminal::close(&s.terminals, &terminal_id).await?
        }
        Request::Projects => Response::Projects {
            projects: s.read_pool.read(|d| d.projects()).await?,
        },
        Request::AddProject { path, name } => Response::Project {
            project: runtime::db_async(&s.database, move |d| {
                d.add_named_project(Path::new(&path), name.as_deref())
            })
            .await?,
        },
        Request::RenameProject { project_id, name } => Response::Project {
            project: runtime::db_async(&s.database, move |d| d.rename_project(&project_id, &name))
                .await?,
        },
        Request::UpdateProject {
            project_id,
            name,
            path,
        } => {
            let prepared = db(&s.database, |d| {
                d.prepare_project_update(&project_id, &name, Path::new(&path))
            })?;
            let mut closed_session_ids = Vec::new();
            let mut closed_terminal_ids = Vec::new();
            if prepared.path_changed {
                {
                    let terminals = s
                        .terminals
                        .lock()
                        .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
                    if terminals.has_open_for_project(&project_id)
                        || prepared
                            .reclaim_hidden_project_id
                            .as_deref()
                            .is_some_and(|id| terminals.has_open_for_project(id))
                    {
                        bail!("项目中还有运行中的终端，请关闭后再修改目录");
                    }
                }
                let open_ids: std::collections::HashSet<String> = {
                    let runs = s
                        .runs
                        .lock()
                        .map_err(|_| anyhow::anyhow!("执行状态锁异常"))?;
                    let mut ids = std::collections::HashSet::new();
                    for id in &prepared.session_ids {
                        if let Some(run) = runs.get(id).filter(|run| !run.control.is_closed()) {
                            if !run.safe_to_close.load(std::sync::atomic::Ordering::SeqCst) {
                                bail!("项目中还有忙碌的 Agent 会话，请等待空闲或关闭后再修改目录");
                            }
                            ids.insert(id.clone());
                        }
                    }
                    ids
                };
                let mut targets = Vec::new();
                for id in &prepared.session_ids {
                    let resource = upgrade::Resource::AgentSession(id.clone());
                    let version = s.lifecycle.claim_version(&resource)?;
                    let has_codex_job = !agents::codex_jobs::registry()
                        .scope_confirmed(&agents::codex_jobs::JobScope::session(id));
                    if open_ids.contains(id) || version.is_some() || has_codex_job {
                        targets.push((id.clone(), resource, version));
                    }
                }
                for (id, resource, version) in targets {
                    runtime::close(&s.database, &s.runs, &id, true).await?;
                    {
                        let mut guard = claims
                            .lock()
                            .map_err(|_| anyhow::anyhow!("连接归属锁异常"))?;
                        s.lifecycle.forget_claim(&resource, version, &mut guard)?;
                    }
                    closed_session_ids.push(id);
                }
                let exited_terminals = {
                    let mut terminals = s
                        .terminals
                        .lock()
                        .map_err(|_| anyhow::anyhow!("终端锁异常"))?;
                    if terminals.has_open_for_project(&project_id)
                        || prepared
                            .reclaim_hidden_project_id
                            .as_deref()
                            .is_some_and(|id| terminals.has_open_for_project(id))
                    {
                        bail!("项目中还有运行中的终端，请关闭后再修改目录");
                    }
                    let mut purged = terminals.purge_exited_for_project(&project_id);
                    if let Some(reclaim_id) = prepared.reclaim_hidden_project_id.as_deref() {
                        purged.extend(terminals.purge_exited_for_project(reclaim_id));
                    }
                    purged
                };
                for terminal_id in exited_terminals {
                    let resource = upgrade::Resource::Terminal(terminal_id.clone());
                    let version = s.lifecycle.claim_version(&resource)?;
                    {
                        let mut guard = claims
                            .lock()
                            .map_err(|_| anyhow::anyhow!("连接归属锁异常"))?;
                        s.lifecycle.forget_claim(&resource, version, &mut guard)?;
                    }
                    closed_terminal_ids.push(terminal_id);
                }
                let project = db(&s.database, |d| d.commit_project_update(&prepared))?;
                Response::ProjectUpdated {
                    project,
                    closed_session_ids,
                    closed_terminal_ids,
                }
            } else {
                let project = db(&s.database, |d| d.commit_project_update(&prepared))?;
                Response::ProjectUpdated {
                    project,
                    closed_session_ids,
                    closed_terminal_ids,
                }
            }
        }
        Request::RemoveProject { project_id } => {
            db(&s.database, |d| d.remove_project(&project_id))?;
            Response::Projects {
                projects: db(&s.database, |d| d.projects())?,
            }
        }
        Request::BrowseDirectories { path } => {
            tokio::task::spawn_blocking(move || files::browse_directories(path.as_deref()))
                .await??
        }
        Request::Sessions { project_id } => Response::Sessions {
            sessions: s.read_pool.read(move |d| d.sessions(&project_id)).await?,
        },
        Request::PinnedSessions => Response::Sessions {
            sessions: s.read_pool.read(|d| d.pinned_sessions()).await?,
        },
        Request::RecentSessions { before } => {
            let (sessions, next) = s
                .read_pool
                .read(move |d| d.recent_sessions(before.as_ref()))
                .await?;
            Response::RecentSessions { sessions, next }
        }
        Request::LocalSessionCatalog {
            query,
            limit,
            include_archived,
            session_ids,
        } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let (sessions, warnings) = db(&s.database, |d| {
                peer_sessions::local_catalog(
                    d,
                    &redactor,
                    (&host_id, &host_name),
                    query.as_deref(),
                    limit,
                    include_archived,
                    session_ids.as_deref(),
                )
            })?;
            Response::SessionCatalog { sessions, warnings }
        }
        Request::LocalSessionOverview {
            session_id,
            turn_offset,
            turn_limit,
        } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let overview = db(&s.database, |d| {
                peer_sessions::local_overview(
                    d,
                    &redactor,
                    &host_id,
                    &host_name,
                    &session_id,
                    turn_offset,
                    turn_limit,
                )
            })?;
            Response::SessionOverview {
                overview: Box::new(overview),
            }
        }
        Request::LocalSessionTurnDetail {
            session_id,
            turn_index,
        } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let turn = db(&s.database, |d| {
                peer_sessions::local_turn_detail(
                    d,
                    &redactor,
                    &host_id,
                    &host_name,
                    &session_id,
                    turn_index,
                )
            })?;
            Response::SessionTurnDetail {
                turn: Box::new(turn),
            }
        }
        Request::LocalSessionSearch {
            query,
            session_id,
            session_ids,
            limit,
        } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let (hits, warnings) = db(&s.database, |d| {
                peer_sessions::local_search(
                    d,
                    &redactor,
                    (&host_id, &host_name),
                    &query,
                    session_id.as_deref(),
                    session_ids.as_deref(),
                    limit,
                )
            })?;
            Response::SessionSearch { hits, warnings }
        }
        Request::LocalSessionSnapshot { session_id } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let snapshot = db(&s.database, |d| {
                peer_sessions::local_snapshot(d, &redactor, &host_id, &host_name, &session_id)
            })?;
            Response::SessionSnapshot {
                snapshot: Box::new(snapshot),
            }
        }
        Request::StagePeerSessionSnapshots { snapshots } => {
            let redactor = peer_sessions::host_redactor(&s.providers);
            db(&s.database, |d| {
                peer_sessions::stage_snapshots(d, &redactor, &snapshots)
            })?;
            Response::Ok
        }
        Request::LocalSessionLiveStatus { session_id } => {
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let status = db(&s.database, |d| {
                peer_sessions::local_live_status(
                    d,
                    &s.runs,
                    &redactor,
                    &host_id,
                    &host_name,
                    &session_id,
                )
            })?;
            Response::SessionLiveStatus {
                status: Box::new(status),
            }
        }
        Request::DeliverPeerSessionNotice {
            session_id,
            caller,
            text,
            notice_id,
            start_budget_ms,
            sent_offset_ms,
        } => {
            let Some(dl) = compute_peer_mutation_deadline(
                received_at,
                hello_anchor,
                start_budget_ms,
                sent_offset_ms,
            ) else {
                bail!("目标主机准入等待超时，通知未投递；请稍后重试");
            };
            if caller_liveness.is_disconnected() || tokio::time::Instant::now() >= dl {
                bail!("目标主机准入等待超时，通知未投递；请稍后重试");
            }
            let (host_id, _) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let outcome = db(&s.database, |d| {
                peer_sessions::with_guarded_sqlite_write(
                    d,
                    Some(dl),
                    caller_liveness,
                    "目标主机准入等待超时，通知未投递；请稍后重试",
                    |d| {
                        peer_sessions::deliver_local_notice_idempotent(
                            d,
                            &redactor,
                            &host_id,
                            &session_id,
                            &caller,
                            &text,
                            (false, notice_id.as_deref()),
                        )
                    },
                )
            })?;
            Response::PeerSessionDelivered {
                outcome: Box::new(outcome),
            }
        }
        Request::WatchPeerSession {
            session_id,
            caller,
            mode,
            note,
            start_budget_ms,
            sent_offset_ms,
        } => {
            let Some(dl) = compute_peer_mutation_deadline(
                received_at,
                hello_anchor,
                start_budget_ms,
                sent_offset_ms,
            ) else {
                bail!("目标主机准入等待超时，完成订阅未生效；请稍后重试");
            };
            if caller_liveness.is_disconnected() || tokio::time::Instant::now() >= dl {
                bail!("目标主机准入等待超时，完成订阅未生效；请稍后重试");
            }
            let (host_id, host_name) = s.peer_hub.self_identity();
            let redactor = peer_sessions::host_redactor(&s.providers);
            let outcome = db(&s.database, |d| {
                peer_sessions::with_guarded_sqlite_write(
                    d,
                    Some(dl),
                    caller_liveness,
                    "目标主机准入等待超时，完成订阅未生效；请稍后重试",
                    |d| {
                        peer_sessions::register_local_watcher(
                            d,
                            &s.runs,
                            &redactor,
                            (&host_id, &host_name),
                            &session_id,
                            &caller,
                            (mode, note.as_deref()),
                        )
                    },
                )
            })?;
            if !outcome.already_settled {
                s.peer_hub.activate_watchers();
            }
            Response::PeerSessionWatched {
                outcome: Box::new(outcome),
            }
        }
        Request::DeliverPeerSessionMessage { .. } => unreachable!(),
        Request::SyncSessionStates {
            server_id,
            after_state_seq,
            after_runtime_seq,
            active_session_id,
            wait_ms,
        } => {
            if let Some(active_id) = active_session_id.as_deref() {
                runtime::touch_session(&s.runs, active_id);
            }
            let after_rt = after_runtime_seq.unwrap_or(0);
            let effective_after = if server_id == s.server_id {
                after_state_seq
            } else {
                0
            };
            if effective_after > 0
                && s.state_hub.current_watermarks() == (effective_after, after_rt)
            {
                if let Some(ms) = wait_ms.filter(|ms| *ms > 0) {
                    let dur = Duration::from_millis(ms.min(15_000));
                    let notified = s.state_hub.notify.notified();
                    let drain_woken = s.lifecycle.drain_wake.notified();
                    tokio::pin!(notified);
                    tokio::pin!(drain_woken);
                    notified.as_mut().enable();
                    drain_woken.as_mut().enable();
                    if s.state_hub.current_watermarks() == (effective_after, after_rt)
                        && !*s.lifecycle.draining.read().await
                    {
                        tokio::select! {
                            _ = tokio::time::timeout(dur, notified) => {}
                            _ = drain_woken => {}
                        }
                        if let Some(active_id) = active_session_id.as_deref() {
                            runtime::touch_session(&s.runs, active_id);
                        }
                    }
                }
                if s.state_hub.current_watermarks() == (effective_after, after_rt) {
                    return Ok(Response::SessionStates {
                        server_id: s.server_id.clone(),
                        state_seq: effective_after,
                        runtime_seq: after_rt,
                        reset: false,
                        patches: Vec::new(),
                        upserts: Vec::new(),
                    });
                }
            }
            let srv_id = s.server_id.clone();
            s.read_pool
                .read(move |d| d.sync_session_states(&srv_id, effective_after, after_rt))
                .await?
        }
        Request::SubscribeHost {
            server_id,
            after_state_seq,
            after_runtime_seq,
        } => {
            let after_rt = after_runtime_seq.unwrap_or(0);
            let effective_after = if server_id == s.server_id {
                after_state_seq
            } else {
                0
            };
            let srv_id = s.server_id.clone();
            s.read_pool
                .read(move |d| d.sync_session_states(&srv_id, effective_after, after_rt))
                .await?
        }
        Request::SetFocusSession { session_id, .. } => {
            if let Some(sid) = session_id.as_deref() {
                runtime::touch_session(&s.runs, sid);
            }
            Response::Ok
        }
        Request::RenameSession {
            session_id,
            title,
            provider,
        } => {
            let (session, project) = s
                .read_pool
                .read(move |d| {
                    let session = d.session(&session_id)?;
                    let project = d.project(&session.project_id)?;
                    Ok((session, project))
                })
                .await?;
            // Omitted snapshots never consult a newly selected host Provider.
            let config = s
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                .turn_config(
                    &session.agent,
                    None,
                    Some(provider.unwrap_or(continue_protocol::TurnProvider::Cli)),
                )?;
            let open_code_binary = if session.agent == "opencode" && session.native_id.is_some() {
                Some(s.agent_binary("opencode").await?)
            } else {
                None
            };
            Response::Session {
                session: runtime::rename_title(
                    &s.database,
                    &s.runs,
                    session,
                    project.path,
                    title,
                    config,
                    open_code_binary,
                )
                .await?,
            }
        }
        Request::PinSession { session_id, pinned } => Response::Session {
            session: db(&s.database, |d| d.pin_session(&session_id, pinned))?,
        },
        Request::MarkSessionUnread {
            session_id,
            unread,
            expected_last_event_seq,
            expected_state_seq,
        } => Response::Session {
            session: db(&s.database, move |d| {
                d.mark_session_unread_observed(
                    &session_id,
                    unread,
                    expected_last_event_seq,
                    expected_state_seq,
                )
            })?,
        },
        Request::ArchiveSession {
            session_id,
            archived,
        } => {
            let children = if archived {
                db(&s.database, |d| d.side_chat_ids(&session_id))?
                    .into_iter()
                    .map(|id| {
                        let resource = upgrade::Resource::AgentSession(id);
                        let version = s.lifecycle.claim_version(&resource)?;
                        Ok((resource, version))
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                Vec::new()
            };
            let session = runtime::archive(&s.database, &s.runs, &session_id, archived).await?;
            // Archive holds exclusive execution admission. Retire only the
            // child claims captured before closing, preserving concurrent claims.
            for (resource, version) in children {
                let mut guard = claims
                    .lock()
                    .map_err(|_| anyhow::anyhow!("连接归属锁异常"))?;
                s.lifecycle.forget_claim(&resource, version, &mut guard)?;
            }
            Response::Session { session }
        }
        Request::OpenSideChat {
            session_id,
            side_id,
        } => Response::Session {
            session: db(&s.database, |d| {
                d.open_side_chat(&session_id, side_id.as_deref())
            })?,
        },
        Request::SideChats { session_id } => Response::Sessions {
            sessions: s
                .read_pool
                .read(move |d| Ok(d.side_chat_history(&session_id, None)?.0))
                .await?,
        },
        Request::SideChatHistory { session_id, before } => {
            let (sessions, next) = s
                .read_pool
                .read(move |d| d.side_chat_history(&session_id, before.as_deref()))
                .await?;
            Response::SideChatHistory { sessions, next }
        }
        Request::ProjectAgentSessions { project_id, after } => {
            runtime::project_agent_sessions(&s.database, &s.runs, &project_id, after.as_deref())?
        }
        Request::CreateSession {
            project_id,
            agent,
            provider_selection,
            provider_name,
        } => {
            s.agent_binary(&agent).await?;
            Response::Session {
                session: runtime::db_async(&s.database, move |d| {
                    d.create_session_with_provider(
                        project_id,
                        agent,
                        provider_selection,
                        provider_name,
                    )
                })
                .await?,
            }
        }
        Request::OpenAgentSession {
            session_id,
            provider,
        } => {
            let sid = session_id.clone();
            let (session, path) = s
                .read_pool
                .read(move |d| {
                    let session = d.session(&sid)?;
                    let path = d.project(&session.project_id)?.path;
                    Ok((session, path))
                })
                .await?;
            let binary = s.agent_binary(&session.agent).await?;
            if session.archived {
                bail!("请先取消归档再打开 Agent 会话");
            }
            let mut config = s
                .providers
                .lock()
                .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                .open_config(&session.agent, session.model.as_deref(), provider)?;
            validate_locked_session_provider(&session, &config)?;
            config.effort = session.effort.filter(|level| {
                (agents::has_native_models(&session.agent) && config.provider.is_none())
                    || agents::effort_levels(&session.agent, config.model.as_deref())
                        .contains(level)
            });
            config.permission_mode = session.permission_mode.clone();
            if session.agent == "cursor" {
                // Open preserves historical model/native ID even after catalog removal.
                // Send still validates current membership before accepting a new turn.
                agents::cursor::validate_selection(
                    &binary,
                    Some(&path),
                    None,
                    config.effort,
                    &config.environment,
                )
                .await?;
            } else {
                s.resolve_native_model(&session.agent, &path, &mut config)
                    .await?;
            }
            runtime::open(
                s.database.clone(),
                s.runs.clone(),
                binary,
                session,
                path,
                config,
            )
            .await?;
            Response::Ok
        }
        Request::ConfirmSideWritesEnded {
            session_id,
            request_id,
        } => {
            let needs_confirmation = db(&s.database, |d| {
                d.check_side_write_confirmation(&session_id, &request_id)
            })?;
            let actor_closed = needs_confirmation
                && runtime::close(&s.database, &s.runs, &session_id, true).await?;
            let mut session = db(&s.database, |d| {
                d.confirm_side_writes_ended(&session_id, &request_id)
            })?;
            if actor_closed {
                closed_resource = Some(upgrade::Resource::AgentSession(session_id));
            }
            session.agent_closed_by_confirmation = Some(actor_closed);
            Response::Session { session }
        }
        Request::ConfirmAgentClosed {
            session_id,
            close_id,
        } => {
            let managed = {
                let runs = s
                    .runs
                    .lock()
                    .map_err(|_| anyhow::anyhow!("执行状态锁异常"))?;
                runs.get(&session_id).map(|run| {
                    run.session_open.load(std::sync::atomic::Ordering::SeqCst)
                        || !run.safe_to_close.load(std::sync::atomic::Ordering::SeqCst)
                })
            };
            if let Some(open_or_busy) = managed {
                if open_or_busy {
                    bail!("原生会话仍由 Server 管理，请先关闭后再确认");
                }
                runtime::close(&s.database, &s.runs, &session_id, true).await?;
                if s.runs
                    .lock()
                    .map_err(|_| anyhow::anyhow!("执行状态锁异常"))?
                    .contains_key(&session_id)
                {
                    bail!("原生会话仍由 Server 管理，请先关闭后再确认");
                }
            }
            Response::Session {
                session: db(&s.database, |d| {
                    d.confirm_agent_closed(&session_id, &close_id)
                })?,
            }
        }
        Request::CloseAgentSession {
            session_id,
            only_if_idle,
        } => {
            runtime::close(
                &s.database,
                &s.runs,
                &session_id,
                only_if_idle.unwrap_or(false),
            )
            .await?;
            if db(&s.database, |d| d.pending_side_write(&session_id))?.is_some() {
                Response::SideChatClosed
            } else {
                Response::Ok
            }
        }
        Request::SendQueued { .. } => unreachable!(),
        Request::Send {
            provider,
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
        } => {
            let admission = admission.context("消息准入所有权缺失，请使用原请求 ID 核对")?;
            if !admission.matches(&s.database, &request_id) {
                bail!("消息准入所有权不匹配，请使用原请求 ID 核对");
            }
            if allow_queue && db(&s.database, |d| Ok(d.side_parent(&session_id)?.is_some()))? {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    "侧边聊天暂不支持消息排队".into(),
                ));
            }
            if allow_queue && provider.is_none() {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    "消息排队需要明确的执行配置，请更新客户端".into(),
                ));
            }
            let fingerprint = providers::turn_fingerprint(provider.as_ref())?;
            if !allow_queue
                && db(&s.database, |d| {
                    d.already_accepted(
                        &session_id,
                        &request_id,
                        &text,
                        model.as_deref(),
                        effort,
                        fingerprint.as_deref(),
                        permission_mode.as_deref(),
                    )
                })?
            {
                return Ok(Response::Accepted { duplicate: true });
            }
            let agent_id = db(&s.database, |d| Ok(d.session(&session_id)?.agent))?;
            if agent_id == "cursor" && allow_queue {
                // Edited queue data may differ from the original accepted payload.
                // Reconcile that admission before the executed requests ledger or
                // current model catalog; neither identity check sends native input.
                let original = runtime::SendTurn {
                    request_id: request_id.clone(),
                    text: text.clone(),
                    model: model.clone(),
                    fingerprint: fingerprint.clone(),
                    // This value is identity-only and is never submitted to Runtime.
                    // Queue comparison consumes only effort and permission_mode.
                    config: providers::LaunchConfig {
                        environment: continue_protocol::AgentEnvironment::default(),
                        provider: None,
                        settings_dir: std::path::PathBuf::new(),
                        model: None,
                        traex_model: None,
                        effort,
                        permission_mode: permission_mode.clone(),
                    },
                };
                if let Some(response) =
                    db(&s.database, |d| d.queued_duplicate(&session_id, &original))?
                {
                    return Ok(response);
                }
                if db(&s.database, |d| {
                    d.already_accepted(
                        &session_id,
                        &request_id,
                        &text,
                        model.as_deref(),
                        effort,
                        fingerprint.as_deref(),
                        permission_mode.as_deref(),
                    )
                })? {
                    return Ok(Response::Accepted { duplicate: true });
                }
            }
            let binary = s.agent_binary(&agent_id).await?;
            let launch_config = {
                let providers = s
                    .providers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?;
                providers.turn_config(&agent_id, model.as_deref(), provider)
            };
            // Release the Provider lock before the admission -> database proof.
            let mut launch_config = launch_config.map_err(|error| {
                runtime::reject_send(&admission, &request_id, error.to_string())
            })?;
            let selected_model = launch_config.model.as_deref().or_else(|| {
                launch_config
                    .provider
                    .as_ref()
                    .map(|p| p.metadata.model.as_str())
            });
            if (!agents::has_native_models(&agent_id) || launch_config.provider.is_some())
                && effort.is_some_and(|level| {
                    !agents::effort_levels(&agent_id, selected_model).contains(&level)
                })
            {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    "此 Agent 不支持所选思考强度".into(),
                ));
            }
            let is_side_chat = db(&s.database, |d| Ok(d.side_parent(&session_id)?.is_some()))?;
            if let Some(dl) = send_start_deadline
                && tokio::time::Instant::now() >= dl
            {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    "目标主机准入等待超时，消息未投递；请稍后重试".into(),
                ));
            }
            if let Some(mode) = &permission_mode
                && !(is_side_chat && mode == "inherit")
            {
                let modes = match send_start_deadline {
                    Some(dl) => tokio::time::timeout_at(
                        dl,
                        s.cached_permission_modes(&agent_id, &binary, true),
                    )
                    .await
                    .map_err(|_| {
                        runtime::reject_send(
                            &admission,
                            &request_id,
                            "目标主机校验权限模式超时，消息未投递；请稍后重试".into(),
                        )
                    })??,
                    None => s.cached_permission_modes(&agent_id, &binary, true).await?,
                };
                if !modes.iter().any(|item| &item.id == mode) {
                    return Err(runtime::reject_send(
                        &admission,
                        &request_id,
                        format!("此 Agent 不支持所选权限模式：{mode}"),
                    ));
                }
            }
            launch_config.permission_mode = permission_mode.clone();
            launch_config.effort = effort;
            let (session, path) = db(&s.database, |d| {
                let session = d.session(&session_id)?;
                let path = d.project(&session.project_id)?.path;
                Ok((session, path))
            })?;
            if let Err(error) = validate_locked_session_provider(&session, &launch_config) {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    error.to_string(),
                ));
            }
            if let Some(continue_protocol::ProviderSelection::Provider { provider_id }) =
                &session.provider_selection
                && let Some(p) = &launch_config.provider
                && &p.metadata.id == provider_id
                && session.provider_name.as_deref() != Some(p.metadata.name.as_str())
            {
                let updated_name = p.metadata.name.clone();
                let sid = session.id.clone();
                let _ = db(&s.database, |d| {
                    let mut current = d.session(&sid)?;
                    current.provider_name = Some(updated_name);
                    d.save(&current)
                });
            }
            if send_start_deadline.is_some() && caller_liveness.is_disconnected() {
                return Err(runtime::reject_send(
                    &admission,
                    &request_id,
                    "目标主机准入等待超时，消息未投递；请稍后重试".into(),
                ));
            }
            match send_start_deadline {
                Some(dl) => tokio::time::timeout_at(
                    dl,
                    s.resolve_native_model(&agent_id, &path, &mut launch_config),
                )
                .await
                .map_err(|_| {
                    runtime::reject_send(
                        &admission,
                        &request_id,
                        "目标主机解析模型配置超时，消息未投递；请稍后重试".into(),
                    )
                })?
                .map_err(|error| {
                    runtime::reject_send(&admission, &request_id, error.to_string())
                })?,
                None => s
                    .resolve_native_model(&agent_id, &path, &mut launch_config)
                    .await
                    .map_err(|error| {
                        runtime::reject_send(&admission, &request_id, error.to_string())
                    })?,
            }
            runtime::submit_reserved(
                s.database.clone(),
                s.runs.clone(),
                binary,
                session,
                path,
                runtime::Submission {
                    turn: runtime::SendTurn {
                        request_id,
                        text,
                        model,
                        fingerprint,
                        config: launch_config,
                    },
                    allow_queue,
                    admission,
                    start_deadline: send_start_deadline,
                    caller_liveness: if send_start_deadline.is_some() {
                        caller_liveness.clone()
                    } else {
                        peer_sessions::CallerLiveness::none()
                    },
                },
            )
            .await?
        }
        Request::MessageQueue { session_id } => {
            s.read_pool
                .read(move |d| d.queue_snapshot(&session_id))
                .await?
        }
        request @ (Request::TakeQueuedMessage { .. }
        | Request::DispatchQueuedMessage { .. }
        | Request::ReorderMessageQueue { .. }
        | Request::EditQueuedMessage { .. }
        | Request::CancelQueuedMessage { .. }
        | Request::ClearMessageQueue { .. }
        | Request::ResumeMessageQueue { .. }) => {
            let id = match &request {
                Request::TakeQueuedMessage { session_id, .. }
                | Request::DispatchQueuedMessage { session_id, .. }
                | Request::ReorderMessageQueue { session_id, .. }
                | Request::EditQueuedMessage { session_id, .. }
                | Request::CancelQueuedMessage { session_id, .. }
                | Request::ClearMessageQueue { session_id }
                | Request::ResumeMessageQueue { session_id, .. } => session_id.clone(),
                _ => unreachable!(),
            };
            let (session, path) = db(&s.database, |d| {
                let session = d.session(&id)?;
                let path = d.project(&session.project_id)?.path;
                Ok((session, path))
            })?;
            let action = match request {
                Request::TakeQueuedMessage {
                    request_id,
                    revision,
                    ..
                } => runtime::QueueAction::Take {
                    request_id,
                    revision,
                },
                Request::DispatchQueuedMessage {
                    interrupt,
                    request_id,
                    revision,
                    provider,
                    ..
                } => {
                    s.agent_binary(&session.agent).await?;
                    if provider.is_none() || session.archived {
                        bail!("Agent 不可用、会话已归档或执行配置未确认");
                    }
                    let fingerprint = providers::turn_fingerprint(provider.as_ref())?;
                    let (entry, original) = db(&s.database, |d| d.queued(&id))?
                        .into_iter()
                        .find(|(e, _)| e.request_id == request_id && e.revision == revision)
                        .context("消息已开始执行、移除或更新，请刷新队列")?;
                    if fingerprint != original {
                        bail!("排队时的 Provider 配置已改变，请取消后重新发送");
                    }
                    let mut config = s
                        .providers
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                        .turn_config(&session.agent, entry.model.as_deref(), provider)?;
                    validate_locked_session_provider(&session, &config)?;
                    config.effort = entry.effort;
                    config.permission_mode = entry.permission_mode;
                    s.resolve_native_model(&session.agent, &path, &mut config)
                        .await?;
                    runtime::QueueAction::Dispatch {
                        interrupt,
                        request_id,
                        revision,
                        config: Box::new(config),
                    }
                }
                Request::ReorderMessageQueue {
                    expected, order, ..
                } => runtime::QueueAction::Reorder { expected, order },
                Request::EditQueuedMessage {
                    request_id,
                    revision,
                    text,
                    ..
                } => runtime::QueueAction::Edit {
                    request_id,
                    revision,
                    text: Some(text),
                },
                Request::CancelQueuedMessage {
                    request_id,
                    revision,
                    ..
                } => runtime::QueueAction::Edit {
                    request_id,
                    revision,
                    text: None,
                },
                Request::ClearMessageQueue { .. } => runtime::QueueAction::Clear,
                Request::ResumeMessageQueue { provider, .. } => {
                    s.agent_binary(&session.agent).await?;
                    if provider.is_none() {
                        bail!("继续排队需要重新确认执行配置，请更新客户端");
                    }
                    if session.archived {
                        bail!("请先取消归档再继续排队");
                    }
                    let fingerprint = providers::turn_fingerprint(provider.as_ref())?;
                    let entries = db(&s.database, |d| d.queued(&id))?;
                    let mut configs = HashMap::new();
                    {
                        let providers = s
                            .providers
                            .lock()
                            .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?;
                        for (entry, original) in entries {
                            if fingerprint != original {
                                bail!("排队时的 Provider 配置已改变，请核对后取消并重新发送消息");
                            }
                            let mut config = providers.turn_config(
                                &session.agent,
                                entry.model.as_deref(),
                                provider.clone(),
                            )?;
                            validate_locked_session_provider(&session, &config)?;
                            config.effort = entry.effort;
                            config.permission_mode = entry.permission_mode;
                            configs.insert(entry.request_id, config);
                        }
                    }
                    for config in configs.values_mut() {
                        s.resolve_native_model(&session.agent, &path, config)
                            .await?;
                    }
                    runtime::QueueAction::Resume { configs }
                }
                _ => unreachable!(),
            };
            let binary = s.agent_entry(&session.agent).await?.0;
            runtime::queue_action(
                s.database.clone(),
                s.runs.clone(),
                binary,
                session,
                path,
                action,
            )
            .await?
        }
        Request::History { session_id, before } => {
            s.read_pool
                .read(move |d| {
                    let session = d.session(&session_id)?;
                    let (events, has_more, needs_earlier, before) =
                        d.history(&session_id, before)?;
                    let composer_prediction = d
                        .side_parent(&session_id)
                        .ok()
                        .and_then(|parent| predictions::snapshot(&session, parent.is_some()));
                    Ok(Response::History {
                        session,
                        events,
                        has_more,
                        needs_earlier,
                        before,
                        composer_prediction,
                    })
                })
                .await?
        }
        Request::Subagents { session_id, offset } => {
            s.read_pool
                .read(move |d| {
                    d.session(&session_id)?;
                    let page_offset = offset.unwrap_or(0);
                    let (tasks, next_offset, reset) = d.subagents_page(&session_id, page_offset)?;
                    let include_bg = page_offset == 0 || reset;
                    let background_tasks = include_bg
                        .then(|| d.active_background_tasks(&session_id))
                        .transpose()?;
                    let settled_background_tasks = include_bg
                        .then(|| d.settled_background_tasks(&session_id))
                        .transpose()?;
                    let truncated = next_offset.is_some();
                    Ok(Response::Subagents {
                        tasks,
                        truncated,
                        next_offset,
                        reset: reset.then_some(true),
                        background_tasks,
                        settled_background_tasks,
                    })
                })
                .await?
        }
        Request::SubagentHistory {
            provider,
            session_id,
            task_id,
            after,
            source,
        } => {
            db(&s.database, |d| d.subagent(&session_id, &task_id))?;
            let control = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("run lock poisoned"))?
                .get(&session_id)
                .map(|run| run.control.clone());
            let mut source_has_more = false;
            if let Some(control) = control {
                let permit = agents::child_read_permit()?;
                let (reply, receive) = oneshot::channel();
                if control
                    .send(Control::SubagentHistory {
                        task_id: task_id.clone(),
                        permit,
                        reply,
                    })
                    .await
                    .is_ok()
                {
                    source_has_more = tokio::time::timeout(Duration::from_secs(10), receive)
                        .await??
                        .map_err(anyhow::Error::msg)?;
                }
            }
            let cursor = db(&s.database, |d| {
                d.child_history_cursor(&session_id, &task_id)
            })?;
            let session = db(&s.database, |d| d.session(&session_id))?;
            if session.agent == "opencode"
                && cursor.identity.is_empty()
                && let Some(parent) = session.native_id.as_deref()
                && let Ok(binary) = s.agent_binary("opencode").await
            {
                let (child, (project, former_paths), accepted, known_children) =
                    db(&s.database, |d| {
                        Ok((
                            d.subagent(&session_id, &task_id)?,
                            d.project_with_former_paths(&session.project_id)?,
                            d.child_provider_fingerprint(&session_id, &task_id)?,
                            d.child_native_ids(&session_id)?,
                        ))
                    })?;
                let fingerprint = providers::turn_fingerprint(provider.as_ref())?;
                if !child.status.active() && accepted == Some(fingerprint.clone()) {
                    let config = s
                        .providers
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                        .turn_config("opencode", None, provider.clone())?;
                    if (fingerprint.is_some() || config.provider.is_none())
                        && let Ok(Some(page)) = agents::opencode_child_history(
                            &binary,
                            std::path::Path::new(&project.path),
                            &former_paths,
                            parent,
                            &child.native_id,
                            &known_children,
                            &session_id,
                            &config,
                        )
                        .await
                    {
                        db(&s.database, |d| {
                            let current = d.session(&session_id)?;
                            let same_context =
                                d.child_provider_fingerprint(&session_id, &task_id)? == accepted;
                            let latest = d.subagent(&session_id, &task_id)?;
                            if current.native_id.as_deref() == Some(parent)
                                && latest.native_id == child.native_id
                                && latest.updated_at == child.updated_at
                                && !latest.status.active()
                                && same_context
                            {
                                d.cache_child_history(&session_id, &task_id, &page)?;
                            }
                            Ok(())
                        })?;
                    }
                }
            }
            if session.agent == "claude"
                && !source_has_more
                && (cursor.identity.is_empty() || cursor.has_more)
            {
                let fingerprint = providers::turn_fingerprint(provider.as_ref())?;
                let accepted = db(&s.database, |d| {
                    d.child_provider_fingerprint(&session_id, &task_id)
                })?;
                // A legacy request with no snapshot is only safe when it also
                // used native defaults. A changed/unknown context serves cache.
                if accepted == Some(fingerprint.clone())
                    && let Some(parent) = session.native_id
                {
                    let config = s
                        .providers
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Provider 配置锁异常"))?
                        .turn_config(&session.agent, None, provider)?;
                    if fingerprint.is_some() || config.provider.is_none() {
                        let (child, (project, former_paths)) = db(&s.database, |d| {
                            Ok((
                                d.subagent(&session_id, &task_id)?,
                                d.project_with_former_paths(&session.project_id)?,
                            ))
                        })?;
                        let permit = agents::child_read_permit()?;
                        if let Some(page) = agents::child_history(
                            std::path::PathBuf::from(project.path),
                            former_paths,
                            parent,
                            child.native_id,
                            session_id.clone(),
                            config,
                            cursor,
                            permit,
                        )
                        .await?
                        {
                            source_has_more = page.has_more;
                            db(&s.database, |d| {
                                d.cache_child_history(&session_id, &task_id, &page)
                            })?;
                        }
                    }
                }
            }
            db(&s.database, |d| {
                d.subagent_history(
                    &session_id,
                    &task_id,
                    after,
                    source.as_deref(),
                    source_has_more,
                )
            })?
        }
        Request::SubagentTranscript {
            session_id,
            task_id,
        } => {
            db(&s.database, |d| d.subagent(&session_id, &task_id))?;
            let control = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("run lock poisoned"))?
                .get(&session_id)
                .map(|run| run.control.clone());
            if let Some(control) = control {
                let permit = agents::child_read_permit()?;
                let (reply, receive) = oneshot::channel();
                if control
                    .send(Control::SubagentTranscript {
                        task_id: task_id.clone(),
                        permit,
                        reply,
                    })
                    .await
                    .is_ok()
                {
                    tokio::time::timeout(Duration::from_secs(10), receive)
                        .await??
                        .map_err(anyhow::Error::msg)?;
                }
            }
            let (events, truncated) = db(&s.database, |d| {
                let snapshot = d.subagent_transcript(&session_id, &task_id)?;
                agents::normalize_child_transcript(&d.session(&session_id)?.agent, snapshot)
            })?;
            Response::SubagentTranscript { events, truncated }
        }
        Request::Poll { session_id, after } => {
            runtime::touch_session(&s.runs, &session_id);
            s.read_pool
                .read(move |d| {
                    let session = d.session(&session_id)?;
                    let (events, has_more) = d.events(&session_id, after)?;
                    let composer_prediction = d
                        .side_parent(&session_id)
                        .ok()
                        .and_then(|parent| predictions::snapshot(&session, parent.is_some()));
                    Ok(Response::Events {
                        session,
                        events,
                        has_more,
                        composer_prediction,
                        session_rev: None,
                        prediction_unchanged: None,
                    })
                })
                .await?
        }
        Request::PollSync {
            session_id,
            after,
            ack_session_rev,
            ack_prediction_id,
            wait_ms,
        } => {
            runtime::touch_session(&s.runs, &session_id);
            let read_once = |sid: String| {
                let pool = Arc::clone(&s.read_pool);
                let runs = s.runs.clone();
                async move {
                    let mut resp = pool
                        .read(move |d| {
                            let mut session = d.session(&sid)?;
                            d.project_session_recovery(&mut session)?;
                            let (events, has_more) = d.events(&sid, after)?;
                            let composer_prediction = d.side_parent(&sid).ok().and_then(|parent| {
                                predictions::snapshot(&session, parent.is_some())
                            });
                            Ok(Response::Events {
                                session,
                                events,
                                has_more,
                                composer_prediction,
                                session_rev: None,
                                prediction_unchanged: None,
                            })
                        })
                        .await?;
                    runtime::project_session_state(&runs, &mut resp)?;
                    Ok::<Response, anyhow::Error>(resp)
                }
            };
            let mut resp = read_once(session_id.clone()).await?;
            let compute_revs = |r: &Response| -> (String, Option<String>, bool) {
                use sha2::{Digest, Sha256};
                let Response::Events {
                    session,
                    composer_prediction,
                    ..
                } = r
                else {
                    return (String::new(), None, false);
                };
                let s_rev = serde_json::to_vec(session)
                    .map(|b| format!("{:x}", Sha256::digest(b)))
                    .unwrap_or_default();
                let (p_key, p_pending) = match composer_prediction {
                    Some(p) => {
                        let status_str = serde_json::to_value(&p.status)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default();
                        (
                            Some(format!(
                                "{status_str}:{}:{}",
                                p.source_request_id.as_deref().unwrap_or(""),
                                p.generation_id.as_deref().unwrap_or("")
                            )),
                            p.status == continue_protocol::ComposerPredictionStatus::Pending,
                        )
                    }
                    None => (None, false),
                };
                (s_rev, p_key, p_pending)
            };
            let (mut s_rev, mut p_key, p_pending) = compute_revs(&resp);
            if let Response::Events {
                events, has_more, ..
            } = &resp
                && events.is_empty()
                && !*has_more
                && ack_session_rev.as_deref() == Some(s_rev.as_str())
                && ack_prediction_id == p_key
                && let Some(ms) = wait_ms.filter(|ms| *ms > 0)
            {
                let max_ms = if p_pending {
                    ms.min(650)
                } else {
                    ms.min(10_000)
                };
                let notified = s.state_hub.notify.notified();
                let drain_woken = s.lifecycle.drain_wake.notified();
                tokio::pin!(notified);
                tokio::pin!(drain_woken);
                notified.as_mut().enable();
                drain_woken.as_mut().enable();
                if !*s.lifecycle.draining.read().await {
                    let woken = tokio::select! {
                        res = tokio::time::timeout(Duration::from_millis(max_ms), notified) => res.is_ok(),
                        _ = drain_woken => false,
                    };
                    runtime::touch_session(&s.runs, &session_id);
                    if woken || p_pending {
                        resp = read_once(session_id).await?;
                        let next_revs = compute_revs(&resp);
                        s_rev = next_revs.0;
                        p_key = next_revs.1;
                    }
                }
            }
            if let Response::Events {
                composer_prediction,
                session_rev,
                prediction_unchanged,
                ..
            } = &mut resp
            {
                *session_rev = Some(s_rev);
                if ack_prediction_id.is_some() && ack_prediction_id == p_key {
                    *composer_prediction = None;
                    *prediction_unchanged = Some(true);
                }
            }
            resp
        }
        Request::EventContent {
            session_id,
            seq,
            offset,
        } => {
            s.read_pool
                .read(move |d| {
                    d.session(&session_id)?;
                    let (encoding, chunk, total, next) =
                        d.event_content(&session_id, seq, offset)?;
                    Ok(Response::EventContent {
                        encoding,
                        chunk,
                        total,
                        next,
                    })
                })
                .await?
        }
        Request::AnswerQuestion {
            session_id,
            request_id,
            answers,
        } => {
            let control = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("run lock poisoned"))?
                .get(&session_id)
                .map(|run| run.control.clone())
                .context("此会话没有运行中的任务")?;
            let (reply, receive) = oneshot::channel();
            control
                .send(Control::AnswerQuestion {
                    id: request_id,
                    answers,
                    reply,
                })
                .await?;
            tokio::time::timeout(Duration::from_secs(10), receive)
                .await??
                .map_err(anyhow::Error::msg)?;
            Response::Ok
        }
        Request::Approve {
            session_id,
            request_id,
            allow,
        } => {
            let control = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("run lock poisoned"))?
                .get(&session_id)
                .map(|run| run.control.clone())
                .context("此会话没有运行中的任务")?;
            let (reply, receive) = oneshot::channel();
            control
                .send(Control::Approval {
                    id: request_id,
                    allow,
                    reply,
                })
                .await?;
            tokio::time::timeout(Duration::from_secs(10), receive)
                .await??
                .map_err(anyhow::Error::msg)?;
            Response::Ok
        }
        Request::Cancel { session_id } => {
            let (control, snapshot_cancel) = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("run lock poisoned"))?
                .get(&session_id)
                .map(|run| (run.control.clone(), Arc::clone(&run.snapshot_cancel)))
                .context("此会话没有运行中的任务")?;
            // Abort any pre-launch workspace snapshot immediately so Stop never waits
            // behind slow disk scanning before Control::Interrupt is processed.
            snapshot_cancel.store(true, std::sync::atomic::Ordering::Release);
            let (reply, receive) = oneshot::channel();
            control.send(Control::Interrupt { reply }).await?;
            tokio::time::timeout(timeouts::current().server_control, receive)
                .await??
                .map_err(anyhow::Error::msg)?;
            Response::Ok
        }
        Request::Files { project_id, path } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                &s.database,
                Path::new(&p.path),
            )
            .await?;
            let entries = tokio::task::spawn_blocking(move || {
                files::list_excluding(Path::new(&p.path), &path, &exclusions)
            })
            .await??;
            Response::Files { entries }
        }
        Request::BeginAttachment { name, size } => Response::AttachmentUpload {
            id: s
                .attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .begin(name, size)?,
        },
        Request::AttachmentChunk { id, offset, data } => {
            s.attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .chunk(&id, offset, &data)?;
            Response::Ok
        }
        Request::AttachmentChunkBase64 {
            id,
            offset,
            data_base64,
        } => {
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD
                .decode(&data_base64)
                .context("附件 Base64 数据无效")?;
            s.attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .chunk(&id, offset, &data)?;
            Response::Ok
        }
        Request::FinishAttachment { id } => Response::FileReference {
            entry: s
                .attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .finish(&id)?,
        },
        Request::AbortAttachment { id } => {
            s.attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .abort(&id);
            Response::Ok
        }
        Request::ResolveReference { project_id, path } => {
            let p = db(&s.database, |d| d.project(&project_id))?;
            let entry = files::reference(Path::new(&p.path), &path).await?;
            if Path::new(&entry.path).is_absolute() {
                db(&s.database, |d| {
                    d.grant_reference(&project_id, &entry.path, entry.directory)
                })?;
            }
            Response::FileReference { entry }
        }
        Request::ReferenceAccess { project_id } => {
            let (entries, truncated) = s
                .read_pool
                .read(move |d| d.reference_access(&project_id))
                .await?;
            Response::ReferenceAccess { entries, truncated }
        }
        Request::RevokeReferenceAccess { project_id, path } => {
            if path.len() > 4096 || path.contains('\0') || !Path::new(&path).is_absolute() {
                bail!("来源路径无效");
            }
            let removed = db(&s.database, |d| {
                d.revoke_reference_access(&project_id, &path)
            })?;
            // Preserve deletion of a recorded key after the file has disappeared;
            // otherwise resolve existing aliases without blocking the database lock.
            if !removed {
                let canonical =
                    tokio::time::timeout(Duration::from_secs(5), tokio::fs::canonicalize(&path))
                        .await
                        .context("读取路径超时")?;
                if let Ok(canonical) = canonical {
                    let canonical = canonical.to_str().context("路径不是 UTF-8")?;
                    db(&s.database, |d| {
                        d.revoke_reference_access(&project_id, canonical)
                    })?;
                }
            }
            Response::Ok
        }
        action @ (Request::Skills { .. }
        | Request::SkillDetail { .. }
        | Request::SetSkillState { .. }
        | Request::InstallSkill { .. }
        | Request::ImportSkillFiles { .. }) => {
            let project_id = match &action {
                Request::Skills { project_id }
                | Request::SkillDetail { project_id, .. }
                | Request::SetSkillState { project_id, .. }
                | Request::InstallSkill { project_id, .. } => project_id.as_deref(),
                Request::ImportSkillFiles { .. } => None,
                _ => unreachable!(),
            };
            if project_id.is_some() {
                bail!("技能管理仅支持当前主机的全局技能，不支持项目级管理");
            }
            let is_skill_mutation = matches!(
                &action,
                Request::SetSkillState { .. }
                    | Request::InstallSkill { .. }
                    | Request::ImportSkillFiles { .. }
            );
            let manager = s.skills.clone();
            let res = s
                .skill_worker
                .run(move |budget| {
                    let manager = manager.with_budget(budget);
                    match action {
                        Request::SkillDetail { id, .. } => {
                            let (skill, markdown) = manager.detail(None, &id)?;
                            Ok(Response::SkillDetail { skill, markdown })
                        }
                        action => {
                            match action {
                                Request::SetSkillState {
                                    id,
                                    state,
                                    expected_state,
                                    ..
                                } => manager.set_state_checked(None, &id, expected_state, state)?,
                                Request::InstallSkill { scope, path, .. } => {
                                    manager.install(None, scope, Path::new(&path))?
                                }
                                Request::ImportSkillFiles { name, files } => {
                                    manager.import_files(&name, &files)?
                                }
                                _ => {}
                            }
                            let catalog = manager.list(None)?;
                            Ok(Response::Skills {
                                skills: catalog.skills,
                                warnings: catalog.warnings,
                                truncated: catalog.truncated,
                            })
                        }
                    }
                })
                .await?;
            if is_skill_mutation
                && matches!(res, Response::Skills { .. })
                && let Ok(mut cache) = s.command_skill_paths.lock()
            {
                cache.clear();
            }
            res
        }
        Request::SkillInfo {
            provider,
            session_id,
            name,
        } => {
            let session = db(&s.database, |d| d.session(&session_id))?;
            let project = db(&s.database, |d| d.project(&session.project_id))?;
            let environment = match provider {
                Some(continue_protocol::TurnProvider::Configured { environment, .. }) => {
                    continue_config::validate_agent_environment(&environment)?;
                    environment
                }
                Some(
                    continue_protocol::TurnProvider::Cli
                    | continue_protocol::TurnProvider::Snapshot(_),
                ) => continue_protocol::AgentEnvironment::default(),
                Some(continue_protocol::TurnProvider::Cached { .. }) => {
                    bail!("连接级 Provider 缓存未命中，请重新连接后重试")
                }
                None => runtime::session_environment(&s.runs, &session_id)
                    .await
                    .unwrap_or_default(),
            };
            let is_app_server_agent = matches!(session.agent.as_str(), "codex" | "traex");
            let session_skill_path = if is_app_server_agent {
                runtime::session_skill_path(&s.runs, &session_id, &name).await
            } else {
                None
            };
            let command_skill_cache = is_app_server_agent.then(|| s.command_skill_paths.clone());
            Response::SkillInfo {
                skill: agents::skill_info(
                    &session.agent,
                    project.path.into(),
                    name,
                    environment,
                    session_skill_path,
                    command_skill_cache,
                )
                .await?,
            }
        }
        Request::Sources { session_id } => {
            let (entries, truncated) =
                runtime::db_async(&s.database, move |d| d.sources(&session_id)).await?;
            Response::Sources { entries, truncated }
        }
        Request::ChangeSummary {
            project_id,
            session_id,
            offset,
            path,
            ack_rev,
        } => {
            let pid = project_id.clone();
            let p = s.read_pool.read(move |d| d.project(&pid)).await?;
            let summary = if let Some(id) = session_id {
                let (session, baseline) = s
                    .read_pool
                    .read(move |d| Ok((d.session(&id)?, d.baseline(&id)?)))
                    .await?;
                if session.project_id != project_id {
                    bail!("任务不属于当前项目");
                }
                let baseline = baseline.unwrap_or_else(|| {
                    task_changes::Snapshot::unavailable(
                        "此任务没有记录文件基线，请查看工作区改动".into(),
                    )
                });
                let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                    &s.database,
                    Path::new(&p.path),
                )
                .await?;
                baseline.summary(Path::new(&p.path), &exclusions).await?
            } else {
                let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                    &s.database,
                    Path::new(&p.path),
                )
                .await?;
                task_changes::workspace_summary(Path::new(&p.path), &exclusions).await?
            };
            let mut page = task_changes::summary_page(
                &summary,
                offset.unwrap_or_else(|| {
                    path.as_ref()
                        .and_then(|path| summary.entries.iter().position(|e| &e.path == path))
                        .unwrap_or(0) as u32
                }),
            )?;
            if offset.is_none()
                && path.is_none()
                && ack_rev.is_some()
                && page.rev.is_some()
                && ack_rev == page.rev
            {
                page.entries.clear();
                page.unchanged = Some(true);
            }
            Response::ChangeSummary { summary: page }
        }
        Request::UndoTurnChanges {
            session_id,
            request_id,
        } => {
            use continue_protocol::TurnUndoStatus;
            let mut turn = db(&s.database, |d| d.turn_changes(&session_id, &request_id))?;
            if turn.changes.undo == TurnUndoStatus::Reverted {
                return Ok(Response::TurnChanges {
                    changes: turn.changes,
                });
            }
            if db(&s.database, |d| d.latest_request(&session_id))? != request_id {
                bail!("只能撤销此会话最近一轮的修改，请查看历史 diff 后手动调整");
            }
            db(&s.database, |d| d.check_no_unconfirmed_closes())?;
            if db(&s.database, |d| d.has_active_sessions())?
                || s.runs
                    .lock()
                    .map_err(|_| anyhow::anyhow!("执行状态锁异常"))?
                    .values()
                    .any(|r| !r.safe_to_close.load(std::sync::atomic::Ordering::SeqCst))
                || !s
                    .terminals
                    .lock()
                    .map_err(|_| anyhow::anyhow!("终端锁异常"))?
                    .is_empty()
            {
                bail!("此主机仍有运行任务、后台 Agent 或终端；请结束后再撤销");
            }
            if let Some((side_id, unknown)) = db(&s.database, |d| {
                d.overlapping_side_chat(&session_id, &request_id)
            })? {
                let reason = if unknown {
                    "的写入结束时间待确认"
                } else {
                    "与本轮同时执行"
                };
                bail!(
                    "具备写权限的侧边聊天（{side_id}）{reason}，无法安全撤销。请核对侧边聊天记录，并按本轮差异手动调整文件。"
                );
            }
            if let Some(other_id) = db(&s.database, |d| {
                d.overlapping_unconfirmed_write(&session_id, &request_id)
            })? {
                bail!(
                    "会话（{other_id}）在本轮执行期间存在待确认的后台写入状态，无法安全撤销；请查看工作区并按本轮差异手动调整文件。"
                );
            }
            let session = db(&s.database, |d| d.session(&session_id))?;
            let project = db(&s.database, |d| d.project(&session.project_id))?;
            let root = Path::new(&project.path);
            turn = turn.check_undo(root.to_owned(), false).await?;
            // Close only idle runtimes in overlapping directories before restoration.
            let running_ids: Vec<_> = s
                .runs
                .lock()
                .map_err(|_| anyhow::anyhow!("执行状态锁异常"))?
                .keys()
                .cloned()
                .collect();
            for id in running_ids {
                let session = db(&s.database, |d| d.session(&id))?;
                let other = db(&s.database, |d| d.project(&session.project_id))?;
                let other = Path::new(&other.path);
                if latte_work_platform::paths::overlap(root, other)? {
                    runtime::close(&s.database, &s.runs, &session.id, true).await?;
                }
            }
            turn = turn.check_undo(root.to_owned(), false).await?;
            db(&s.database, |d| d.check_no_unconfirmed_closes())?;
            #[cfg(windows)]
            let git_dir = task_changes::windows_undo_git_dir(root).await?;
            let root = root.to_owned();
            let database = s.database.clone();
            // The blocking worker owns admission and prepared guards through all
            // mutations and the durable result, even if this connection is cancelled.
            let changes = tokio::task::spawn_blocking(move || {
                let _admission = _exclusive_guard;
                let prepared = turn.prepare_undo_blocking(
                    &root,
                    &database,
                    #[cfg(windows)]
                    git_dir.as_deref(),
                )?;
                prepared.record_intent(&mut turn)?;
                turn.changes.undo = TurnUndoStatus::Unknown;
                db(&database, |d| d.update_turn(&session_id, &turn))?;
                let _restored = prepared
                    .restore()
                    .context("撤销未能全部完成，状态待核对；请检查工作区，系统不会自动重试")?;
                turn.changes.undo = TurnUndoStatus::Reverted;
                db(&database, |d| d.update_turn(&session_id, &turn))?;
                Ok::<_, anyhow::Error>(turn.changes)
            })
            .await??;
            Response::TurnChanges { changes }
        }
        Request::LastTurnChanges {
            session_id,
            offset,
            path,
        } => {
            let turn = s
                .read_pool
                .read(move |d| d.last_turn_changes(&session_id))
                .await?;
            let changes = if let Some(mut turn) = turn {
                turn.changes.summary = turn.page_for_async(offset, path.as_deref()).await?;
                Some(turn.changes)
            } else {
                None
            };
            Response::LastTurnChanges { changes }
        }
        Request::TurnChangeSummary {
            session_id,
            request_id,
            offset,
            path,
        } => {
            let mut turn = s
                .read_pool
                .read(move |d| d.turn_changes(&session_id, &request_id))
                .await?;
            turn.changes.summary = turn.page_for_async(offset, path.as_deref()).await?;
            Response::TurnChanges {
                changes: turn.changes,
            }
        }
        Request::TurnChangeDiff {
            session_id,
            request_id,
            path,
        } => {
            let turn = s
                .read_pool
                .read(move |d| d.turn_changes(&session_id, &request_id))
                .await?;
            let (text, truncated) = turn.patch(&path).await?;
            Response::Content { text, truncated }
        }
        Request::TaskChangeDiff { session_id, path } => {
            let (project, baseline) = s
                .read_pool
                .read(move |d| {
                    let session = d.session(&session_id)?;
                    let project = d.project(&session.project_id)?;
                    let baseline = d.baseline(&session_id)?.context("此任务没有记录文件基线")?;
                    Ok((project, baseline))
                })
                .await?;
            let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                &s.database,
                Path::new(&project.path),
            )
            .await?;
            let (text, truncated) = baseline
                .patch(Path::new(&project.path), &path, &exclusions)
                .await?;
            Response::Content { text, truncated }
        }
        Request::PreviewChange {
            target,
            path,
            before,
            offset,
        } => {
            let _permit = image_preview::permit()?;
            let chunk = tokio::time::timeout(timeouts::current().server_heavy, async {
                use continue_protocol::ChangePreviewTarget;
                match target {
                    ChangePreviewTarget::Turn {
                        session_id,
                        request_id,
                    } => {
                        let turn = db(&s.database, |d| d.turn_changes(&session_id, &request_id))?;
                        turn.image_chunk(&path, before, offset).await
                    }
                    ChangePreviewTarget::Task { session_id } => {
                        let session = db(&s.database, |d| d.session(&session_id))?;
                        let project = db(&s.database, |d| d.project(&session.project_id))?;
                        let baseline = db(&s.database, |d| d.baseline(&session_id))?
                            .context("此任务没有记录文件基线")?;
                        let root = Path::new(&project.path);
                        baseline.ensure_same_root(root).await?;
                        if before {
                            baseline.image_chunk(&path, offset).await
                        } else {
                            task_changes::validate_path(&path)?;
                            managed_recovery::ManagedRecoveryExclusions::load_for_path(
                                &s.database,
                                root,
                            )
                            .await?
                            .require_visible(root, &path)?;
                            let mut target = root.to_path_buf();
                            for component in Path::new(&path).components() {
                                target.push(component);
                                let metadata = match target.symlink_metadata() {
                                    Ok(metadata) => metadata,
                                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                        return Ok(None);
                                    }
                                    Err(error) => return Err(error.into()),
                                };
                                anyhow::ensure!(
                                    !metadata.file_type().is_symlink(),
                                    "符号链接不支持图片预览"
                                );
                            }
                            image_preview::file(&files::resolve(root, &path)?, offset, None, None)
                                .await
                                .map(Some)
                        }
                    }
                    ChangePreviewTarget::Git {
                        project_id,
                        scope,
                        base,
                        head,
                        repo_path,
                    } => {
                        let project = db(&s.database, |d| d.project(&project_id))?;
                        let repo_root = git_review::resolve_repository(
                            Path::new(&project.path),
                            repo_path.as_deref(),
                        )
                        .await?;
                        let exclusions = if matches!(
                            scope,
                            continue_protocol::GitReviewScope::Branch
                                | continue_protocol::GitReviewScope::Commit
                        ) {
                            None
                        } else {
                            Some(
                                managed_recovery::ManagedRecoveryExclusions::load_for_path(
                                    &s.database,
                                    &repo_root,
                                )
                                .await?,
                            )
                        };
                        git_review::image_chunk(
                            &repo_root,
                            scope,
                            base.as_deref(),
                            head.as_deref(),
                            &path,
                            before,
                            offset,
                            exclusions.as_ref(),
                        )
                        .await
                    }
                }
            })
            .await
            .context("读取图片预览超时")??;
            Response::ChangePreview { chunk }
        }
        Request::PreviewSource {
            project_id,
            session_id,
            path,
            offset,
        } => {
            let p = db(&s.database, |d| d.project(&project_id))?;
            if path.len() > 4096 || path.contains('\0') {
                bail!("来源路径无效");
            }
            let requested = if Path::new(&path).is_absolute() {
                latte_work_platform::paths::absolute(Path::new(&path))?;
                std::path::PathBuf::from(&path)
            } else {
                files::resolve(Path::new(&p.path), &path)?
            };
            let target = tokio::fs::canonicalize(&requested).await?;
            let canonical_project = tokio::fs::canonicalize(&p.path).await.ok();
            let mut allowed = target.starts_with(&p.path)
                || canonical_project
                    .as_ref()
                    .is_some_and(|root| target.starts_with(root))
                || db(&s.database, |d| d.reference_allowed(&project_id, &target))?;
            allowed |= s
                .attachments
                .lock()
                .map_err(|_| anyhow::anyhow!("附件存储锁异常"))?
                .is_completed(&target);
            if let Some(id) = session_id {
                let session = db(&s.database, |d| d.session(&id))?;
                if session.project_id != project_id {
                    bail!("来源不属于当前项目");
                }
                let (sources, _) = db(&s.database, |d| d.sources(&id))?;
                for source in sources {
                    if let Some(path) = source.path {
                        let original = Path::new(&path);
                        let original = if original.is_absolute() {
                            original.to_path_buf()
                        } else {
                            Path::new(&p.path).join(original)
                        };
                        // An explicit canonical reference never follows a replacement symlink.
                        if original == target
                            || (source.kind == continue_protocol::SourceKind::Directory
                                && target.starts_with(&original))
                        {
                            allowed = true;
                            break;
                        }
                    }
                }
            }
            if !allowed {
                bail!("请先将项目外文件或目录添加为此项目的来源");
            }
            let root = canonical_project
                .as_deref()
                .filter(|root| target.starts_with(root))
                .unwrap_or_else(|| target.parent().unwrap_or(&target));
            let exclusions =
                managed_recovery::ManagedRecoveryExclusions::load_for_path(&s.database, root)
                    .await?;
            sources::preview_excluding(root, &target, offset, &exclusions).await?
        }
        Request::PreviewMessageImage {
            project_id,
            path,
            offset,
        } => {
            db(&s.database, |d| d.project(&project_id))?;
            if path.len() > 4096 || path.contains('\0') {
                bail!("来源路径无效");
            }
            if !Path::new(&path).is_absolute() {
                bail!("消息图片需要绝对路径");
            }
            // Slow mounts can hang canonicalize well past the client's
            // transport deadline; bound it like the reference revoke path.
            let target = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::fs::canonicalize(Path::new(&path)),
            )
            .await
            .context("读取路径超时")??;
            // Display-only read: never consults or writes reference_access,
            // so a reply can neither gain nor resurrect persisted access by
            // rendering an image. The image-only gate plus the bounded
            // preview pipeline keeps the exposure to decodable raster data.
            let root = target.parent().context("消息图片需要指向具体文件")?;
            let exclusions =
                managed_recovery::ManagedRecoveryExclusions::load_for_path(&s.database, root)
                    .await?;
            let relative = latte_work_platform::paths::relative_text(target.strip_prefix(root)?)?;
            exclusions.require_visible(root, &relative)?;
            anyhow::ensure!(
                tokio::fs::metadata(&target).await?.is_file(),
                "消息图片需要指向具体文件"
            );
            let data = sources::preview(&target, offset).await?;
            let Response::SourcePreview { mime_type, .. } = &data else {
                bail!("消息图片需要指向具体文件");
            };
            if !mime_type.starts_with("image/") {
                bail!("此文件不是可显示的图片");
            }
            data
        }
        Request::ReadFile { project_id, path } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let exclusions = managed_recovery::ManagedRecoveryExclusions::load_for_path(
                &s.database,
                Path::new(&p.path),
            )
            .await?;
            exclusions.require_visible(Path::new(&p.path), &path)?;
            let (text, truncated) = files::read(Path::new(&p.path), &path).await?;
            Response::Content { text, truncated }
        }
        Request::Changes { project_id } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                &s.database,
                Path::new(&p.path),
            )
            .await?;
            let (entries, truncated) =
                files::changes_excluding(Path::new(&p.path), &exclusions).await?;
            Response::Changes { entries, truncated }
        }
        Request::GitRepositories { project_id } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let (repositories, truncated) =
                git_review::discover_repositories(Path::new(&p.path)).await?;
            Response::GitRepositories {
                repositories,
                truncated,
            }
        }
        Request::GitInfo {
            project_id,
            repo_path,
        } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            Response::GitInfo {
                info: git_review::info_for_project(Path::new(&p.path), repo_path.as_deref())
                    .await?,
            }
        }
        Request::GitCommits {
            project_id,
            head,
            offset,
            repo_path,
        } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let repo_root =
                git_review::resolve_repository(Path::new(&p.path), repo_path.as_deref()).await?;
            let (head, commits, has_more) =
                git_review::commits(&repo_root, head.as_deref(), offset).await?;
            Response::GitCommits {
                head,
                commits,
                has_more,
            }
        }
        Request::GitReview {
            project_id,
            scope,
            base,
            repo_path,
            ack_rev,
        } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let repo_root =
                git_review::resolve_repository(Path::new(&p.path), repo_path.as_deref()).await?;
            let exclusions = if matches!(
                scope,
                continue_protocol::GitReviewScope::Branch
                    | continue_protocol::GitReviewScope::Commit
            ) {
                None
            } else {
                Some(
                    managed_recovery::ManagedRecoveryExclusions::load_live(&s.database, &repo_root)
                        .await?,
                )
            };
            let mut review = git_review::review_excluding(
                &repo_root,
                scope,
                base.as_deref(),
                exclusions.as_ref(),
            )
            .await?;
            if ack_rev.is_some() && review.rev.is_some() && ack_rev == review.rev {
                review.entries.clear();
                review.unchanged = Some(true);
            }
            Response::GitReview { review }
        }
        Request::GitReviewDiff {
            project_id,
            scope,
            base,
            head,
            path,
            full_context,
            repo_path,
        } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let repo_root =
                git_review::resolve_repository(Path::new(&p.path), repo_path.as_deref()).await?;
            let exclusions = if matches!(
                scope,
                continue_protocol::GitReviewScope::Branch
                    | continue_protocol::GitReviewScope::Commit
            ) {
                None
            } else {
                Some(
                    managed_recovery::ManagedRecoveryExclusions::load_live(&s.database, &repo_root)
                        .await?,
                )
            };
            let (text, truncated) = git_review::diff_excluding(
                &repo_root,
                scope,
                base.as_deref(),
                head.as_deref(),
                &path,
                full_context,
                exclusions.as_ref(),
            )
            .await?;
            Response::Content { text, truncated }
        }
        Request::ChangeDiff {
            project_id,
            path,
            section,
        } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let (text, truncated) = files::change_diff_excluding(
                Path::new(&p.path),
                &managed_recovery::ManagedRecoveryExclusions::load_live(
                    &s.database,
                    Path::new(&p.path),
                )
                .await?,
                &path,
                section,
            )
            .await?;
            Response::Content { text, truncated }
        }
        Request::Diff { project_id } => {
            let p = s.read_pool.read(move |d| d.project(&project_id)).await?;
            let exclusions = managed_recovery::ManagedRecoveryExclusions::load_live(
                &s.database,
                Path::new(&p.path),
            )
            .await?;
            let (text, truncated) = files::diff_excluding(Path::new(&p.path), &exclusions).await?;
            Response::Content { text, truncated }
        }
    };
    if let Some(resource) = closed_resource {
        let mut guard = claims
            .lock()
            .map_err(|_| anyhow::anyhow!("连接归属锁异常"))?;
        s.lifecycle
            .forget_claim(&resource, closing_claim, &mut guard)?;
    }
    runtime::refresh_titles(&s.database, &s.runs, &s.title_refresh, &mut response).await?;
    if matches!(
        &response,
        Response::Session { .. }
            | Response::Events { .. }
            | Response::History { .. }
            | Response::Sessions { .. }
            | Response::SideChatHistory { .. }
            | Response::ProjectAgentSessions { .. }
            | Response::RecentSessions { .. }
    ) {
        response = s
            .read_pool
            .read(move |d| {
                let mut resp = response;
                match &mut resp {
                    Response::Session { session }
                    | Response::Events { session, .. }
                    | Response::History { session, .. } => d.project_session_recovery(session)?,
                    Response::Sessions { sessions }
                    | Response::SideChatHistory { sessions, .. }
                    | Response::ProjectAgentSessions { sessions, .. } => {
                        d.project_session_recovery_batch(sessions)?;
                    }
                    Response::RecentSessions { sessions, .. } => {
                        let mut extracted: Vec<_> =
                            sessions.iter().map(|entry| entry.session.clone()).collect();
                        d.project_session_recovery_batch(&mut extracted)?;
                        for (entry, projected) in sessions.iter_mut().zip(extracted) {
                            entry.session = projected;
                        }
                    }
                    _ => {}
                }
                Ok(resp)
            })
            .await?;
    }
    runtime::project_session_state(&s.runs, &mut response)?;
    Ok(response)
}

#[cfg(test)]
fn test_fixture_binary(_directory: &Path, name: &str) -> String {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    #[cfg(unix)]
    {
        fixture.to_string_lossy().into_owned()
    }
    #[cfg(windows)]
    {
        let python = which::which("python.exe").expect("native fixture tests require Python 3");
        let directory = _directory.join("fixture-bin");
        std::fs::create_dir_all(&directory).unwrap();
        let launcher = directory.join("agent.ps1");
        let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "''"));
        std::fs::write(
            &launcher,
            format!(
                "$env:PYTHONUTF8='1'\n& {} -u {} @args\nexit $LASTEXITCODE\n",
                quote(&python),
                quote(&fixture)
            ),
        )
        .unwrap();
        launcher.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod send_admission_tests {
    use super::*;

    pub(super) fn service(dir: &Path) -> Service {
        let store = store::Store::open(&dir.join("state.sqlite")).unwrap();
        let read_pool = store.open_read_pool(2).unwrap();
        let state_hub = store.state_hub();
        Service {
            attachments: Arc::new(Mutex::new(attachments::Attachments::new(dir).unwrap())),
            skills: Arc::new(skills::Skills::new(dir).unwrap()),
            skill_worker: skill_worker::Worker::new(),
            lifecycle: Arc::new(upgrade::Lifecycle::new().unwrap()),
            terminals: Arc::new(Mutex::new(terminal::Terminals::default())),
            database: Arc::new(Mutex::new(store)),
            read_pool,
            state_hub,
            runs: Arc::default(),
            title_refresh: Arc::default(),
            command_skill_paths: Arc::default(),
            command_probes: Arc::new(tokio::sync::Semaphore::new(2)),
            admission_probes: Arc::new(tokio::sync::Semaphore::new(4)),
            probe_cache: Arc::default(),
            file_admission: Arc::new(tokio::sync::RwLock::new(())),
            agents: Arc::new(tokio::sync::OnceCell::from(vec![(
                test_fixture_binary(dir, "codex.py"),
                AgentInfo {
                    id: "codex".into(),
                    name: "Fixture".into(),
                    available: true,
                    provider_protocols: vec![],
                    detail: "fixture".into(),
                },
            )])),
            server_id: "fixture".into(),
            providers: Arc::new(Mutex::new(providers::ProviderStore::open(dir).unwrap())),
            peer_hub: peer_sessions::PeerHub::default(),
        }
    }

    #[test]
    fn cli_shim_uses_host_filename_case_rules() {
        assert!(is_cli_shim(Path::new("latte-continue")));
        assert_eq!(is_cli_shim(Path::new("LATTE-CONTINUE.EXE")), cfg!(windows));
        assert!(!is_cli_shim(Path::new("latte-continue-server.exe")));
    }

    #[tokio::test]
    async fn cancelled_connection_joins_workers_and_releases_server_lock() {
        let root = tempfile::tempdir().unwrap();
        let dir = prepare_dir(root.path()).unwrap();
        let service = service(&dir);
        let owners = Arc::strong_count(&service.lifecycle);
        let ep = Endpoint::prepare(&dir).unwrap();
        let listener = ep.bind().await.unwrap();
        let (server, client) = tokio::join!(listener.accept(), ep.connect(Duration::from_secs(3)));
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(connection_until(
            server.unwrap(),
            service.clone(),
            Arc::default(),
            stopped,
        ));
        let (reader, mut writer) = client.unwrap().into_split();
        let mut hello = serde_json::to_vec(&Request::Hello {
            version: VERSION,
            timeout_profile: None,
        })
        .unwrap();
        hello.push(b'\n');
        writer.write_all(&hello).await.unwrap();
        let mut lines = FramedRead::new(reader, LinesCodec::new());
        let reply = lines.next().await.unwrap().unwrap();
        assert!(matches!(
            serde_json::from_str(&reply).unwrap(),
            Response::Hello { .. }
        ));
        // Keep the sequential RPC suspended inside the daemon's admission fence until cancellation.
        let _file_gate = service.file_admission.write().await;
        let mut frame = serde_json::to_vec(&Request::ClearMessageQueue {
            session_id: "unused".into(),
        })
        .unwrap();
        frame.push(b'\n');
        writer.write_all(&frame).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while service.lifecycle.draining.try_write().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(listener);
        assert!(matches!(
            ep.try_lock_server(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(service.lifecycle.draining.try_write().is_ok());
        assert_eq!(Arc::strong_count(&service.lifecycle), owners);
        let _lock = ep.try_lock_server().unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn source_and_message_previews_exclude_managed_recovery() {
        let state = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let service = service(state.path());
        let project = db(&service.database, |d| d.add_project(root.path())).unwrap();
        let (volume, file_id) = latte_work_platform::fs::directory_identity(root.path()).unwrap();
        let (_guard, record) = managed_recovery::prepare_store(
            &service.database,
            root.path(),
            latte_work_platform::fs::project::FileIdentity { volume, file_id },
        )
        .unwrap();
        let file = record.namespace_path.join("owner.json");
        assert!(file.is_file());
        let path = file.to_str().unwrap().to_owned();
        for request in [
            Request::PreviewSource {
                project_id: project.id.clone(),
                session_id: None,
                path: path.clone(),
                offset: 0,
            },
            Request::PreviewMessageImage {
                project_id: project.id,
                path,
                offset: 0,
            },
        ] {
            let err = dispatch(&service, request, &mut Default::default())
                .await
                .unwrap_err();
            assert!(
                err.to_string().to_lowercase().contains("managed undo"),
                "{err:#}"
            );
        }
    }

    fn unsupported(request_id: &str, session_id: &str) -> Request {
        Request::Send {
            session_id: session_id.into(), request_id: request_id.into(), text: "once".into(),
            model: None, effort: Some(continue_protocol::Effort::High), permission_mode: None,
            provider: Some(serde_json::from_value(serde_json::json!({"kind":"snapshot","snapshot":{"provider":{"id":"fixture","name":"Fixture","protocol":"openai_responses","base_url":"http://localhost:8000/v1","model":"custom-codex","auth":"bearer","has_credential":true},"credential":"not-a-real-credential"}})).unwrap()),
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn native_model_environment_rejects_windows_case_aliases_before_any_probe() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(directory.path());
        let environment =
            continue_protocol::AgentEnvironment(std::collections::BTreeMap::from([(
                "hOmE".into(),
                "unsafe".into(),
            )]));
        assert!(
            dispatch(
                &service,
                Request::ModelsForProvider {
                    agent: "codex".into(),
                    model: None,
                    project_id: None,
                    provider: None,
                    environment
                },
                &mut upgrade::ConnectionClaims::default()
            )
            .await
            .is_err()
        );
    }
    async fn decoded_send_is_owned_before_gate(lifecycle: bool) {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let session = db(&service.database, |store| {
            let project = store.add_project(root.path())?;
            store.create_session(project.id, "codex".into())
        })
        .unwrap();
        let endpoint = Endpoint::prepare(root.path()).unwrap();
        let listener = endpoint.bind().await.unwrap();
        let (server_socket, socket) =
            tokio::join!(listener.accept(), endpoint.connect(Duration::from_secs(2)));
        let (server_socket, socket) = (server_socket.unwrap(), socket.unwrap());
        let server = tokio::spawn(connection(server_socket, service.clone()));
        let (reader, mut writer) = socket.into_split();
        let mut responses = FramedRead::new(reader, LinesCodec::new());
        writer
            .write_all(
                format!(
                    "{}\n",
                    serde_json::to_string(&Request::Hello {
                        version: VERSION,
                        timeout_profile: None
                    })
                    .unwrap()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        responses.next().await.unwrap().unwrap();
        let draining = if lifecycle {
            Some(service.lifecycle.draining.write().await)
        } else {
            None
        };
        let file_gate = if lifecycle {
            None
        } else {
            Some(service.file_admission.write().await)
        };
        let request = Request::Send {
            session_id: session.id.clone(),
            request_id: "gate-held".into(),
            text: "once".into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(continue_protocol::TurnProvider::Cli),
        };
        writer
            .write_all(format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while admission::active(&service.database, "gate-held") != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("decoded Send must reserve before waiting on the gate");
        let later = admission::Guard::reserve(&service.database, "gate-held").unwrap();
        let error = runtime::reject_send(&later, "gate-held", "明确前置拒绝".into());
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "older decoded continuation still exists"
        );
        drop(later);
        drop(draining);
        drop(file_gate);
        let response = tokio::time::timeout(Duration::from_secs(10), responses.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: Response = serde_json::from_str(&response).unwrap();
        assert!(
            matches!(&response, Response::Accepted { duplicate: false }),
            "{response:?}"
        );
        assert!(
            !db(&service.database, |store| store
                .request_identity_absent("gate-held"))
            .unwrap()
        );
        runtime::close(&service.database, &service.runs, &session.id, false)
            .await
            .unwrap();
        drop(writer);
        drop(responses);
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn decoded_send_attempt_is_owned_before_lifecycle_gate() {
        decoded_send_is_owned_before_gate(true).await;
    }
    #[tokio::test]
    async fn decoded_send_attempt_is_owned_before_file_admission_gate() {
        decoded_send_is_owned_before_gate(false).await;
    }

    fn missing_native_model(session: &str, request: &str) -> Request {
        Request::Send {
            session_id: session.into(),
            request_id: request.into(),
            text: "never execute".into(),
            model: Some("missing-model".into()),
            effort: None,
            permission_mode: None,
            provider: Some(continue_protocol::TurnProvider::Cli),
        }
    }

    async fn model_rejection(service: &Service, root: &Path, request: &str) -> anyhow::Error {
        let session = db(&service.database, |store| {
            let project = store.add_project(root)?;
            store.create_session(project.id, "codex".into())
        })
        .unwrap();
        std::fs::write(root.join("codex-catalog.json"), r#"["codex-test"]"#).unwrap();
        let trace = root.join("codex-catalog-reads");
        let reads = || std::fs::read_to_string(&trace).unwrap().lines().count();
        let before = if trace.exists() { reads() } else { 0 };
        let error = dispatch(
            service,
            missing_native_model(&session.id, request),
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(reads(), before + 1, "real resolver metadata probe must run");
        assert!(!root.join("codex-inputs").exists());
        assert!(!root.join("codex-opens").exists());
        error
    }

    async fn provider_model_rejection(
        service: &Service,
        root: &Path,
        request: &str,
    ) -> anyhow::Error {
        let session = db(&service.database, |store| {
            let project = store.add_project(root)?;
            store.create_session(project.id, "codex".into())
        })
        .unwrap();
        let mut send = unsupported(request, &session.id);
        if let Request::Send { model, effort, .. } = &mut send {
            *model = Some("removed-app-model".into());
            *effort = None;
        }
        let error = dispatch(service, send, &mut upgrade::ConnectionClaims::default())
            .await
            .unwrap_err();
        assert!(!root.join("codex-inputs").exists());
        assert!(!root.join("codex-opens").exists());
        error
    }

    #[tokio::test]
    async fn provider_model_rejection_requires_sole_guard_not_old_same_id_continuation() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let older = admission::Guard::reserve(&service.database, "same-provider-model-id").unwrap();
        let error = provider_model_rejection(&service, root.path(), "same-provider-model-id").await;
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "older continuation may still admit"
        );
        assert!(
            error
                .to_string()
                .contains("模型不在当前 Provider 的可选列表中")
        );
        assert!(
            db(&service.database, |store| store
                .request_identity_absent("same-provider-model-id"))
            .unwrap()
        );
        assert_eq!(
            admission::active(&service.database, "same-provider-model-id"),
            1
        );
        drop(older);
        let error = provider_model_rejection(&service, root.path(), "same-provider-model-id").await;
        assert!(
            error.is::<runtime::SendNotAdmitted>(),
            "sole guard and both ledgers absent: {error:#}"
        );
        assert_eq!(
            admission::active(&service.database, "same-provider-model-id"),
            0
        );
    }

    #[tokio::test]
    async fn provider_model_rejection_stays_generic_when_queue_ledger_read_fails() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        rusqlite::Connection::open(root.path().join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE message_queue")
            .unwrap();
        let error =
            provider_model_rejection(&service, root.path(), "broken-provider-model-ledger").await;
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "DB failure is not absence"
        );
        assert!(
            error.to_string().contains("无法核实消息准入状态"),
            "{error:#}"
        );
        assert!(
            db(&service.database, |store| store
                .request_identity_absent("broken-provider-model-ledger"))
            .is_err()
        );
        assert_eq!(
            admission::active(&service.database, "broken-provider-model-ledger"),
            0
        );
    }

    #[tokio::test]
    async fn native_model_rejection_requires_sole_guard_not_old_same_id_continuation() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let older = admission::Guard::reserve(&service.database, "same-model-id").unwrap();
        let error = model_rejection(&service, root.path(), "same-model-id").await;
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "older continuation may still admit"
        );
        assert!(
            db(&service.database, |store| store
                .request_identity_absent("same-model-id"))
            .unwrap()
        );
        assert_eq!(admission::active(&service.database, "same-model-id"), 1);
        drop(older);
        let error = model_rejection(&service, root.path(), "same-model-id").await;
        assert!(
            error.is::<runtime::SendNotAdmitted>(),
            "sole guard and both ledgers absent: {error:#}"
        );
    }

    #[tokio::test]
    async fn native_model_rejection_stays_generic_when_queue_ledger_read_fails() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        // Send's early dedup reads requests only; break the other ledger so
        // native validation still runs but the final absence proof cannot pass.
        rusqlite::Connection::open(root.path().join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE message_queue")
            .unwrap();
        let error = model_rejection(&service, root.path(), "broken-model-ledger").await;
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "DB failure is not absence"
        );
        assert!(
            error.to_string().contains("无法核实消息准入状态"),
            "ledger proof failure must remain generic/unknown: {error:#}"
        );
        assert!(
            db(&service.database, |store| store
                .request_identity_absent("broken-model-ledger"))
            .is_err()
        );
        assert_eq!(
            admission::active(&service.database, "broken-model-ledger"),
            0
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unsupported_prevalidation_does_not_prove_absence_with_an_older_timed_out_control() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let session = db(&service.database, |store| {
            let project = store.add_project(root.path())?;
            store.create_session(project.id, "codex".into())
        })
        .unwrap();
        let (control, mut receive) = tokio::sync::mpsc::channel(1);
        service.runs.lock().unwrap().insert(
            session.id.clone(),
            runtime::Run {
                control,
                safe_to_close: Arc::default(),
                session_open: Arc::default(),
                last_client_poll: Arc::default(),
                snapshot_cancel: Arc::default(),
            },
        );
        let config = service
            .providers
            .lock()
            .unwrap()
            .turn_config("codex", None, Some(continue_protocol::TurnProvider::Cli))
            .unwrap();
        let error = runtime::submit(
            service.database.clone(),
            service.runs.clone(),
            "/missing/cli".into(),
            session.clone(),
            root.path().to_string_lossy().into_owned(),
            runtime::SendTurn {
                request_id: "old-control".into(),
                text: "once".into(),
                model: None,
                fingerprint: None,
                config,
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(error.is::<runtime::AdmissionUnknown>());
        let error = dispatch(
            &service,
            unsupported("old-control", &session.id),
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap_err();
        assert!(
            !error.is::<runtime::SendNotAdmitted>(),
            "old decoded attempt can still admit: {error:#}"
        );
        let Control::Send {
            turn,
            admission,
            reply,
            ..
        } = receive.recv().await.unwrap()
        else {
            panic!("send")
        };
        assert!(reply.is_closed());
        assert_eq!(
            crate::admission::active(&service.database, "old-control"),
            1
        );
        assert!(
            db(&service.database, |store| store.begin(
                &session.id,
                &turn.request_id,
                &turn.text,
                None,
                None,
                None,
                None
            ))
            .unwrap()
        );
        drop(admission);
        assert_eq!(
            crate::admission::active(&service.database, "old-control"),
            0
        );
    }

    #[tokio::test]
    async fn queue_mutations_serialize_with_project_path_updates_and_leave_idle_actor_closable() {
        #[derive(Clone, Copy)]
        enum Variant {
            Take,
            Reorder,
            Edit,
            Cancel,
            Clear,
        }

        let enqueue_paused = |service: &Service, session_id: &str, ids: &[&str]| {
            let config = service
                .providers
                .lock()
                .unwrap()
                .turn_config("codex", None, Some(continue_protocol::TurnProvider::Cli))
                .unwrap();
            let fingerprint =
                providers::turn_fingerprint(Some(&continue_protocol::TurnProvider::Cli)).unwrap();
            db(&service.database, |store| {
                for &id in ids {
                    store.enqueue(
                        session_id,
                        &runtime::SendTurn {
                            request_id: id.into(),
                            text: format!("queued {id}"),
                            model: None,
                            fingerprint: fingerprint.clone(),
                            config: config.clone(),
                        },
                    )?;
                }
                store.pause_queue(session_id, Some("paused for test"))?;
                Ok(())
            })
            .unwrap();
        };

        let build_request =
            |variant: Variant, session_id: &str, first: &str, second: &str| match variant {
                Variant::Take => Request::TakeQueuedMessage {
                    session_id: session_id.into(),
                    request_id: first.into(),
                    revision: 0,
                },
                Variant::Reorder => Request::ReorderMessageQueue {
                    session_id: session_id.into(),
                    expected: vec![first.into(), second.into()],
                    order: vec![second.into(), first.into()],
                },
                Variant::Edit => Request::EditQueuedMessage {
                    session_id: session_id.into(),
                    request_id: first.into(),
                    revision: 0,
                    text: "edited".into(),
                },
                Variant::Cancel => Request::CancelQueuedMessage {
                    session_id: session_id.into(),
                    request_id: first.into(),
                    revision: 0,
                },
                Variant::Clear => Request::ClearMessageQueue {
                    session_id: session_id.into(),
                },
            };

        for variant in [
            Variant::Take,
            Variant::Reorder,
            Variant::Edit,
            Variant::Cancel,
            Variant::Clear,
        ] {
            // 1. Forward interleaving: UpdateProject holds exclusive file_admission while closing
            // an idle session; a concurrent queue mutation on another session must wait and must
            // not spawn an actor bound to the old directory.
            let root = tempfile::tempdir().unwrap();
            let dir_a = root.path().join("dir-a");
            let dir_b = root.path().join("dir-b");
            let dir_c = root.path().join("dir-c");
            std::fs::create_dir_all(&dir_a).unwrap();
            std::fs::create_dir_all(&dir_b).unwrap();
            std::fs::create_dir_all(&dir_c).unwrap();
            let service = Arc::new(service(root.path()));
            let (project, gate_session, target_session, reverse_session) =
                db(&service.database, |store| {
                    let project = store.add_project(&dir_a)?;
                    let gate = store.create_session(project.id.clone(), "codex".into())?;
                    let target = store.create_session(project.id.clone(), "codex".into())?;
                    let reverse = store.create_session(project.id.clone(), "codex".into())?;
                    Ok((project, gate, target, reverse))
                })
                .unwrap();
            enqueue_paused(&service, &target_session.id, &["q1", "q2"]);
            enqueue_paused(&service, &reverse_session.id, &["r1", "r2"]);

            let (gate_control, mut gate_rx) = tokio::sync::mpsc::channel(1);
            service.runs.lock().unwrap().insert(
                gate_session.id.clone(),
                runtime::Run {
                    control: gate_control,
                    safe_to_close: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                    session_open: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                    last_client_poll: Arc::default(),
                    snapshot_cancel: Arc::default(),
                },
            );

            let update_service = service.clone();
            let project_id = project.id.clone();
            let dir_b_str = dir_b.to_string_lossy().into_owned();
            let update_task = tokio::spawn(async move {
                dispatch(
                    &update_service,
                    Request::UpdateProject {
                        project_id,
                        name: "Moved".into(),
                        path: dir_b_str,
                    },
                    &mut upgrade::ConnectionClaims::default(),
                )
                .await
            });

            let Control::Cancel {
                only_if_idle: true,
                reply: gate_reply,
            } = gate_rx.recv().await.unwrap()
            else {
                panic!("expected UpdateProject to pause on idle gate session close");
            };

            let queue_service = service.clone();
            let queue_request = build_request(variant, &target_session.id, "q1", "q2");
            let queue_task = tokio::spawn(async move {
                dispatch(
                    &queue_service,
                    queue_request,
                    &mut upgrade::ConnectionClaims::default(),
                )
                .await
            });
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            assert!(
                !queue_task.is_finished(),
                "queue mutation bypassed file_admission while UpdateProject was in progress"
            );

            drop(gate_rx);
            service.runs.lock().unwrap().remove(&gate_session.id);
            gate_reply.unwrap().send(Ok(())).unwrap();

            assert!(matches!(
                update_task.await.unwrap().unwrap(),
                Response::ProjectUpdated { .. }
            ));
            queue_task.await.unwrap().unwrap();

            // Opening the session directly reuses the actor spawned by the queue mutation;
            // its real subprocess cwd must be dir_b, never the stale dir_a.
            dispatch(
                &service,
                Request::OpenAgentSession {
                    session_id: target_session.id.clone(),
                    provider: Some(continue_protocol::TurnProvider::Cli),
                },
                &mut upgrade::ConnectionClaims::default(),
            )
            .await
            .unwrap();
            assert!(!dir_a.join("codex-opens").exists());
            assert!(dir_b.join("codex-opens").exists());

            dispatch(
                &service,
                Request::CloseAgentSession {
                    session_id: target_session.id.clone(),
                    only_if_idle: Some(false),
                },
                &mut upgrade::ConnectionClaims::default(),
            )
            .await
            .unwrap();

            // 2. Reverse interleaving: immediately after a fresh queue mutation spawns an actor
            // and returns, safe_to_close is already synchronized so an immediate UpdateProject
            // succeeds without falsely rejecting the paused/empty session as busy.
            dispatch(
                &service,
                build_request(variant, &reverse_session.id, "r1", "r2"),
                &mut upgrade::ConnectionClaims::default(),
            )
            .await
            .unwrap();
            let dir_c_str = dir_c.to_string_lossy().into_owned();
            assert!(matches!(
                dispatch(
                    &service,
                    Request::UpdateProject {
                        project_id: project.id.clone(),
                        name: "MovedAgain".into(),
                        path: dir_c_str,
                    },
                    &mut upgrade::ConnectionClaims::default(),
                )
                .await
                .unwrap(),
                Response::ProjectUpdated { .. }
            ));

            dispatch(
                &service,
                Request::OpenAgentSession {
                    session_id: reverse_session.id.clone(),
                    provider: Some(continue_protocol::TurnProvider::Cli),
                },
                &mut upgrade::ConnectionClaims::default(),
            )
            .await
            .unwrap();
            assert!(dir_c.join("codex-opens").exists());

            dispatch(
                &service,
                Request::CloseAgentSession {
                    session_id: reverse_session.id.clone(),
                    only_if_idle: Some(false),
                },
                &mut upgrade::ConnectionClaims::default(),
            )
            .await
            .unwrap();
        }
    }
}

#[cfg(test)]
mod skill_admission_tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn cursor_native_model_route_never_probes_traex_or_a_real_agent() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let binary = dir.join("cursor-fixture");
        std::fs::write(&binary, "#!/bin/sh\n[ \"$#\" = 1 ] && [ \"$1\" = models ] || exit 77\nprintf 'Available models\\nfixture-native - Native High 1M (default)\\n'\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let opened_store = store::Store::open(&dir.join("state.sqlite")).unwrap();
        let read_pool = opened_store.open_read_pool(2).unwrap();
        let state_hub = opened_store.state_hub();
        let service = Service {
            attachments: Arc::new(Mutex::new(attachments::Attachments::new(dir).unwrap())),
            skills: Arc::new(skills::Skills::new(dir).unwrap()),
            skill_worker: skill_worker::Worker::new(),
            lifecycle: Arc::new(upgrade::Lifecycle::new().unwrap()),
            terminals: Arc::new(Mutex::new(terminal::Terminals::default())),
            database: Arc::new(Mutex::new(opened_store)),
            read_pool,
            state_hub,
            runs: Arc::new(Mutex::new(HashMap::new())),
            title_refresh: Arc::new(Mutex::new(runtime::TitleRefreshCache::default())),
            command_skill_paths: Arc::new(Mutex::new(CommandSkillCache::default())),
            command_probes: Arc::new(tokio::sync::Semaphore::new(2)),
            admission_probes: Arc::new(tokio::sync::Semaphore::new(4)),
            probe_cache: Arc::default(),
            file_admission: Arc::new(tokio::sync::RwLock::new(())),
            agents: Arc::new(tokio::sync::OnceCell::from(vec![(
                binary.to_string_lossy().into_owned(),
                AgentInfo {
                    id: "cursor".into(),
                    name: "Fixture".into(),
                    available: true,
                    provider_protocols: vec![],
                    detail: "fixture".into(),
                },
            )])),
            server_id: "fixture".into(),
            providers: Arc::new(Mutex::new(providers::ProviderStore::open(dir).unwrap())),
            peer_hub: peer_sessions::PeerHub::default(),
        };
        let mut config = service
            .providers
            .lock()
            .unwrap()
            .turn_config(
                "cursor",
                Some("fixture-native"),
                Some(continue_protocol::TurnProvider::Cli),
            )
            .unwrap();
        service
            .resolve_native_model("cursor", dir.to_str().unwrap(), &mut config)
            .await
            .unwrap();
        assert!(config.traex_model.is_none());
        config.model = Some("unreported-model".into());
        assert!(
            service
                .resolve_native_model("cursor", dir.to_str().unwrap(), &mut config)
                .await
                .is_err()
        );
        config.model = None;
        config.effort = Some(continue_protocol::Effort::High);
        assert!(
            service
                .resolve_native_model("cursor", dir.to_str().unwrap(), &mut config)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn busy_skill_worker_keeps_agent_probe_capacity_available() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let opened_store = store::Store::open(&dir.join("state.sqlite")).unwrap();
        let read_pool = opened_store.open_read_pool(2).unwrap();
        let state_hub = opened_store.state_hub();
        let service = Service {
            attachments: Arc::new(Mutex::new(attachments::Attachments::new(dir).unwrap())),
            skills: Arc::new(skills::Skills::new(dir).unwrap()),
            skill_worker: skill_worker::Worker::new(),
            lifecycle: Arc::new(upgrade::Lifecycle::new().unwrap()),
            terminals: Arc::new(Mutex::new(terminal::Terminals::default())),
            database: Arc::new(Mutex::new(opened_store)),
            read_pool,
            state_hub,
            runs: Arc::new(Mutex::new(HashMap::new())),
            title_refresh: Arc::new(Mutex::new(runtime::TitleRefreshCache::default())),
            command_skill_paths: Arc::new(Mutex::new(CommandSkillCache::default())),
            command_probes: Arc::new(tokio::sync::Semaphore::new(2)),
            admission_probes: Arc::new(tokio::sync::Semaphore::new(4)),
            probe_cache: Arc::default(),
            file_admission: Arc::new(tokio::sync::RwLock::new(())),
            agents: Arc::new(tokio::sync::OnceCell::from(vec![(
                test_fixture_binary(dir, "claude.py"),
                AgentInfo {
                    id: "claude".into(),
                    name: "Fixture".into(),
                    available: true,
                    provider_protocols: vec![],
                    detail: "fixture".into(),
                },
            )])),
            server_id: "fixture".into(),
            providers: Arc::new(Mutex::new(providers::ProviderStore::open(dir).unwrap())),
            peer_hub: peer_sessions::PeerHub::default(),
        };
        let (started, start) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let worker = service.skill_worker.clone();
        let job = tokio::spawn(async move {
            worker
                .run(move |_| {
                    started.send(()).unwrap();
                    let _ = wait.blocking_recv();
                    Ok(())
                })
                .await
        });
        start.await.unwrap();
        assert!(
            dispatch(
                &service,
                Request::Skills { project_id: None },
                &mut upgrade::ConnectionClaims::default()
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("仍在进行")
        );
        let _other_probe = service.command_probes.try_acquire().unwrap();
        assert!(
            matches!(dispatch(&service,Request::AgentPermissions{agent:"claude".into()}, &mut upgrade::ConnectionClaims::default()).await.unwrap(),Response::AgentPermissions{modes}if !modes.is_empty())
        );
        release.send(()).unwrap();
        job.await.unwrap().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn default_state_dir_lives_under_latte_continue_data_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let target = host_paths::state_under_home(home.path()).unwrap();
        assert_eq!(
            target,
            home.path()
                .canonicalize()
                .unwrap()
                .join(".latte/continue/data")
        );
        let prepared = prepare_dir(&target).unwrap();
        assert_eq!(prepared, target.canonicalize().unwrap());
        for dir in [home.path().join(".latte/continue"), prepared.clone()] {
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let link = home.path().join(".latte/continue-link");
        std::os::unix::fs::symlink(&prepared, &link).unwrap();
        assert!(prepare_dir(&link).is_err());
    }

    async fn stream_pair(dir: &Path) -> (Stream, Stream) {
        let leaf = dir.join(format!(
            "p{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let root = latte_work_platform::fs::PrivateDir::prepare(&leaf).unwrap();
        let endpoint = Endpoint::prepare(root.path()).unwrap();
        let listener = endpoint.bind().await.unwrap();
        let (client, server) =
            tokio::join!(endpoint.connect(Duration::from_secs(3)), listener.accept());
        (client.unwrap(), server.unwrap())
    }
    fn build_fixture_service(dir: &Path) -> Service {
        let store = store::Store::open(&dir.join("state.sqlite")).unwrap();
        let read_pool = store.open_read_pool(2).unwrap();
        let state_hub = store.state_hub();
        Service {
            attachments: Arc::new(Mutex::new(attachments::Attachments::new(dir).unwrap())),
            skills: Arc::new(skills::Skills::new(dir).unwrap()),
            skill_worker: skill_worker::Worker::new(),
            lifecycle: Arc::new(upgrade::Lifecycle::new().unwrap()),
            terminals: Arc::new(Mutex::new(terminal::Terminals::default())),
            database: Arc::new(Mutex::new(store)),
            read_pool,
            state_hub,
            runs: Arc::new(Mutex::new(HashMap::new())),
            title_refresh: Arc::new(Mutex::new(runtime::TitleRefreshCache::default())),
            command_skill_paths: Arc::new(Mutex::new(CommandSkillCache::default())),
            command_probes: Arc::new(tokio::sync::Semaphore::new(2)),
            admission_probes: Arc::new(tokio::sync::Semaphore::new(4)),
            probe_cache: Arc::default(),
            file_admission: Arc::new(tokio::sync::RwLock::new(())),
            agents: Arc::new(tokio::sync::OnceCell::from(vec![(
                test_fixture_binary(dir, "claude.py"),
                AgentInfo {
                    id: "claude".into(),
                    name: "Fixture".into(),
                    available: true,
                    provider_protocols: vec![],
                    detail: "fixture".into(),
                },
            )])),
            server_id: "fixture".into(),
            providers: Arc::new(Mutex::new(providers::ProviderStore::open(dir).unwrap())),
            peer_hub: peer_sessions::PeerHub::default(),
        }
    }

    #[tokio::test]
    async fn peer_notice_aborts_without_first_write_after_budget_timeout_or_socket_disconnect() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let service = build_fixture_service(dir);
        let (target_id, caller_id) = db(&service.database, |d| {
            let proj = d.add_project(dir)?;
            let target = d.create_session(proj.id.clone(), "claude".into())?;
            let caller = d.create_session(proj.id, "claude".into())?;
            Ok((target.id, caller.id))
        })
        .unwrap();
        let caller = continue_protocol::PeerSessionCaller {
            host_id: "devbox".into(),
            host_name: "Devbox".into(),
            session_id: caller_id.clone(),
            title: "Origin".into(),
            hop: 0,
        };

        // 1. Hold SQLite write lock (`BEGIN IMMEDIATE`) past `start_budget_ms` (60ms vs 220ms lock):
        //    caller receives timeout error and target NEVER writes Notice after lock releases!
        let db_path = dir.join("state.sqlite");
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let lock_thread = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.blocking_recv();
            conn.execute_batch("ROLLBACK;").unwrap();
        });
        locked_rx.await.unwrap();

        let (mut client_a, server_a) = stream_pair(dir).await;
        let svc_a = service.clone();
        let server_task_a = tokio::spawn(async move { connection(server_a, svc_a).await });
        let hello = serde_json::to_vec(&Request::Hello {
            version: VERSION,
            timeout_profile: None,
        })
        .unwrap();
        client_a.write_all(&hello).await.unwrap();
        client_a.write_all(b"\n").await.unwrap();
        let notice_req_a = serde_json::to_vec(&Request::DeliverPeerSessionNotice {
            session_id: target_id.clone(),
            caller: caller.clone(),
            text: "late-after-budget".into(),
            notice_id: None,
            start_budget_ms: Some(60),
            sent_offset_ms: None,
        })
        .unwrap();
        client_a.write_all(&notice_req_a).await.unwrap();
        client_a.write_all(b"\n").await.unwrap();
        client_a.flush().await.unwrap();

        let (read_a, write_a) = client_a.into_split();
        let mut lines_a = FramedRead::new(read_a, LinesCodec::new_with_max_length(MAX_FRAME));
        let _hello_resp: Response =
            serde_json::from_str(&lines_a.next().await.unwrap().unwrap()).unwrap();
        let resp_a: Response = tokio::time::timeout(Duration::from_millis(500), lines_a.next())
            .await
            .expect("budget-bounded notice must return promptly without waiting 5s busy_timeout")
            .unwrap()
            .map(|line| serde_json::from_str(&line).unwrap())
            .unwrap();
        assert!(
            matches!(resp_a, Response::Error { ref message, .. } if message.contains("超时")),
            "expected timeout error, got: {resp_a:?}"
        );
        tokio::time::sleep(Duration::from_millis(180)).await;
        release_tx.send(()).unwrap();
        lock_thread.join().unwrap();
        drop(write_a);
        drop(lines_a);
        let _ = server_task_a.await;

        let (events_after_a, grant_ok_a) = db(&service.database, |d| {
            let (evs, _) = d.events(&target_id, 0.0)?;
            let grants = peer_sessions::authorized_grants(d, "local", "本机", &target_id)?;
            let has_grant = grants.iter().any(|(_, sid)| sid == &caller_id);
            Ok((evs.len(), has_grant))
        })
        .unwrap();
        assert_eq!(
            events_after_a, 0,
            "target must not write notice after start_budget_ms expired"
        );
        assert!(
            !grant_ok_a,
            "target must not persist inbound grant after timed-out notice"
        );

        // 2. Hold SQLite write lock with `start_budget_ms: None`, and have the Unix-socket caller
        //    time out and drop its socket at 60ms before the SQLite lock releases at 200ms!
        let db_path_b = dir.join("state.sqlite");
        let (locked_tx_b, locked_rx_b) = tokio::sync::oneshot::channel();
        let (release_tx_b, release_rx_b) = tokio::sync::oneshot::channel();
        let lock_thread_b = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db_path_b).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            locked_tx_b.send(()).unwrap();
            let _ = release_rx_b.blocking_recv();
            conn.execute_batch("ROLLBACK;").unwrap();
        });
        locked_rx_b.await.unwrap();

        let (mut client_b, server_b) = stream_pair(dir).await;
        let svc_b = service.clone();
        let server_task_b = tokio::spawn(async move { connection(server_b, svc_b).await });
        client_b.write_all(&hello).await.unwrap();
        client_b.write_all(b"\n").await.unwrap();
        let notice_req_b = serde_json::to_vec(&Request::DeliverPeerSessionNotice {
            session_id: target_id.clone(),
            caller: caller.clone(),
            text: "late-after-socket-drop".into(),
            notice_id: None,
            start_budget_ms: None,
            sent_offset_ms: None,
        })
        .unwrap();
        client_b.write_all(&notice_req_b).await.unwrap();
        client_b.write_all(b"\n").await.unwrap();
        client_b.flush().await.unwrap();

        // Wait briefly so server enters BEGIN IMMEDIATE wait, then drop client socket (caller timeout)!
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(client_b);
        tokio::time::sleep(Duration::from_millis(80)).await;
        release_tx_b.send(()).unwrap();
        lock_thread_b.join().unwrap();
        let _ = server_task_b.await;

        let events_after_b = db(&service.database, |d| {
            Ok(d.events(&target_id, 0.0)?.0.len())
        })
        .unwrap();
        assert_eq!(
            events_after_b, 0,
            "target must roll back and never commit notice when caller socket closed on timeout"
        );

        // 3. Half-closed (`SHUT_WR`) caller that is still reading its response MUST succeed!
        let (mut client_c, server_c) = stream_pair(dir).await;
        let svc_c = service.clone();
        let server_task_c = tokio::spawn(async move { connection(server_c, svc_c).await });
        client_c.write_all(&hello).await.unwrap();
        client_c.write_all(b"\n").await.unwrap();
        let notice_req_c = serde_json::to_vec(&Request::DeliverPeerSessionNotice {
            session_id: target_id.clone(),
            caller,
            text: "valid-half-closed-notice".into(),
            notice_id: None,
            start_budget_ms: Some(2_000),
            sent_offset_ms: None,
        })
        .unwrap();
        client_c.write_all(&notice_req_c).await.unwrap();
        client_c.write_all(b"\n").await.unwrap();
        client_c.shutdown().await.unwrap();
        let mut lines_c = FramedRead::new(client_c, LinesCodec::new_with_max_length(MAX_FRAME));
        let _hello_c: Response =
            serde_json::from_str(&lines_c.next().await.unwrap().unwrap()).unwrap();
        let resp_c: Response =
            serde_json::from_str(&lines_c.next().await.unwrap().unwrap()).unwrap();
        assert!(matches!(resp_c, Response::PeerSessionDelivered { .. }));
        drop(lines_c);
        let _ = tokio::time::timeout(Duration::from_secs(4), server_task_c)
            .await
            .unwrap();
        let events_after_c = db(&service.database, |d| {
            Ok(d.events(&target_id, 0.0)?.0.len())
        })
        .unwrap();
        assert_eq!(events_after_c, 1);
    }

    #[tokio::test]
    async fn rejected_peer_send_preserves_concurrent_event_return_grant_and_cleans_isolated_failure()
     {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let service = build_fixture_service(dir);
        let (target_id, caller_id) = db(&service.database, |d| {
            let proj = d.add_project(dir)?;
            let mut target = d.create_session(proj.id.clone(), "claude".into())?;
            // Force `SendQueued` to reject deterministically with `SendNotAdmitted`!
            target.permission_mode = Some("unsupported-mode-for-test".into());
            d.save(&target)?;
            let caller = d.create_session(proj.id, "claude".into())?;
            Ok((target.id, caller.id))
        })
        .unwrap();
        let caller = continue_protocol::PeerSessionCaller {
            host_id: "devbox".into(),
            host_name: "Devbox".into(),
            session_id: caller_id.clone(),
            title: "Peer Caller".into(),
            hop: 0,
        };
        let liveness = peer_sessions::CallerLiveness::none();

        // 1. Isolated rejected `send` with no prior or concurrent grant must roll back cleanly.
        let err_isolated = deliver_local_peer_message(
            &service,
            target_id.clone(),
            "rej-send-isolated".into(),
            caller.clone(),
            "hello".into(),
            Some(continue_protocol::TurnProvider::Cli),
            (None, None, &liveness),
        )
        .await
        .unwrap_err();
        assert!(
            err_isolated.is::<runtime::SendNotAdmitted>(),
            "{err_isolated:#}"
        );
        assert!(
            peer_sessions::require_session_grant(
                &service.database,
                &service.peer_hub,
                Some(&target_id),
                Some("devbox"),
                &caller_id,
            )
            .is_err(),
            "isolated rejected send must not leave behind a return grant"
        );

        // 2. Simulate an in-flight `send` that recorded its provisional grant before a concurrent
        //    `event` (`deliver_local_notice`) succeeded, followed by the `send` rejecting with
        //    `SendNotAdmitted`!
        let redactor = peer_sessions::host_redactor(&service.providers);
        db(&service.database, |d| {
            peer_sessions::record_provisional_inbound_grant(d, &target_id, &caller)?;
            // Concurrent `event` succeeds while `send` #1 is in flight!
            peer_sessions::deliver_local_notice(
                d,
                &redactor,
                "local",
                &target_id,
                &caller,
                "concurrent event notice",
                false,
            )?;
            // Now `send` #1 rejects with SendNotAdmitted and rolls back its provisional grant!
            peer_sessions::rollback_provisional_inbound_grant(d, &target_id, &caller)
        })
        .unwrap();

        // Also run a full end-to-end rejected `deliver_local_peer_message` AFTER `event` succeeded!
        let err_after_event = deliver_local_peer_message(
            &service,
            target_id.clone(),
            "rej-send-after-event".into(),
            caller.clone(),
            "second rejected send".into(),
            Some(continue_protocol::TurnProvider::Cli),
            (None, None, &liveness),
        )
        .await
        .unwrap_err();
        assert!(err_after_event.is::<runtime::SendNotAdmitted>());

        peer_sessions::require_session_grant(
            &service.database,
            &service.peer_hub,
            Some(&target_id),
            Some("devbox"),
            &caller_id,
        )
        .expect("return grant established by concurrent event must survive rejected send rollback");
        peer_sessions::require_session_grant(
            &service.database,
            &service.peer_hub,
            Some(&target_id),
            Some("Devbox"),
            &caller_id,
        )
        .expect("host_name return grant established by concurrent event must also survive");

        // 3. Pre-admission / pre-enqueue failures that return plain anyhow::Error (NOT
        //    SendNotAdmitted — e.g. unavailable Agent CLI binary or incompatible queued Provider)
        //    MUST ALSO roll back provisional inbound grants rather than confirming them!
        let (unavail_target_id, conflict_target_id, caller2_id) = db(&service.database, |d| {
            let proj = d.add_project(dir)?;
            let unavail = d.create_session(proj.id.clone(), "codex".into())?;
            let mut conflict = d.create_session(proj.id.clone(), "claude".into())?;
            conflict.status = continue_protocol::Status::Running;
            d.save(&conflict)?;
            d.enqueue(
                &conflict.id,
                &runtime::SendTurn {
                    request_id: "existing-q1".into(),
                    text: "queued with custom fingerprint".into(),
                    model: None,
                    fingerprint: Some("fp-other-provider".into()),
                    config: providers::LaunchConfig {
                        environment: Default::default(),
                        provider: None,
                        settings_dir: dir.to_path_buf(),
                        model: None,
                        traex_model: None,
                        effort: None,
                        permission_mode: None,
                    },
                },
            )?;
            let caller2 = d.create_session(proj.id, "claude".into())?;
            Ok((unavail.id, conflict.id, caller2.id))
        })
        .unwrap();
        let caller2 = continue_protocol::PeerSessionCaller {
            host_id: "devbox".into(),
            host_name: "Devbox".into(),
            session_id: caller2_id.clone(),
            title: "Caller Two".into(),
            hop: 0,
        };

        let err_missing_bin = deliver_local_peer_message(
            &service,
            unavail_target_id.clone(),
            "non-sna-missing-bin".into(),
            caller2.clone(),
            "hello".into(),
            Some(continue_protocol::TurnProvider::Cli),
            (None, None, &liveness),
        )
        .await
        .unwrap_err();
        assert!(!err_missing_bin.is::<runtime::SendNotAdmitted>());
        assert!(
            peer_sessions::require_session_grant(
                &service.database,
                &service.peer_hub,
                Some(&unavail_target_id),
                Some("devbox"),
                &caller2_id,
            )
            .is_err(),
            "missing-binary pre-admission failure must roll back provisional return grant"
        );

        let err_queue_conflict = deliver_local_peer_message(
            &service,
            conflict_target_id.clone(),
            "non-sna-queue-conflict".into(),
            caller2,
            "hello".into(),
            Some(continue_protocol::TurnProvider::Cli),
            (None, None, &liveness),
        )
        .await
        .unwrap_err();
        assert!(!err_queue_conflict.is::<runtime::SendNotAdmitted>());
        assert!(
            peer_sessions::require_session_grant(
                &service.database,
                &service.peer_hub,
                Some(&conflict_target_id),
                Some("devbox"),
                &caller2_id,
            )
            .is_err(),
            "queue-provider-mismatch failure before enqueue must roll back provisional return grant"
        );
    }

    #[tokio::test]
    async fn connection_tracked_flushes_server_upgrading_reply_before_releasing_in_flight_guard() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let service = build_fixture_service(dir);
        let session_id = db(&service.database, |d| {
            let proj = d.add_project(dir)?;
            Ok(d.create_session(proj.id, "claude".into())?.id)
        })
        .unwrap();
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let (mut client_stream, server_client_stream) = stream_pair(dir).await;
        let (upgrade_stream, server_upgrade_stream) = stream_pair(dir).await;
        let srv_client = tokio::spawn(connection_tracked(
            server_client_stream,
            service.clone(),
            in_flight.clone(),
        ));
        let srv_upgrade = tokio::spawn(connection_tracked(
            server_upgrade_stream,
            service.clone(),
            in_flight.clone(),
        ));

        let mut hello = serde_json::to_vec(&Request::Hello {
            version: VERSION,
            timeout_profile: None,
        })
        .unwrap();
        hello.push(b'\n');
        client_stream.write_all(&hello).await.unwrap();
        let (client_reader, mut client_writer) = client_stream.into_split();
        let mut client_lines =
            FramedRead::new(client_reader, LinesCodec::new_with_max_length(MAX_FRAME));
        let hello_resp: Response =
            serde_json::from_str(&client_lines.next().await.unwrap().unwrap()).unwrap();
        assert!(matches!(hello_resp, Response::Hello { .. }));

        // Hold `draining.write()` while prebuffering `Send` so `in_flight` is deterministically > 0,
        // then mark `*draining = true` (as `PrepareUpgrade` does when winning the race) and verify
        // `Send` flushes `Response::Error { code: "server_upgrading" }` before `in_flight` drops to 0.
        let mut drain_guard = service.lifecycle.draining.write().await;
        let mut send_req = serde_json::to_vec(&Request::Send {
            permission_mode: None,
            provider: None,
            session_id,
            request_id: "race-in-flight".into(),
            text: "hello".into(),
            model: None,
            effort: None,
        })
        .unwrap();
        send_req.push(b'\n');
        client_writer.write_all(&send_req).await.unwrap();
        let wait_prebuffer = tokio::time::Instant::now() + Duration::from_secs(2);
        while in_flight.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < wait_prebuffer);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(in_flight.load(std::sync::atomic::Ordering::SeqCst), 1);
        *drain_guard = true;
        drop(drain_guard);

        let drain_resp: Response =
            serde_json::from_str(&client_lines.next().await.unwrap().unwrap()).unwrap();
        assert!(
            matches!(&drain_resp, Response::Error { code, .. } if code == "server_upgrading"),
            "expected structured server_upgrading error, got {drain_resp:?}"
        );
        let flush_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while in_flight.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            assert!(tokio::time::Instant::now() < flush_deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Also verify `upgrade::Request` frames on `upgrade_stream` track and release `in_flight`
        // (using instance-local `ServerStatus` so parallel unit tests sharing process-global
        // `codex_jobs::registry()` cannot transiently veto `PrepareUpgrade`).
        let mut status_req = serde_json::to_vec(&upgrade::Request::ServerStatus).unwrap();
        status_req.push(b'\n');
        let (upg_reader, mut upg_writer) = upgrade_stream.into_split();
        let mut upg_lines = FramedRead::new(upg_reader, LinesCodec::new_with_max_length(MAX_FRAME));
        upg_writer.write_all(&status_req).await.unwrap();
        let upg_resp: upgrade::Response =
            serde_json::from_str(&upg_lines.next().await.unwrap().unwrap()).unwrap();
        assert!(matches!(
            upg_resp,
            upgrade::Response::ServerStatus { draining: true, .. }
        ));

        drop(client_writer);
        drop(client_lines);
        drop(upg_writer);
        drop(upg_lines);
        srv_client.await.unwrap().unwrap();
        srv_upgrade.await.unwrap().unwrap();
        assert_eq!(in_flight.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn incremental_sync_and_multiplexed_base64_round_trip() {
        use base64::Engine as _;
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let (project, s1) = db(&service.database, |store| {
            let project = store.add_project(root.path())?;
            let s1 = store.create_session(project.id.clone(), "codex".into())?;
            Ok((project, s1))
        })
        .unwrap();

        // 1. Initial baseline via SyncSessionStates (after_state_seq = 0 -> reset: true)
        let Response::SessionStates {
            server_id,
            state_seq: seq0,
            runtime_seq: rt0,
            reset: true,
            patches,
            upserts,
        } = dispatch(
            &service,
            Request::SyncSessionStates {
                server_id: service.server_id.clone(),
                after_state_seq: 0,
                after_runtime_seq: None,
                active_session_id: Some(s1.id.clone()),
                wait_ms: None,
            },
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap()
        else {
            panic!("expected initial SessionStates reset");
        };
        assert_eq!(server_id, service.server_id);
        assert!(patches.is_empty());
        assert_eq!(upserts.len(), 1);
        assert_eq!(upserts[0].session.id, s1.id);

        // 2. Unchanged watermark returns empty delta immediately in O(1)
        let Response::SessionStates {
            state_seq: seq_same,
            reset: false,
            patches: empty_p,
            upserts: empty_u,
            ..
        } = dispatch(
            &service,
            Request::SyncSessionStates {
                server_id: service.server_id.clone(),
                after_state_seq: seq0,
                after_runtime_seq: Some(rt0),
                active_session_id: Some(s1.id.clone()),
                wait_ms: None,
            },
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap()
        else {
            panic!("expected empty delta");
        };
        assert_eq!(seq_same, seq0);
        assert!(empty_p.is_empty() && empty_u.is_empty());

        // 3. Status/unread mutation produces lightweight SessionStatePatch (not full Upsert)
        db(&service.database, |store| {
            store.mark_session_unread(&s1.id, true)
        })
        .unwrap();
        let Response::SessionStates {
            state_seq: seq1,
            runtime_seq: rt1,
            reset: false,
            patches: p1,
            upserts: u1,
            ..
        } = dispatch(
            &service,
            Request::SyncSessionStates {
                server_id: service.server_id.clone(),
                after_state_seq: seq0,
                after_runtime_seq: Some(rt0),
                active_session_id: None,
                wait_ms: None,
            },
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap()
        else {
            panic!("expected state patch");
        };
        assert!(seq1 > seq0);
        assert!(u1.is_empty());
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].id, s1.id);
        assert!(p1[0].unread);

        // 4. Title rename produces full SessionStateUpsert
        db(&service.database, |store| {
            store.rename_session(&s1.id, "Renamed Title")
        })
        .unwrap();
        let Response::SessionStates {
            state_seq: seq2,
            reset: false,
            patches: p2,
            upserts: u2,
            ..
        } = dispatch(
            &service,
            Request::SyncSessionStates {
                server_id: service.server_id.clone(),
                after_state_seq: seq1,
                after_runtime_seq: Some(rt1),
                active_session_id: None,
                wait_ms: None,
            },
            &mut upgrade::ConnectionClaims::default(),
        )
        .await
        .unwrap()
        else {
            panic!("expected session upsert");
        };
        assert!(seq2 > seq1);
        assert!(p2.is_empty());
        assert_eq!(u2.len(), 1);
        assert_eq!(u2[0].session.title, "Renamed Title");

        // 5. Multiplexed socket framing + Base64 attachment & preview round-trip
        let ipc_dir = tempfile::tempdir().unwrap();
        let (client_sock, server_sock) = stream_pair(ipc_dir.path()).await;
        let server_task = tokio::spawn(connection(server_sock, service.clone()));
        let (reader, mut writer) = client_sock.into_split();
        let mut lines = FramedRead::new(reader, LinesCodec::new());

        writer
            .write_all(b"{\"method\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        let hello: Response = serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        assert!(matches!(
            hello,
            Response::Hello {
                incremental_sync: true,
                binary_base64: true,
                multiplexed_rpc: true,
                long_poll: true,
                ..
            }
        ));

        let png = b"\x89PNG\r\n\x1a\nhello";
        let preview_path = root.path().join("sample.png");
        std::fs::write(&preview_path, png).unwrap();

        let mux_req = serde_json::json!({
            "id": 42,
            "request": {
                "method": "preview_source",
                "project_id": project.id,
                "session_id": null,
                "path": "sample.png",
                "offset": 0
            }
        });
        writer
            .write_all(format!("{mux_req}\n").as_bytes())
            .await
            .unwrap();
        let mux_resp: serde_json::Value =
            serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        assert_eq!(mux_resp["id"], 42);
        assert_eq!(mux_resp["response"]["kind"], "source_preview");
        assert_eq!(mux_resp["response"]["data"], serde_json::json!([]));
        let encoded_b64 = mux_resp["response"]["data_base64"].as_str().unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded_b64)
                .unwrap(),
            png
        );

        drop(writer);
        drop(lines);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn idle_long_poll_does_not_block_prepare_upgrade_and_wakes_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(dir.path());
        let expected_server_id = service.server_id.clone();

        let (client_sock, server_sock) = stream_pair(dir.path()).await;
        let server_task = tokio::spawn(connection(server_sock, service.clone()));
        let (reader, mut writer) = client_sock.into_split();
        let mut lines = FramedRead::new(reader, LinesCodec::new());

        writer
            .write_all(b"{\"method\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        let _hello = lines.next().await.unwrap().unwrap();

        // Prime watermark to current state_seq so the next request enters the 15s long-poll wait.
        let init_req = serde_json::json!({
            "id": 1,
            "request": {
                "method": "sync_session_states",
                "server_id": expected_server_id,
                "after_state_seq": 0,
                "after_runtime_seq": null,
                "wait_ms": null,
                "active_session_id": null
            }
        });
        writer
            .write_all(format!("{init_req}\n").as_bytes())
            .await
            .unwrap();
        let init_resp: serde_json::Value =
            serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        let cur_seq = init_resp["response"]["state_seq"].as_u64().unwrap();
        let cur_rt = init_resp["response"]["runtime_seq"].as_u64().unwrap();

        let long_poll_req = serde_json::json!({
            "id": 2,
            "request": {
                "method": "sync_session_states",
                "server_id": expected_server_id,
                "after_state_seq": cur_seq,
                "after_runtime_seq": cur_rt,
                "wait_ms": 15000,
                "active_session_id": null
            }
        });
        writer
            .write_all(format!("{long_poll_req}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        // 1. CloseOwnedResources (quit cleanup) must succeed immediately instead of timing out
        // behind the 15s SyncSessionStates long-poll, and must wake the sleeping long-poll.
        let started = std::time::Instant::now();
        let upgrade_claims = Mutex::new(upgrade::ConnectionClaims::default());
        let close_resp = upgrade::handle_shared(
            &service,
            upgrade::Request::CloseOwnedResources {
                server_id: service.server_id.clone(),
                owner_id: "test-owner".into(),
                resources: vec![],
            },
            &upgrade_claims,
        )
        .await;
        assert!(
            matches!(close_resp, upgrade::Response::ResourcesClosed),
            "expected ResourcesClosed while idle long-poll is sleeping"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "CloseOwnedResources took too long: {:?}",
            started.elapsed()
        );
        let woken_line = tokio::time::timeout(Duration::from_secs(1), lines.next())
            .await
            .expect("sleeping long-poll must wake on close_owned")
            .unwrap()
            .unwrap();
        let woken_resp: serde_json::Value = serde_json::from_str(&woken_line).unwrap();
        assert_eq!(woken_resp["id"], 2);
        assert_eq!(woken_resp["response"]["kind"], "session_states");

        // 2. PrepareUpgrade must also acquire draining.write() immediately and wake a fresh
        // 15s long-poll (never timing out with "后台正在处理请求").
        let long_poll_req_2 = serde_json::json!({
            "id": 3,
            "request": {
                "method": "sync_session_states",
                "server_id": expected_server_id,
                "after_state_seq": cur_seq,
                "after_runtime_seq": cur_rt,
                "wait_ms": 15000,
                "active_session_id": null
            }
        });
        writer
            .write_all(format!("{long_poll_req_2}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let started = std::time::Instant::now();
        let upgrade_resp = upgrade::handle_shared(
            &service,
            upgrade::Request::PrepareUpgrade {
                server_id: service.server_id.clone(),
            },
            &upgrade_claims,
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "PrepareUpgrade took too long: {:?}",
            started.elapsed()
        );
        match upgrade_resp {
            upgrade::Response::UpgradeReady => {}
            upgrade::Response::Error { message, .. } => {
                // Parallel unit tests share the process-wide codex_jobs registry, which may
                // legitimately report busy auxiliary work, but must never report request drain timeout.
                assert!(
                    !message.contains("后台正在处理请求"),
                    "PrepareUpgrade timed out behind idle long-poll: {message}"
                );
            }
            _ => panic!("unexpected PrepareUpgrade response variant"),
        }

        let woken_line_2 = tokio::time::timeout(Duration::from_secs(1), lines.next())
            .await
            .expect("sleeping long-poll must wake on PrepareUpgrade")
            .unwrap()
            .unwrap();
        let woken_resp_2: serde_json::Value = serde_json::from_str(&woken_line_2).unwrap();
        assert_eq!(woken_resp_2["id"], 3);
        assert_eq!(woken_resp_2["response"]["kind"], "session_states");

        drop(writer);
        drop(lines);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn event_stream_two_tier_push_lazy_focus_offline_catchup_and_upgrade_drain() {
        let dir = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(dir.path());
        let project_dir = dir.path().join("proj");
        std::fs::create_dir(&project_dir).unwrap();
        let (s1_id, s2_id) = db(&service.database, |store| {
            let proj = store.add_project(&project_dir)?;
            let s1 = store.create_session(proj.id.clone(), "codex".into())?;
            let s2 = store.create_session(proj.id, "codex".into())?;
            store.state(&s1.id, continue_protocol::Status::Running, None)?;
            store.state(&s2.id, continue_protocol::Status::Running, None)?;
            Ok((s1.id, s2.id))
        })
        .unwrap();

        let (client_sock, server_sock) = stream_pair(dir.path()).await;
        let server_task = tokio::spawn(connection(server_sock, service.clone()));
        let (reader, mut writer) = client_sock.into_split();
        let mut lines = FramedRead::new(reader, LinesCodec::new());

        writer
            .write_all(b"{\"method\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        let hello: serde_json::Value =
            serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        assert_eq!(hello["event_stream"], true);
        let srv_id = hello["server_id"].as_str().unwrap().to_owned();

        // Layer 1: subscribe host-wide without focusing any conversation.
        let sub_req = serde_json::json!({
            "id": 1,
            "request": {
                "method": "subscribe_host",
                "server_id": srv_id,
                "after_state_seq": 0,
                "after_runtime_seq": null
            }
        });
        writer
            .write_all(format!("{sub_req}\n").as_bytes())
            .await
            .unwrap();
        let sub_resp: serde_json::Value =
            serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
        assert_eq!(sub_resp["id"], 1);
        assert_eq!(sub_resp["response"]["reset"], true);
        let init_state_seq = sub_resp["response"]["state_seq"].as_u64().unwrap();
        let init_runtime_seq = sub_resp["response"]["runtime_seq"].as_u64().unwrap();
        assert!(init_state_seq > 0);
        let _ = init_runtime_seq;

        // Complete unfocused background session s1 -> must push Layer-1 SessionStates Upsert
        // with status=completed & unread=true, and NEVER push SessionEvents content for s1.
        db(&service.database, |store| {
            store.event(
                &s1_id,
                continue_protocol::EventKind::Text {
                    text: "background answer".into(),
                },
            )?;
            store.state(&s1_id, continue_protocol::Status::Completed, None)?;
            store.mark_session_unread(&s1_id, true)?;
            Ok(())
        })
        .unwrap();

        let pushed_line = tokio::time::timeout(Duration::from_secs(2), lines.next())
            .await
            .expect("must push background completion state")
            .unwrap()
            .unwrap();
        let pushed: serde_json::Value = serde_json::from_str(&pushed_line).unwrap();
        assert_eq!(pushed["event"]["kind"], "session_states");
        let upserts = pushed["event"]["upserts"].as_array().unwrap();
        let s1_upsert = upserts
            .iter()
            .find(|u| u["session"]["id"].as_str() == Some(s1_id.as_str()))
            .expect("unfocused completion must arrive as full SessionStateUpsert");
        assert_eq!(s1_upsert["session"]["status"], "completed");
        assert_eq!(s1_upsert["session"]["unread"], true);
        assert!(s1_upsert["last_event_seq"].as_f64().unwrap() >= 1.0);
        let mut saved_state_seq = pushed["event"]["state_seq"].as_u64().unwrap();
        let mut saved_runtime_seq = pushed["event"]["runtime_seq"].as_u64().unwrap();
        assert!(saved_state_seq > init_state_seq);

        // Verify no unsolicited SessionEvents frame is pushed for unfocused s1.
        assert!(
            tokio::time::timeout(Duration::from_millis(120), lines.next())
                .await
                .is_err(),
            "unfocused conversation must not push transcript content"
        );

        // Layer 2: focus s2 -> receive live SessionEvents ONLY for s2.
        let focus_req = serde_json::json!({
            "id": 2,
            "request": {
                "method": "set_focus_session",
                "session_id": s2_id,
                "after_seq": 0.0
            }
        });
        writer
            .write_all(format!("{focus_req}\n").as_bytes())
            .await
            .unwrap();
        // Wait for both RPC ok and initial focus snapshot push.
        let mut saw_focus_ok = false;
        let mut saw_initial_focus_events = false;
        for _ in 0..2 {
            let msg: serde_json::Value = serde_json::from_str(
                &tokio::time::timeout(Duration::from_secs(2), lines.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            if msg.get("id").and_then(|v| v.as_u64()) == Some(2) {
                saw_focus_ok = msg["response"]["kind"] == "ok";
            } else if msg["event"]["kind"] == "session_events"
                && msg["event"]["session_id"] == s2_id
            {
                saw_initial_focus_events = true;
            }
        }
        assert!(saw_focus_ok);
        assert!(saw_initial_focus_events);

        // Append live event to focused s2 and another event to unfocused s1.
        db(&service.database, |store| {
            store.event(
                &s1_id,
                continue_protocol::EventKind::Text {
                    text: "unfocused follow-up".into(),
                },
            )?;
            store.event(
                &s2_id,
                continue_protocol::EventKind::Text {
                    text: "focused live chunk".into(),
                },
            )?;
            Ok(())
        })
        .unwrap();
        let mut saw_s2_chunk = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && !saw_s2_chunk {
            let raw = tokio::time::timeout(Duration::from_secs(2), lines.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let msg: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if msg["event"]["kind"] == "session_events" {
                assert_eq!(
                    msg["event"]["session_id"], s2_id,
                    "never push content for unfocused s1"
                );
                let events = msg["event"]["events"].as_array().unwrap();
                if events
                    .iter()
                    .any(|e| e["event"]["text"] == "focused live chunk")
                {
                    saw_s2_chunk = true;
                }
            } else if msg["event"]["kind"] == "session_states" {
                saved_state_seq = msg["event"]["state_seq"].as_u64().unwrap();
                saved_runtime_seq = msg["event"]["runtime_seq"].as_u64().unwrap();
            }
        }
        assert!(saw_s2_chunk, "must push live events for focused s2");

        // Unfocus s2 -> subsequent writes to s2 must NOT push SessionEvents.
        let unfocus_req = serde_json::json!({
            "id": 3,
            "request": {
                "method": "set_focus_session",
                "session_id": null,
                "after_seq": null
            }
        });
        writer
            .write_all(format!("{unfocus_req}\n").as_bytes())
            .await
            .unwrap();
        let unfocus_resp: serde_json::Value = serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(2), lines.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(unfocus_resp["id"], 3);

        // Simulate client disconnect (laptop offline), then finish s2 while offline.
        drop(writer);
        drop(lines);
        server_task.await.unwrap().unwrap();

        db(&service.database, |store| {
            store.event(
                &s2_id,
                continue_protocol::EventKind::Text {
                    text: "offline completion".into(),
                },
            )?;
            store.state(&s2_id, continue_protocol::Status::Completed, None)?;
            store.mark_session_unread(&s2_id, true)?;
            Ok(())
        })
        .unwrap();

        // Reconnect with saved watermark -> immediate delta catch-up reports s2 completed + unread!
        let (client_sock_2, server_sock_2) = stream_pair(dir.path()).await;
        let server_task_2 = tokio::spawn(connection(server_sock_2, service.clone()));
        let (reader_2, mut writer_2) = client_sock_2.into_split();
        let mut lines_2 = FramedRead::new(reader_2, LinesCodec::new());
        writer_2
            .write_all(b"{\"method\":\"hello\",\"version\":1}\n")
            .await
            .unwrap();
        let _hello2 = lines_2.next().await.unwrap().unwrap();

        let resub_req = serde_json::json!({
            "id": 10,
            "request": {
                "method": "subscribe_host",
                "server_id": srv_id,
                "after_state_seq": saved_state_seq,
                "after_runtime_seq": saved_runtime_seq
            }
        });
        writer_2
            .write_all(format!("{resub_req}\n").as_bytes())
            .await
            .unwrap();
        let resub_resp: serde_json::Value = serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(2), lines_2.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(resub_resp["id"], 10);
        assert_eq!(resub_resp["response"]["reset"], false);
        let offline_s2 = resub_resp["response"]["upserts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["session"]["id"].as_str() == Some(s2_id.as_str()))
            .expect("reconnect catch-up must include offline completed s2");
        assert_eq!(offline_s2["session"]["status"], "completed");
        assert_eq!(offline_s2["session"]["unread"], true);

        // Active push subscription must never block PrepareUpgrade draining.
        let started = std::time::Instant::now();
        let upgrade_claims = Mutex::new(upgrade::ConnectionClaims::default());
        let upgrade_resp = upgrade::handle_shared(
            &service,
            upgrade::Request::PrepareUpgrade {
                server_id: service.server_id.clone(),
            },
            &upgrade_claims,
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(1));
        if let upgrade::Response::Error { message, .. } = upgrade_resp {
            assert!(
                !message.contains("后台正在处理请求"),
                "PrepareUpgrade blocked by active push task: {message}"
            );
        }

        drop(writer_2);
        drop(lines_2);
        server_task_2.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pushed_event_survives_slow_write_over_5s_and_cancels_promptly_on_drain() {
        tokio::time::pause();
        let lifecycle = Arc::new(upgrade::Lifecycle::new().unwrap());
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<OutFrame>();
        let event = continue_protocol::ServerEvent::SessionResyncRequired {
            session_id: "slow-link".into(),
        };

        // 1. A slow socket write (> 5s, within writer_task's 15s deadline) must NOT
        //    kill the push loop.
        let tx_slow = out_tx.clone();
        let lc_slow = Arc::clone(&lifecycle);
        let ev_slow = event.clone();
        let slow_send =
            tokio::spawn(async move { send_pushed_event(&tx_slow, &lc_slow, &ev_slow).await });

        let (_bytes, ack_tx) = out_rx.recv().await.expect("pushed frame queued");
        tokio::time::advance(Duration::from_secs(7)).await;
        tokio::task::yield_now().await;
        assert!(
            !slow_send.is_finished(),
            "push must remain alive across >5s slow writes"
        );
        ack_tx.expect("ack channel").send(Ok(())).unwrap();
        assert_eq!(slow_send.await.unwrap(), Ok(true));

        // 2. When the daemon begins draining, a blocked push exits immediately.
        let tx_drain = out_tx.clone();
        let lc_drain = Arc::clone(&lifecycle);
        let drain_send =
            tokio::spawn(async move { send_pushed_event(&tx_drain, &lc_drain, &event).await });
        let (_bytes2, _held_ack) = out_rx.recv().await.expect("second pushed frame queued");
        *lifecycle.draining.write().await = true;
        lifecycle.drain_wake.notify_waiters();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), drain_send)
                .await
                .unwrap()
                .unwrap(),
            Err(())
        );
    }

    #[tokio::test]
    async fn standard_hello_never_inherits_prior_high_latency_connection_timeout_policy() {
        let root = tempfile::tempdir().unwrap();
        let service = super::send_admission_tests::service(root.path());
        let base = timeouts::host_base_policy();
        let liveness = peer_sessions::CallerLiveness::none();

        // Connection 1 negotiates HighLatency.
        let ready_1 = std::sync::atomic::AtomicBool::new(false);
        let anchor_1 = Mutex::new(None);
        let policy_1 = Mutex::new(timeouts::host_base_policy());
        let claims_1 = Mutex::new(upgrade::ConnectionClaims::default());
        execute_decoded_request(
            &service,
            &ready_1,
            &anchor_1,
            &policy_1,
            &claims_1,
            Ok(Request::Hello {
                version: VERSION,
                timeout_profile: Some(continue_protocol::TimeoutProfile::HighLatency),
            }),
            None,
            Ok(None),
            tokio::time::Instant::now(),
            &liveness,
            64,
            false,
        )
        .await
        .unwrap();
        let high = *policy_1.lock().unwrap();
        assert!(high.server_heavy > base.server_heavy);
        assert!(timeouts::daemon_policy().snapshot_max >= high.snapshot_max);

        // Connection 2 connects as Standard (omitting timeout_profile) and must get host_base_policy.
        let ready_2 = std::sync::atomic::AtomicBool::new(false);
        let anchor_2 = Mutex::new(None);
        let policy_2 = Mutex::new(timeouts::host_base_policy());
        let claims_2 = Mutex::new(upgrade::ConnectionClaims::default());
        execute_decoded_request(
            &service,
            &ready_2,
            &anchor_2,
            &policy_2,
            &claims_2,
            Ok(Request::Hello {
                version: VERSION,
                timeout_profile: None,
            }),
            None,
            Ok(None),
            tokio::time::Instant::now(),
            &liveness,
            32,
            false,
        )
        .await
        .unwrap();
        assert_eq!(*policy_2.lock().unwrap(), base);

        // Re-handshaking Connection 1 with omitted timeout_profile also resets to host_base_policy.
        execute_decoded_request(
            &service,
            &ready_1,
            &anchor_1,
            &policy_1,
            &claims_1,
            Ok(Request::Hello {
                version: VERSION,
                timeout_profile: None,
            }),
            None,
            Ok(None),
            tokio::time::Instant::now(),
            &liveness,
            32,
            false,
        )
        .await
        .unwrap();
        assert_eq!(*policy_1.lock().unwrap(), base);
    }

    #[test]
    fn locked_session_provider_persists_inherits_to_side_chat_and_blocks_provider_switch() {
        let state_dir = tempfile::tempdir().unwrap();
        let proj_dir = tempfile::tempdir().unwrap();
        let store = store::Store::open(&state_dir.path().join("state.sqlite3")).unwrap();
        let proj = store.add_project(proj_dir.path()).unwrap();

        let mut parent = store
            .create_session_with_provider(
                proj.id.clone(),
                "claude".into(),
                Some(continue_protocol::ProviderSelection::Provider {
                    provider_id: "prov-1".into(),
                }),
                Some("Relay Gateway".into()),
            )
            .unwrap();
        assert_eq!(
            parent.provider_selection,
            Some(continue_protocol::ProviderSelection::Provider {
                provider_id: "prov-1".into(),
            })
        );
        assert_eq!(parent.provider_name.as_deref(), Some("Relay Gateway"));

        parent.native_id = Some("native-parent-1".into());
        store.save(&parent).unwrap();
        let side = store.open_side_chat(&parent.id, None).unwrap();
        assert_eq!(side.provider_selection, parent.provider_selection);
        assert_eq!(side.provider_name, parent.provider_name);

        let cli_cfg = providers::LaunchConfig {
            environment: Default::default(),
            provider: None,
            settings_dir: std::path::PathBuf::new(),
            model: None,
            traex_model: None,
            effort: None,
            permission_mode: None,
        };
        assert!(validate_locked_session_provider(&parent, &cli_cfg).is_err());

        let cli_session = store
            .create_session_with_provider(
                proj.id,
                "claude".into(),
                Some(continue_protocol::ProviderSelection::Cli),
                Some("ignored".into()),
            )
            .unwrap();
        assert_eq!(cli_session.provider_name, None);
        assert!(validate_locked_session_provider(&cli_session, &cli_cfg).is_ok());
    }

    #[tokio::test]
    async fn subagent_history_serves_sqlite_cache_when_provider_snapshot_is_unavailable() {
        let state_dir = tempfile::tempdir().unwrap();
        let proj_dir = tempfile::tempdir().unwrap();
        let service = send_admission_tests::service(state_dir.path());
        let proj = db(&service.database, |d| d.add_project(proj_dir.path())).unwrap();
        let (session, task_id) = db(&service.database, |d| {
            let mut s = d.create_session_with_provider(
                proj.id.clone(),
                "claude".into(),
                Some(continue_protocol::ProviderSelection::Provider {
                    provider_id: "deleted-prov".into(),
                }),
                Some("Deleted Relay".into()),
            )?;
            s.native_id = Some("native-parent-del".into());
            d.save(&s)?;
            d.begin(
                &s.id,
                "req-1",
                "run subagent",
                None,
                None,
                Some("sha256-deleted-provider-fingerprint"),
                None,
            )?;
            d.event(
                &s.id,
                continue_protocol::EventKind::Subagent {
                    update: continue_protocol::SubagentUpdate {
                        id: "sub-native-1".into(),
                        tool_use_id: None,
                        title: Some("Cached subagent".into()),
                        agent_type: Some("Explore".into()),
                        status: Some(continue_protocol::SubagentStatus::Completed),
                        summary: Some("done".into()),
                        last_tool: None,
                    },
                },
            )?;
            let (subagents, _) = d.subagents(&s.id)?;
            let task_id = subagents[0].id.clone();
            d.cache_child_history(
                &s.id,
                &task_id,
                &agents::ChildHistoryPage {
                    events: vec![continue_protocol::Event {
                        seq: 1.0,
                        session_id: s.id.clone(),
                        at: 2.0,
                        content_size: None,
                        event: continue_protocol::EventKind::Text {
                            text: "persisted child output".into(),
                        },
                    }],
                    cursor: agents::ChildHistoryCursor {
                        identity: "cursor-1".into(),
                        offset: 64,
                        has_more: true,
                        pending_tail: false,
                        handbacks: Default::default(),
                    },
                    has_more: true,
                },
            )?;
            Ok((s, task_id))
        })
        .unwrap();

        let mut claims = upgrade::ConnectionClaims::default();
        let resp = dispatch(
            &service,
            Request::SubagentHistory {
                provider: None,
                session_id: session.id,
                task_id,
                after: None,
                source: None,
            },
            &mut claims,
        )
        .await
        .unwrap();
        match resp {
            Response::SubagentHistory { events, .. } => {
                assert_eq!(events.len(), 1);
                match &events[0].event {
                    continue_protocol::EventKind::Text { text } => {
                        assert_eq!(text, "persisted child output");
                    }
                    other => panic!("expected cached text event, got {other:?}"),
                }
            }
            other => panic!("expected SubagentHistory response, got {other:?}"),
        }
    }
}
