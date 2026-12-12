//! GUI-independent host connection. An SSH bridge is only a transport, never an agent.
pub mod peer_router;

mod ssh;
use anyhow::{Context, Result, bail};
use continue_protocol::lifecycle::{RESOURCE_BATCH_LIMIT, Resource};
use continue_protocol::{
    MAX_FRAME, Request, Response, RpcTier, TimeoutPolicy, TimeoutProfile, VERSION, rpc_tier,
    rpc_tier_for_method,
};
use futures_util::{StreamExt, future::BoxFuture};
pub use ssh::SshPlatform;
use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Semaphore, broadcast, mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::codec::{FramedRead, LinesCodec};

const MAX_CONFIRMED_PROVIDER_DIGESTS: usize = 16;
const MAX_BUFFERED_PUSH_EVENTS: usize = 256;

#[derive(Debug, Clone)]
pub struct PeerRequestEnvelope {
    pub query: continue_protocol::peer::Query,
    pub start_deadline: tokio::time::Instant,
}

pub type PeerHandler = Arc<
    dyn Fn(PeerRequestEnvelope) -> BoxFuture<'static, continue_protocol::peer::QueryResult>
        + Send
        + Sync,
>;

type PeerAnchor = (tokio::time::Instant, std::time::SystemTime);
type SharedPeerHandler = Arc<StdMutex<Option<(PeerHandler, PeerAnchor)>>>;

/// Asynchronous push item delivered by a multiplexed host connection.
#[derive(Debug, Clone)]
pub enum TransportEvent {
    /// Unsolicited event pushed by `latte-continue-server` (`Hello.event_stream`).
    Server(continue_protocol::ServerEvent),
    /// Emitted immediately when the underlying local/SSH bridge transport closes.
    Disconnected(String),
}

fn encode_peer_reply(
    peer_reply_id: String,
    result: continue_protocol::peer::QueryResult,
) -> Option<Vec<u8>> {
    let reply = continue_protocol::peer::WireReply {
        peer_reply_id: peer_reply_id.clone(),
        result,
    };
    let mut bytes = match serde_json::to_vec(&reply) {
        Ok(bytes) if bytes.len() <= MAX_FRAME => bytes,
        _ => {
            let fallback = continue_protocol::peer::WireReply {
                peer_reply_id,
                result: continue_protocol::peer::QueryResult::Error {
                    code: "response_too_large".into(),
                    message: "跨设备会话响应超出限制".into(),
                },
            };
            serde_json::to_vec(&fallback).ok()?
        }
    };
    bytes.push(b'\n');
    Some(bytes)
}

fn elapsed_since_anchor(
    anchor_instant: tokio::time::Instant,
    anchor_wall: std::time::SystemTime,
) -> Duration {
    let mono = anchor_instant.elapsed();
    let wall = std::time::SystemTime::now()
        .duration_since(anchor_wall)
        .unwrap_or_default();
    mono.max(wall)
}

fn compute_peer_envelope(
    wire: continue_protocol::peer::WireRequest,
    (established_instant, established_wall): PeerAnchor,
) -> std::result::Result<
    (String, PeerRequestEnvelope),
    (String, continue_protocol::peer::QueryResult),
> {
    let is_mutation = matches!(
        wire.query,
        continue_protocol::peer::Query::DeliverMessage { .. }
            | continue_protocol::peer::Query::DeliverNotice { .. }
            | continue_protocol::peer::Query::Watch { .. }
    );
    let budget = wire
        .budget_ms
        .map_or(crate::peer_router::PEER_MUTATION_START_BUDGET, |ms| {
            Duration::from_millis(ms).min(crate::peer_router::PEER_MUTATION_START_BUDGET)
        });
    let effective_budget = if is_mutation || wire.budget_ms.is_some() {
        let in_transit = wire.sent_offset_ms.map_or(Duration::ZERO, |off| {
            elapsed_since_anchor(established_instant, established_wall)
                .saturating_sub(Duration::from_millis(off))
        });
        match budget.checked_sub(in_transit).filter(|d| !d.is_zero()) {
            Some(rem) => rem,
            None => {
                return Err((
                    wire.peer_request_id,
                    continue_protocol::peer::QueryResult::Error {
                        code: "peer_timeout".into(),
                        message: "跨会话请求在桥接通道等待超时，请求未执行；请稍后重试".into(),
                    },
                ));
            }
        }
    } else {
        budget
    };
    Ok((
        wire.peer_request_id,
        PeerRequestEnvelope {
            query: wire.query,
            start_deadline: tokio::time::Instant::now() + effective_budget,
        },
    ))
}

struct DuplexTransport {
    child: Child,
    writer: mpsc::Sender<Vec<u8>>,
    pending: Arc<StdMutex<Option<oneshot::Sender<Result<String>>>>>,
    confirmed_providers: Vec<String>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl Drop for DuplexTransport {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
        let _ = self.child.start_kill();
    }
}

async fn send_duplex_peer_reply(
    writer: &mpsc::Sender<Vec<u8>>,
    peer_reply_id: String,
    result: continue_protocol::peer::QueryResult,
) {
    if let Some(bytes) = encode_peer_reply(peer_reply_id, result) {
        let _ = writer.send(bytes).await;
    }
}

impl DuplexTransport {
    fn spawn(
        child: Child,
        mut input: ChildStdin,
        mut output: FramedRead<ChildStdout, LinesCodec>,
        confirmed_providers: Vec<String>,
        handler: PeerHandler,
        anchor: PeerAnchor,
    ) -> Self {
        let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(64);
        let pending: Arc<StdMutex<Option<oneshot::Sender<Result<String>>>>> =
            Arc::new(StdMutex::new(None));
        let writer_pending = pending.clone();
        let writer_task = tokio::spawn(async move {
            while let Some(frame) = writer_rx.recv().await {
                if input.write_all(&frame).await.is_err() || input.flush().await.is_err() {
                    if let Some(tx) = writer_pending.lock().ok().and_then(|mut slot| slot.take()) {
                        let _ = tx.send(Err(anyhow::anyhow!("Host 连接已关闭")));
                    }
                    break;
                }
            }
        });
        let reader_pending = pending.clone();
        let reply_writer = writer_tx.clone();
        let reader_task = tokio::spawn(async move {
            let permits = Arc::new(Semaphore::new(
                continue_protocol::peer::MAX_IN_FLIGHT_QUERIES,
            ));
            loop {
                match output.next().await {
                    Some(Ok(line)) => {
                        if let Ok(wire) =
                            serde_json::from_str::<continue_protocol::peer::WireRequest>(&line)
                        {
                            let (peer_request_id, envelope) =
                                match compute_peer_envelope(wire, anchor) {
                                    Ok(ok) => ok,
                                    Err((rid, err_result)) => {
                                        send_duplex_peer_reply(&reply_writer, rid, err_result)
                                            .await;
                                        continue;
                                    }
                                };
                            let writer = reply_writer.clone();
                            let handler = handler.clone();
                            match permits.clone().try_acquire_owned() {
                                Ok(permit) => {
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        let result = handler(envelope).await;
                                        send_duplex_peer_reply(&writer, peer_request_id, result)
                                            .await;
                                    });
                                }
                                Err(_) => {
                                    send_duplex_peer_reply(
                                        &writer,
                                        peer_request_id,
                                        continue_protocol::peer::QueryResult::Error {
                                            code: "peer_busy".into(),
                                            message: "跨设备会话读取繁忙，请稍后重试".into(),
                                        },
                                    )
                                    .await;
                                }
                            }
                            continue;
                        }
                        let waiter = reader_pending.lock().ok().and_then(|mut slot| slot.take());
                        if let Some(tx) = waiter {
                            let _ = tx.send(Ok(line));
                        } else {
                            break;
                        }
                    }
                    Some(Err(error)) => {
                        if let Some(tx) =
                            reader_pending.lock().ok().and_then(|mut slot| slot.take())
                        {
                            let _ = tx.send(Err(error.into()));
                        }
                        break;
                    }
                    None => {
                        if let Some(tx) =
                            reader_pending.lock().ok().and_then(|mut slot| slot.take())
                        {
                            let _ = tx.send(Err(anyhow::anyhow!("Host 连接已关闭")));
                        }
                        break;
                    }
                }
            }
        });
        Self {
            child,
            writer: writer_tx,
            pending,
            confirmed_providers,
            reader_task,
            writer_task,
        }
    }
}

#[derive(serde::Serialize)]
struct MultiplexedOutbound<'a, Q> {
    id: u64,
    request: &'a Q,
}

#[derive(serde::Deserialize)]
struct MultiplexedInbound {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    response: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    event: Option<Box<serde_json::value::RawValue>>,
}

struct PendingSlotGuard {
    id: u64,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<String>>>>,
    disarmed: bool,
}

impl Drop for PendingSlotGuard {
    fn drop(&mut self) {
        if !self.disarmed
            && let Ok(mut map) = self.pending.lock()
        {
            map.remove(&self.id);
        }
    }
}

struct MultiplexedTransport {
    child: StdMutex<Child>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<String>>>>,
    events_tx: broadcast::Sender<TransportEvent>,
    peer_handler: SharedPeerHandler,
    next_id: AtomicU64,
    broken: Arc<AtomicBool>,
    confirmed_providers: StdMutex<Vec<String>>,
    writer_task: JoinHandle<()>,
    reader_task: JoinHandle<()>,
}

impl MultiplexedTransport {
    fn start(
        child: Child,
        mut input: ChildStdin,
        mut output: FramedRead<ChildStdout, LinesCodec>,
        server_id: String,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (events_tx, _) = broadcast::channel::<TransportEvent>(MAX_BUFFERED_PUSH_EVENTS);
        let pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<String>>>> =
            Arc::new(StdMutex::new(HashMap::new()));
        let peer_handler: SharedPeerHandler = Arc::new(StdMutex::new(None));
        let broken = Arc::new(AtomicBool::new(false));

        let writer_broken = Arc::clone(&broken);
        let writer_pending = Arc::clone(&pending);
        let writer_events = events_tx.clone();
        let writer_server_id = server_id.clone();
        let writer_task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if let Err(err) = input.write_all(&frame).await {
                    tracing::error!(
                        target: "continue_client::mux",
                        server_id = %writer_server_id,
                        "multiplexed bridge write failed: {err}"
                    );
                    if !writer_broken.swap(true, Ordering::SeqCst) {
                        let _ = writer_events
                            .send(TransportEvent::Disconnected("Host 连接已关闭".into()));
                    }
                    if let Ok(mut map) = writer_pending.lock() {
                        map.clear();
                    }
                    return;
                }
                if rx.is_empty()
                    && let Err(err) = input.flush().await
                {
                    tracing::error!(
                        target: "continue_client::mux",
                        server_id = %writer_server_id,
                        "multiplexed bridge flush failed: {err}"
                    );
                    if !writer_broken.swap(true, Ordering::SeqCst) {
                        let _ = writer_events
                            .send(TransportEvent::Disconnected("Host 连接已关闭".into()));
                    }
                    if let Ok(mut map) = writer_pending.lock() {
                        map.clear();
                    }
                    return;
                }
            }
        });

        let reader_broken = Arc::clone(&broken);
        let reader_pending = Arc::clone(&pending);
        let reader_events = events_tx.clone();
        let reader_peer_handler = Arc::clone(&peer_handler);
        let reader_tx = tx.clone();
        let reader_task = tokio::spawn(async move {
            let permits = Arc::new(Semaphore::new(
                continue_protocol::peer::MAX_IN_FLIGHT_QUERIES,
            ));
            let mut close_reason = String::from("Host 连接已关闭");
            while let Some(line_res) = output.next().await {
                match line_res {
                    Ok(line) => {
                        if let Ok(wire) =
                            serde_json::from_str::<continue_protocol::peer::WireRequest>(&line)
                        {
                            let installed = reader_peer_handler
                                .lock()
                                .ok()
                                .and_then(|guard| guard.clone());
                            let Some((handler, anchor)) = installed else {
                                if let Some(bytes) = encode_peer_reply(
                                    wire.peer_request_id,
                                    continue_protocol::peer::QueryResult::Error {
                                        code: "peer_unavailable".into(),
                                        message: "跨设备会话桥接未注册".into(),
                                    },
                                ) {
                                    let _ = reader_tx.send(bytes);
                                }
                                continue;
                            };
                            let (peer_request_id, envelope) =
                                match compute_peer_envelope(wire, anchor) {
                                    Ok(ok) => ok,
                                    Err((rid, err_result)) => {
                                        if let Some(bytes) = encode_peer_reply(rid, err_result) {
                                            let _ = reader_tx.send(bytes);
                                        }
                                        continue;
                                    }
                                };
                            let reply_tx = reader_tx.clone();
                            match permits.clone().try_acquire_owned() {
                                Ok(permit) => {
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        let result = handler(envelope).await;
                                        if let Some(bytes) =
                                            encode_peer_reply(peer_request_id, result)
                                        {
                                            let _ = reply_tx.send(bytes);
                                        }
                                    });
                                }
                                Err(_) => {
                                    if let Some(bytes) = encode_peer_reply(
                                        peer_request_id,
                                        continue_protocol::peer::QueryResult::Error {
                                            code: "peer_busy".into(),
                                            message: "跨设备会话读取繁忙，请稍后重试".into(),
                                        },
                                    ) {
                                        let _ = reply_tx.send(bytes);
                                    }
                                }
                            }
                            continue;
                        }
                        match serde_json::from_str::<MultiplexedInbound>(&line) {
                            Ok(MultiplexedInbound {
                                id: Some(id),
                                response: Some(response),
                                event: None,
                            }) => {
                                let sender = reader_pending
                                    .lock()
                                    .ok()
                                    .and_then(|mut map| map.remove(&id));
                                if let Some(tx_reply) = sender {
                                    let _ = tx_reply.send(Box::<str>::from(response).into_string());
                                }
                            }
                            Ok(MultiplexedInbound {
                                id: None,
                                response: None,
                                event: Some(raw_event),
                            }) => match serde_json::from_str::<continue_protocol::ServerEvent>(
                                raw_event.get(),
                            ) {
                                Ok(event) => {
                                    let _ = reader_events.send(TransportEvent::Server(event));
                                }
                                Err(err) => {
                                    tracing::error!(
                                        target: "continue_client::mux",
                                        server_id = %server_id,
                                        frame_bytes = line.len(),
                                        "invalid multiplexed server event: {err}"
                                    );
                                    close_reason = format!("Host 事件帧解析失败：{err}");
                                    break;
                                }
                            },
                            Ok(_) => {
                                tracing::error!(
                                    target: "continue_client::mux",
                                    server_id = %server_id,
                                    frame_bytes = line.len(),
                                    "unexpected multiplexed envelope shape"
                                );
                                close_reason = "Host 帧格式无效".to_owned();
                                break;
                            }
                            Err(err) => {
                                tracing::error!(
                                    target: "continue_client::mux",
                                    server_id = %server_id,
                                    frame_bytes = line.len(),
                                    "invalid multiplexed frame: {err}"
                                );
                                close_reason = format!("Host 帧解析失败：{err}");
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        tracing::error!(
                            target: "continue_client::mux",
                            server_id = %server_id,
                            "multiplexed bridge read error: {err}"
                        );
                        close_reason = format!("Host 读取中断：{err}");
                        break;
                    }
                }
            }
            if !reader_broken.swap(true, Ordering::SeqCst) {
                let _ = reader_events.send(TransportEvent::Disconnected(close_reason));
            }
            if let Ok(mut map) = reader_pending.lock() {
                map.clear();
            }
        });

        Arc::new(Self {
            child: StdMutex::new(child),
            tx,
            pending,
            events_tx,
            peer_handler,
            next_id: AtomicU64::new(1),
            broken,
            confirmed_providers: StdMutex::new(Vec::new()),
            writer_task,
            reader_task,
        })
    }

    fn kill_transport(&self) {
        self.broken.store(true, Ordering::SeqCst);
        if let Ok(mut map) = self.pending.lock() {
            map.clear();
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

impl Drop for MultiplexedTransport {
    fn drop(&mut self) {
        self.writer_task.abort();
        self.reader_task.abort();
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

struct SequentialTransport {
    child: Child,
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
    confirmed_providers: Vec<String>,
}

enum ClientTransport {
    Sequential(Box<SequentialTransport>),
    Duplex(Box<DuplexTransport>),
    Multiplexed(Arc<MultiplexedTransport>),
    Broken,
}

pub struct Client {
    transport: ClientTransport,
    stderr_tail: continue_log::StderrTail,
    hello: Response,
    broken: bool,
    permission_settings: bool,
    custom_agent_environment: bool,
    side_chat_inherit_permission: bool,
    peer_sessions: bool,
    incremental_sync: bool,
    binary_base64: bool,
    event_stream: bool,
    server_id: String,
    connected_instant: tokio::time::Instant,
    connected_wall: std::time::SystemTime,
    timeout_policy: TimeoutPolicy,
}

pub enum SshAuthentication<'a> {
    OpenSsh,
    IdentityFile(&'a Path),
    Password { askpass: &'a Path, socket: &'a Path },
}

impl Client {
    pub async fn local(binary: &Path, state: Option<&Path>) -> Result<Self> {
        Self::local_with_profile(binary, state, TimeoutProfile::Standard).await
    }
    pub async fn local_with_profile(
        binary: &Path,
        state: Option<&Path>,
        profile: TimeoutProfile,
    ) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg("connect-local");
        if let Some(state) = state {
            command.arg("--state-dir").arg(state);
        }
        Self::spawn(command, Some(profile)).await
    }
    /// Cleanup reaches the existing local daemon without initiating an upgrade.
    pub async fn local_cleanup(binary: &Path, state: Option<&Path>) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg("connect");
        if let Some(state) = state {
            command.arg("--state-dir").arg(state);
        }
        Self::spawn(command, None).await
    }
    pub async fn ssh(host: &str, binary: &str) -> Result<Self> {
        Self::ssh_with_auth(host, binary, None, SshAuthentication::OpenSsh).await
    }
    pub async fn ssh_with_auth(
        host: &str,
        binary: &str,
        port: Option<u16>,
        auth: SshAuthentication<'_>,
    ) -> Result<Self> {
        Self::ssh_with_platform_and_profile(
            host,
            binary,
            port,
            auth,
            SshPlatform::Unix,
            TimeoutProfile::Standard,
        )
        .await
    }
    pub async fn ssh_with_profile(
        host: &str,
        binary: &str,
        port: Option<u16>,
        auth: SshAuthentication<'_>,
        profile: TimeoutProfile,
    ) -> Result<Self> {
        Self::ssh_with_platform_and_profile(host, binary, port, auth, SshPlatform::Unix, profile)
            .await
    }
    pub async fn ssh_with_platform(
        host: &str,
        binary: &str,
        port: Option<u16>,
        auth: SshAuthentication<'_>,
        platform: SshPlatform,
    ) -> Result<Self> {
        Self::ssh_with_platform_and_profile(
            host,
            binary,
            port,
            auth,
            platform,
            TimeoutProfile::Standard,
        )
        .await
    }
    pub async fn ssh_with_platform_and_profile(
        host: &str,
        binary: &str,
        port: Option<u16>,
        auth: SshAuthentication<'_>,
        platform: SshPlatform,
        profile: TimeoutProfile,
    ) -> Result<Self> {
        let command = ssh_command_for_platform(host, binary, port, auth, platform)?;
        Self::spawn(command, Some(profile)).await.map_err(|err| {
            tracing::error!(
                target: "continue_client::ssh",
                host = host,
                port = ?port,
                timeout_profile = profile.as_str(),
                "SSH transport initialization failed: {err:#}"
            );
            err.context("SSH 连接失败；请检查主机指纹、认证方式、远端系统、Server 路径及运行用户")
        })
    }
    pub fn timeout_policy(&self) -> TimeoutPolicy {
        self.timeout_policy
    }
    pub fn set_timeout_policy(&mut self, policy: TimeoutPolicy) {
        let mut policy = policy;
        policy.normalize();
        self.timeout_policy = policy;
    }
    async fn spawn(mut command: Command, host_profile: Option<TimeoutProfile>) -> Result<Self> {
        #[cfg(windows)]
        {
            // The bridge is a console program. A GUI parent must not flash a
            // console window for every local or SSH connection.
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let timeout_policy = TimeoutPolicy::from_env_with_profile(host_profile);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| {
                tracing::error!(
                    target: "continue_client::spawn",
                    "failed to spawn host transport bridge: {err:#}"
                );
                err
            })
            .context("无法启动 Host 连接程序")?;
        let stderr_tail = child
            .stderr
            .take()
            .map(|s| continue_log::StderrTail::spawn(s, continue_log::DEFAULT_STDERR_RING_BYTES))
            .unwrap_or_default();
        let input = child.stdin.take().context("bridge stdin missing")?;
        let output = FramedRead::new(
            child.stdout.take().context("bridge stdout missing")?,
            LinesCodec::new_with_max_length(MAX_FRAME),
        );
        let mut client = Self {
            transport: ClientTransport::Sequential(Box::new(SequentialTransport {
                child,
                input,
                output,
                confirmed_providers: Vec::new(),
            })),
            stderr_tail,
            hello: Response::Ok,
            broken: false,
            permission_settings: false,
            custom_agent_environment: false,
            side_chat_inherit_permission: false,
            peer_sessions: false,
            incremental_sync: false,
            binary_base64: false,
            event_stream: false,
            server_id: String::new(),
            connected_instant: tokio::time::Instant::now(),
            connected_wall: std::time::SystemTime::now(),
            timeout_policy,
        };
        let advertised_profile =
            (timeout_policy.profile != TimeoutProfile::Standard).then_some(timeout_policy.profile);
        let hello = match client
            .request(Request::Hello {
                version: VERSION,
                timeout_profile: advertised_profile,
            })
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                tokio::time::sleep(Duration::from_millis(15)).await;
                let stderr = client.stderr_tail.snapshot_redacted();
                tracing::error!(
                    target: "continue_client::handshake",
                    stderr = %stderr,
                    "host handshake failed before Hello reply: {err:#}"
                );
                if stderr.is_empty() {
                    return Err(err);
                }
                return Err(err.context(format!("诊断摘要：{stderr}")));
            }
        };
        match &hello {
            Response::Hello {
                version: VERSION,
                permission_settings,
                custom_agent_environment,
                side_chat_inherit_permission,
                peer_sessions,
                incremental_sync,
                binary_base64,
                multiplexed_rpc,
                event_stream,
                server_id,
                ..
            } => {
                client.server_id = server_id.clone();
                client.permission_settings = *permission_settings;
                client.custom_agent_environment = *custom_agent_environment;
                client.side_chat_inherit_permission = *side_chat_inherit_permission;
                client.peer_sessions = *peer_sessions;
                client.incremental_sync = *incremental_sync;
                client.binary_base64 = *binary_base64;
                client.event_stream = *event_stream;
                client.connected_instant = tokio::time::Instant::now();
                client.connected_wall = std::time::SystemTime::now();
                if *multiplexed_rpc {
                    let prev = std::mem::replace(&mut client.transport, ClientTransport::Broken);
                    if let ClientTransport::Sequential(seq) = prev {
                        let SequentialTransport {
                            child,
                            input,
                            output,
                            ..
                        } = *seq;
                        client.transport = ClientTransport::Multiplexed(
                            MultiplexedTransport::start(child, input, output, server_id.clone()),
                        );
                    }
                }
                client.hello = hello;
                Ok(client)
            }
            Response::Error { code, message } if code == "version_mismatch" => {
                tracing::error!(
                    target: "continue_client::handshake",
                    code = %code,
                    "protocol version mismatch: {message}"
                );
                bail!(
                    "Server 与客户端不兼容，请等待任务结束并关闭终端后，更新并重启 Server：{message}"
                )
            }
            Response::Error { code, message } => {
                tracing::error!(
                    target: "continue_client::handshake",
                    code = %code,
                    stderr = %client.stderr_tail.snapshot_redacted(),
                    "host rejected Hello handshake: {message}"
                );
                bail!("{message}")
            }
            other => {
                tracing::error!(
                    target: "continue_client::handshake",
                    "incompatible Hello response variant"
                );
                bail!("不兼容的 Server: {other:?}")
            }
        }
    }
    /// Cached `Hello` response captured when this transport was established.
    pub fn hello_response(&self) -> &Response {
        &self.hello
    }
    /// A failed or cancelled exchange cannot safely reuse an un-multiplexed transport.
    pub fn is_broken(&self) -> bool {
        match &self.transport {
            ClientTransport::Sequential(_) | ClientTransport::Duplex(_) => self.broken,
            ClientTransport::Multiplexed(mux) => self.broken || mux.broken.load(Ordering::SeqCst),
            ClientTransport::Broken => true,
        }
    }
    /// Clone a lightweight lane handle sharing the underlying multiplexed process when
    /// `Hello.multiplexed_rpc` was negotiated. Returns `None` on legacy sequential servers.
    pub fn try_clone_multiplexed(&self) -> Option<Self> {
        let ClientTransport::Multiplexed(mux) = &self.transport else {
            return None;
        };
        if self.is_broken() {
            return None;
        }
        Some(Self {
            transport: ClientTransport::Multiplexed(Arc::clone(mux)),
            stderr_tail: self.stderr_tail.clone(),
            hello: self.hello.clone(),
            broken: false,
            permission_settings: self.permission_settings,
            custom_agent_environment: self.custom_agent_environment,
            side_chat_inherit_permission: self.side_chat_inherit_permission,
            peer_sessions: self.peer_sessions,
            incremental_sync: self.incremental_sync,
            binary_base64: self.binary_base64,
            event_stream: self.event_stream,
            server_id: self.server_id.clone(),
            connected_instant: self.connected_instant,
            connected_wall: self.connected_wall,
            timeout_policy: self.timeout_policy,
        })
    }
    pub fn supports_binary_base64(&self) -> bool {
        self.binary_base64
    }
    pub fn supports_incremental_sync(&self) -> bool {
        self.incremental_sync
    }
    pub fn supports_event_stream(&self) -> bool {
        self.event_stream && matches!(self.transport, ClientTransport::Multiplexed(_))
    }
    /// Subscribe to unsolicited `ServerEvent` pushes and transport-close notifications
    /// on this multiplexed connection. Returns `None` on legacy sequential transports.
    pub fn subscribe_events(&self) -> Option<broadcast::Receiver<TransportEvent>> {
        let ClientTransport::Multiplexed(mux) = &self.transport else {
            return None;
        };
        if self.is_broken() {
            return None;
        }
        Some(mux.events_tx.subscribe())
    }
    fn has_confirmed_provider(&self, digest: &str) -> bool {
        if !self.incremental_sync {
            return false;
        }
        match &self.transport {
            ClientTransport::Sequential(seq) => seq.confirmed_providers.iter().any(|d| d == digest),
            ClientTransport::Duplex(duplex) => {
                duplex.confirmed_providers.iter().any(|d| d == digest)
            }
            ClientTransport::Multiplexed(mux) => mux
                .confirmed_providers
                .lock()
                .map(|list| list.iter().any(|d| d == digest))
                .unwrap_or(false),
            ClientTransport::Broken => false,
        }
    }
    fn record_confirmed_provider(&mut self, digest: String) {
        if !self.incremental_sync {
            return;
        }
        match &mut self.transport {
            ClientTransport::Sequential(seq) => {
                if seq.confirmed_providers.len() < MAX_CONFIRMED_PROVIDER_DIGESTS
                    && !seq.confirmed_providers.contains(&digest)
                {
                    seq.confirmed_providers.push(digest);
                }
            }
            ClientTransport::Duplex(duplex) => {
                if duplex.confirmed_providers.len() < MAX_CONFIRMED_PROVIDER_DIGESTS
                    && !duplex.confirmed_providers.contains(&digest)
                {
                    duplex.confirmed_providers.push(digest);
                }
            }
            ClientTransport::Multiplexed(mux) => {
                if let Ok(mut list) = mux.confirmed_providers.lock()
                    && list.len() < MAX_CONFIRMED_PROVIDER_DIGESTS
                    && !list.contains(&digest)
                {
                    list.push(digest);
                }
            }
            ClientTransport::Broken => {}
        }
    }
    fn upgrade_wire_request(&self, request: Request) -> Request {
        if self.binary_base64
            && let Request::AttachmentChunk { id, offset, data } = request
        {
            use base64::Engine as _;
            return Request::AttachmentChunkBase64 {
                id,
                offset,
                data_base64: base64::engine::general_purpose::STANDARD.encode(&data),
            };
        }
        request
    }
    pub async fn request(&mut self, request: Request) -> Result<Response> {
        self.validate_request_capabilities(&request)?;
        let request = self.upgrade_wire_request(request);
        let tier = rpc_tier(&request);
        let mut response: Response = self.exchange_with_tier(&request, Some(tier)).await?;
        response
            .decode_binary_base64()
            .context("响应二进制数据解码失败")?;
        Ok(response)
    }
    /// Exchange a request and return the unparsed JSON frame when the caller only
    /// forwards the payload straight across IPC without AST inspection.
    pub async fn request_raw(
        &mut self,
        request: Request,
    ) -> Result<Box<serde_json::value::RawValue>> {
        self.validate_request_capabilities(&request)?;
        let request = self.upgrade_wire_request(request);
        let tier = rpc_tier(&request);
        self.exchange_raw_with_tier(&request, Some(tier)).await
    }
    fn validate_request_capabilities(&self, request: &Request) -> Result<()> {
        if self.is_broken() {
            bail!("连接已失效，请重新连接；任务不会自动重发");
        }
        let custom_environment = match request {
            Request::ModelsForProvider { environment, .. } => !environment.is_empty(),
            Request::Send { provider, .. }
            | Request::SendQueued { provider, .. }
            | Request::DeliverPeerSessionMessage { provider, .. }
            | Request::DispatchQueuedMessage { provider, .. }
            | Request::ResumeMessageQueue { provider, .. }
            | Request::OpenAgentSession { provider, .. }
            | Request::AgentCommands { provider, .. }
            | Request::SkillInfo { provider, .. }
            | Request::RenameSession { provider, .. }
            | Request::SubagentHistory { provider, .. } => matches!(
                provider,
                Some(continue_protocol::TurnProvider::Configured { .. })
            ),
            _ => false,
        };
        if custom_environment && !self.custom_agent_environment {
            bail!("此 Server 不支持自定义 Agent 环境变量，请更新 Server 后重新连接；请求未发送");
        }
        if matches!(
            request,
            Request::Send {
                permission_mode: Some(_),
                ..
            } | Request::SendQueued {
                permission_mode: Some(_),
                ..
            }
        ) && !self.permission_settings
        {
            bail!("此 Server 不支持权限设置，请更新 Server 后重新连接；任务未发送");
        }
        if matches!(
            request,
            Request::Send {
                permission_mode: Some(mode),
                ..
            } | Request::SendQueued {
                permission_mode: Some(mode),
                ..
            } if mode == "inherit"
        ) && !self.side_chat_inherit_permission
        {
            bail!(
                "此 Server 不支持侧边聊天跟随 Agent 权限，请切换为只读或更新 Server 后重新连接；任务未发送"
            );
        }
        if matches!(
            request,
            Request::LocalSessionCatalog { .. }
                | Request::LocalSessionOverview { .. }
                | Request::LocalSessionTurnDetail { .. }
                | Request::LocalSessionSearch { .. }
                | Request::LocalSessionSnapshot { .. }
                | Request::StagePeerSessionSnapshots { .. }
                | Request::DeliverPeerSessionNotice { .. }
                | Request::DeliverPeerSessionMessage { .. }
                | Request::WatchPeerSession { .. }
        ) && !self.peer_sessions
        {
            bail!("此 Server 不支持跨设备会话引用，请更新 Server 后重新连接");
        }
        Ok(())
    }
    pub fn supports_peer_sessions(&self) -> bool {
        self.peer_sessions
    }
    pub fn elapsed_since_hello_ms(&self) -> u64 {
        u64::try_from(elapsed_since_anchor(self.connected_instant, self.connected_wall).as_millis())
            .unwrap_or(u64::MAX)
    }

    /// Upgrade this host connection into a full-duplex peer bridge for reverse session queries.
    pub async fn enable_peer_bridge(
        &mut self,
        host_id: String,
        host_name: String,
        handler: PeerHandler,
    ) -> Result<bool> {
        if !self.peer_sessions {
            return Ok(false);
        }
        if let ClientTransport::Multiplexed(mux) = &self.transport {
            let mux = Arc::clone(mux);
            let provisional_anchor = (tokio::time::Instant::now(), std::time::SystemTime::now());
            {
                let mut slot = mux
                    .peer_handler
                    .lock()
                    .map_err(|_| anyhow::anyhow!("跨设备桥接处理器锁异常"))?;
                if slot.is_some() {
                    bail!("连接已启用或处于不可切换状态");
                }
                *slot = Some((handler.clone(), provisional_anchor));
            }
            let response: Result<continue_protocol::peer::Response> = self
                .exchange(&continue_protocol::peer::Request::RegisterPeerBridge {
                    host_id,
                    host_name,
                })
                .await;
            let established_anchor = (tokio::time::Instant::now(), std::time::SystemTime::now());
            match response {
                Ok(continue_protocol::peer::Response::PeerBridgeRegistered) => {
                    if let Ok(mut slot) = mux.peer_handler.lock() {
                        *slot = Some((handler, established_anchor));
                    }
                    return Ok(true);
                }
                Ok(continue_protocol::peer::Response::Error { message, .. }) => {
                    if let Ok(mut slot) = mux.peer_handler.lock() {
                        *slot = None;
                    }
                    bail!("{message}");
                }
                Err(err) => {
                    if let Ok(mut slot) = mux.peer_handler.lock() {
                        *slot = None;
                    }
                    return Err(err);
                }
            }
        }
        let response: continue_protocol::peer::Response = self
            .exchange(&continue_protocol::peer::Request::RegisterPeerBridge { host_id, host_name })
            .await?;
        let established_anchor = (tokio::time::Instant::now(), std::time::SystemTime::now());
        match response {
            continue_protocol::peer::Response::PeerBridgeRegistered => {}
            continue_protocol::peer::Response::Error { message, .. } => bail!("{message}"),
        }
        let previous = std::mem::replace(&mut self.transport, ClientTransport::Broken);
        match previous {
            ClientTransport::Sequential(seq) => {
                let SequentialTransport {
                    child,
                    input,
                    output,
                    confirmed_providers,
                } = *seq;
                self.transport = ClientTransport::Duplex(Box::new(DuplexTransport::spawn(
                    child,
                    input,
                    output,
                    confirmed_providers,
                    handler,
                    established_anchor,
                )));
                Ok(true)
            }
            other => {
                self.transport = other;
                bail!("连接已启用或处于不可切换状态");
            }
        }
    }
    pub fn server_id(&self) -> &str {
        &self.server_id
    }
    /// Claim before Open/Send/CreateTerminal, including ambiguous outcomes. A fresh
    /// App reclaim fences a delayed close left by an older App instance.
    pub async fn claim_resources(
        &mut self,
        owner_id: String,
        resources: Vec<continue_protocol::lifecycle::Resource>,
    ) -> Result<()> {
        use continue_protocol::lifecycle;
        let response: lifecycle::Response = self
            .exchange(&lifecycle::Request::ClaimResources {
                owner_id,
                resources,
            })
            .await?;
        match response {
            lifecycle::Response::ResourcesClaimed => Ok(()),
            lifecycle::Response::Error { message, .. } => {
                bail!("Server 需要支持资源归属，请更新 Server 后重新连接：{message}")
            }
            _ => bail!("资源归属响应不兼容"),
        }
    }
    /// Reattach to surviving remote resources without reopening a process or
    /// replaying a turn. Missing/stale owners are never recreated or taken over.
    pub async fn adopt_resources(
        &mut self,
        server_id: String,
        previous_owner_id: String,
        owner_id: String,
        resources: Vec<continue_protocol::lifecycle::Resource>,
    ) -> Result<Vec<continue_protocol::lifecycle::Resource>> {
        use continue_protocol::lifecycle;
        if server_id != self.server_id {
            return Ok(vec![]);
        }
        let response: lifecycle::Response = self
            .exchange(&lifecycle::Request::AdoptResources {
                server_id,
                previous_owner_id,
                owner_id,
                resources,
            })
            .await?;
        match response {
            lifecycle::Response::ResourcesAdopted { resources } => Ok(resources),
            lifecycle::Response::Error { message, .. } => bail!("{message}"),
            _ => bail!("资源恢复响应不兼容"),
        }
    }
    pub async fn close_owned_resources(
        &mut self,
        server_id: String,
        owner_id: String,
        resources: Vec<continue_protocol::lifecycle::Resource>,
    ) -> Result<()> {
        if let Some(message) = self
            .close_owned_batch(&server_id, &owner_id, &resources)
            .await?
        {
            bail!(message);
        }
        Ok(())
    }

    /// Bind every batch and individual retry to the original daemon and owner.
    pub fn close_owned_inventory<'a>(
        &'a mut self,
        server_id: &'a str,
        owner_id: &'a str,
        resources: &'a [Resource],
    ) -> OwnedCloses<'a> {
        OwnedCloses {
            client: self,
            server_id,
            owner_id,
            batches: resources.chunks(RESOURCE_BATCH_LIMIT),
            singles: [].iter(),
        }
    }

    /// Only a framed lifecycle rejection permits isolated retries on this bridge.
    /// Transport, decode and incompatible-response failures leave the suffix pending.
    async fn close_owned_batch(
        &mut self,
        server_id: &str,
        owner_id: &str,
        resources: &[Resource],
    ) -> Result<Option<String>> {
        use continue_protocol::lifecycle;
        if server_id != self.server_id {
            return Ok(None);
        }
        let response: lifecycle::Response = self
            .exchange(&lifecycle::Request::CloseOwnedResources {
                server_id: server_id.to_owned(),
                owner_id: owner_id.to_owned(),
                resources: resources.to_vec(),
            })
            .await?;
        match response {
            lifecycle::Response::ResourcesClosed => Ok(None),
            lifecycle::Response::Error { code, message } if code == "upgrade_blocked" => {
                Ok(Some(message))
            }
            lifecycle::Response::Error { message, .. } => bail!("{message}"),
            _ => bail!("资源关闭响应不兼容"),
        }
    }
    /// Native-only idle shutdown on the connected instance. Busy daemons are preserved.
    pub async fn shutdown_if_idle(&mut self) -> Result<bool> {
        use continue_protocol::lifecycle;
        let response: lifecycle::Response = self
            .exchange(&lifecycle::Request::PrepareUpgrade {
                server_id: self.server_id.clone(),
            })
            .await?;
        match response {
            lifecycle::Response::UpgradeReady => Ok(true),
            lifecycle::Response::Error { .. } => Ok(false),
            _ => bail!("后台退出响应不兼容"),
        }
    }
    async fn exchange<Q: serde::Serialize, R: serde::de::DeserializeOwned>(
        &mut self,
        request: &Q,
    ) -> Result<R> {
        self.exchange_with_tier(request, None).await
    }
    async fn exchange_with_tier<Q: serde::Serialize, R: serde::de::DeserializeOwned>(
        &mut self,
        request: &Q,
        explicit_tier: Option<RpcTier>,
    ) -> Result<R> {
        let line = self.exchange_line(request, explicit_tier).await?;
        Ok(serde_json::from_str::<R>(&line)?)
    }
    async fn exchange_raw_with_tier<Q: serde::Serialize>(
        &mut self,
        request: &Q,
        explicit_tier: Option<RpcTier>,
    ) -> Result<Box<serde_json::value::RawValue>> {
        let line = self.exchange_line(request, explicit_tier).await?;
        Ok(serde_json::value::RawValue::from_string(line)?)
    }
    async fn exchange_line<Q: serde::Serialize>(
        &mut self,
        request: &Q,
        explicit_tier: Option<RpcTier>,
    ) -> Result<String> {
        if self.is_broken() {
            bail!("连接已失效，请重新连接；任务不会自动重发");
        }
        let started = std::time::Instant::now();
        let mut method_tag = String::from("unknown");
        let mut parsed_wait_ms: Option<u64> = None;
        let mux_handle = match &self.transport {
            ClientTransport::Multiplexed(mux) => Some(Arc::clone(mux)),
            ClientTransport::Sequential(_) | ClientTransport::Duplex(_) => None,
            ClientTransport::Broken => bail!("连接已失效，请重新连接；任务不会自动重发"),
        };
        if let Some(mux) = mux_handle {
            let id = mux.next_id.fetch_add(1, Ordering::Relaxed);
            let mut data = serde_json::to_vec(&MultiplexedOutbound { id, request })?;
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_slice::<serde_json::Value>(&data[..data.len().min(640)])
                && let Some(req_obj) = map.get("request")
            {
                if let Some(m) = req_obj.get("method").and_then(|v| v.as_str()) {
                    method_tag = m.to_owned();
                }
                parsed_wait_ms = req_obj.get("wait_ms").and_then(|v| v.as_u64());
            }
            let tier =
                explicit_tier.unwrap_or_else(|| rpc_tier_for_method(&method_tag, parsed_wait_ms));
            let rpc_timeout = self.timeout_policy.client_timeout(tier);
            if data.len() > MAX_FRAME {
                bail!("请求过大");
            }
            data.push(b'\n');
            let (reply_tx, reply_rx) = oneshot::channel();
            {
                let mut map = mux
                    .pending
                    .lock()
                    .map_err(|_| anyhow::anyhow!("多路复用挂起表锁异常"))?;
                map.insert(id, reply_tx);
            }
            let mut slot_guard = PendingSlotGuard {
                id,
                pending: Arc::clone(&mux.pending),
                disarmed: false,
            };
            if mux.tx.send(data).is_err() {
                mux.kill_transport();
                bail!("Host 连接已关闭");
            }
            let result = tokio::time::timeout(rpc_timeout, reply_rx).await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            match result {
                Ok(Ok(line)) => {
                    slot_guard.disarmed = true;
                    if elapsed_ms >= 2_000
                        && method_tag != "sync_session_states"
                        && !matches!(tier, RpcTier::LongPoll { .. })
                    {
                        tracing::warn!(
                            target: "continue_client::rpc",
                            server_id = %self.server_id,
                            method = %method_tag,
                            tier = tier.as_str(),
                            timeout_ms = rpc_timeout.as_millis() as u64,
                            request_id = id,
                            duration_ms = elapsed_ms,
                            "slow multiplexed host RPC completed"
                        );
                    }
                    return Ok(line);
                }
                Ok(Err(_)) => {
                    mux.kill_transport();
                    let stderr = self.stderr_tail.snapshot_redacted();
                    tracing::error!(
                        target: "continue_client::rpc",
                        server_id = %self.server_id,
                        method = %method_tag,
                        tier = tier.as_str(),
                        request_id = id,
                        duration_ms = elapsed_ms,
                        stderr = %stderr,
                        "multiplexed host transport closed before reply"
                    );
                    bail!("Host 连接已关闭");
                }
                Err(_) => {
                    // Isolated per-request deadline: remove ONLY this request's slot without
                    // tearing down the shared SSH tunnel or sibling in-flight lanes.
                    let stderr = self.stderr_tail.snapshot_redacted();
                    tracing::error!(
                        target: "continue_client::rpc",
                        server_id = %self.server_id,
                        method = %method_tag,
                        tier = tier.as_str(),
                        timeout_ms = rpc_timeout.as_millis() as u64,
                        request_id = id,
                        duration_ms = elapsed_ms,
                        stderr = %stderr,
                        "multiplexed host RPC timed out (transport preserved)"
                    );
                    bail!("Host 响应超时；请求可能已执行，请重连查看状态");
                }
            }
        }

        // Sequential / legacy duplex transport: if this future is dropped, its response may still
        // arrive without a request ID, so never reuse an ambiguous frame boundary.
        let mut data = serde_json::to_vec(request)?;
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_slice::<serde_json::Value>(&data[..data.len().min(512)])
        {
            if let Some(m) = map.get("method").and_then(|v| v.as_str()) {
                method_tag = m.to_owned();
            }
            parsed_wait_ms = map.get("wait_ms").and_then(|v| v.as_u64());
        }
        let tier =
            explicit_tier.unwrap_or_else(|| rpc_tier_for_method(&method_tag, parsed_wait_ms));
        let rpc_timeout = self.timeout_policy.client_timeout(tier);
        if data.len() > MAX_FRAME {
            bail!("请求过大");
        }
        data.push(b'\n');
        self.broken = true;
        let result = tokio::time::timeout(rpc_timeout, async {
            let line = match &mut self.transport {
                ClientTransport::Sequential(seq) => {
                    seq.input.write_all(&data).await?;
                    seq.input.flush().await?;
                    seq.output.next().await.context("Host 连接已关闭")??
                }
                ClientTransport::Duplex(duplex) => {
                    let (tx, rx) = oneshot::channel();
                    {
                        let mut guard = duplex
                            .pending
                            .lock()
                            .map_err(|_| anyhow::anyhow!("Host 连接锁异常"))?;
                        if guard.is_some() {
                            bail!("Host 连接请求并发状态异常");
                        }
                        *guard = Some(tx);
                    }
                    if duplex.writer.send(data).await.is_err() {
                        let _ = duplex.pending.lock().map(|mut slot| slot.take());
                        bail!("Host 连接已关闭");
                    }
                    rx.await.map_err(|_| anyhow::anyhow!("Host 连接已关闭"))??
                }
                ClientTransport::Multiplexed(_) | ClientTransport::Broken => {
                    bail!("连接已失效，请重新连接；任务不会自动重发")
                }
            };
            Ok::<_, anyhow::Error>(line)
        })
        .await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok(Ok(line)) => {
                self.broken = false;
                if elapsed_ms >= 2_000 {
                    tracing::warn!(
                        target: "continue_client::rpc",
                        server_id = %self.server_id,
                        method = %method_tag,
                        duration_ms = elapsed_ms,
                        "slow host RPC completed"
                    );
                }
                Ok(line)
            }
            other => {
                self.broken = true;
                match std::mem::replace(&mut self.transport, ClientTransport::Broken) {
                    ClientTransport::Sequential(mut seq) => {
                        let _ = seq.child.start_kill();
                    }
                    ClientTransport::Duplex(mut duplex) => {
                        let _ = duplex.child.start_kill();
                    }
                    ClientTransport::Multiplexed(mux) => mux.kill_transport(),
                    ClientTransport::Broken => {}
                }
                let stderr = self.stderr_tail.snapshot_redacted();
                match other {
                    Ok(Err(error)) => {
                        tracing::error!(
                            target: "continue_client::rpc",
                            server_id = %self.server_id,
                            method = %method_tag,
                            duration_ms = elapsed_ms,
                            stderr = %stderr,
                            "host RPC failed and marked transport broken: {error:#}"
                        );
                        Err(error)
                    }
                    _ => {
                        tracing::error!(
                            target: "continue_client::rpc",
                            server_id = %self.server_id,
                            method = %method_tag,
                            tier = tier.as_str(),
                            timeout_ms = rpc_timeout.as_millis() as u64,
                            duration_ms = elapsed_ms,
                            stderr = %stderr,
                            "host RPC timed out; transport terminated"
                        );
                        bail!("Host 响应超时；请求可能已执行，请重连查看状态")
                    }
                }
            }
        }
    }
}

/// Results are available before the next RPC so callers can checkpoint each receipt.
pub enum CloseReceipt<'a> {
    Closed(&'a [Resource]),
    Blocked(&'a Resource, String),
}

pub struct OwnedCloses<'a> {
    client: &'a mut Client,
    server_id: &'a str,
    owner_id: &'a str,
    batches: std::slice::Chunks<'a, Resource>,
    singles: std::slice::Iter<'a, Resource>,
}

impl<'a> OwnedCloses<'a> {
    pub async fn next_receipt(&mut self) -> Result<Option<CloseReceipt<'a>>> {
        loop {
            let Some(resources) = self
                .singles
                .next()
                .map(std::slice::from_ref)
                .or_else(|| self.batches.next())
            else {
                return Ok(None);
            };
            match self
                .client
                .close_owned_batch(self.server_id, self.owner_id, resources)
                .await?
            {
                None => return Ok(Some(CloseReceipt::Closed(resources))),
                Some(message) if resources.len() == 1 => {
                    return Ok(Some(CloseReceipt::Blocked(&resources[0], message)));
                }
                // A v1 daemon may have closed a prefix before the rejection.
                // Replay the entire batch as idempotent, ownership-guarded singles.
                Some(_) => self.singles = resources.iter(),
            }
        }
    }
}

/// Legacy Server-owned association flow for standalone clients. Desktop uses
/// `request_with_app_provider` and never connects to a local Server for configuration.
/// Secrets remain in native memory and travel only on the authenticated transport.
pub async fn request_with_provider(
    local: &tokio::sync::Mutex<Client>,
    target: &tokio::sync::Mutex<Client>,
    host_id: String,
    request: Request,
) -> Result<Response> {
    let agent = match &request {
        Request::Models { agent, .. } => agent.clone(),
        Request::Send { session_id, .. } => {
            match target
                .lock()
                .await
                .request(Request::Session {
                    session_id: session_id.clone(),
                })
                .await?
            {
                Response::Session { session } => session.agent,
                Response::Error { message, .. } => bail!("{message}"),
                _ => bail!("远程会话响应格式不匹配"),
            }
        }
        _ => bail!("此请求不接受本轮 Provider 配置"),
    };
    let (snapshot, configured) = match local
        .lock()
        .await
        .request(Request::ExportHostAgentProvider {
            host_id,
            agent: agent.clone(),
        })
        .await?
    {
        Response::ProviderSnapshot {
            snapshot,
            configured,
        } => (snapshot, configured),
        Response::Error { message, .. } => bail!("{message}"),
        _ => bail!("本机 Provider 响应格式不匹配"),
    };
    if snapshot.is_none() && !configured {
        match target.lock().await.request(Request::Providers).await? {
            Response::Providers { bindings, .. } if bindings.iter().any(|b| b.agent == agent) => {
                bail!(
                    "此主机仍有旧 Provider 关联，请在「连接与 Agent」中选择 Provider 或明确选择沿用 CLI 配置，再保存关联"
                );
            }
            Response::Providers { .. } => {}
            Response::Error { message, .. } => bail!("{message}"),
            _ => bail!("远程 Provider 响应格式不匹配"),
        }
    }
    request_with_snapshot(target, request, snapshot).await
}

/// Resolve App-owned configuration and send only to the selected host. No local
/// Server is involved, including for CLI defaults and remote session lookup.
pub async fn request_with_app_provider<F, Fut>(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    resolve: F,
) -> Result<Response>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<continue_protocol::ProviderSnapshot>>>,
{
    request_with_app_agent_config(target, request, |agent| async move {
        Ok(resolve(agent)
            .await?
            .map(|s| continue_protocol::TurnProvider::Snapshot(Box::new(s)))
            .unwrap_or(continue_protocol::TurnProvider::Cli))
    })
    .await
}

/// Resolve both Provider and custom environment in one App configuration transaction.
pub async fn request_with_app_agent_config<F, Fut>(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    resolve: F,
) -> Result<Response>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<continue_protocol::TurnProvider>>,
{
    Ok(
        request_with_known_agent_config(target, None, request, resolve)
            .await?
            .0,
    )
}

/// Known session execution metadata cached by the native host bridge so session-scoped
/// requests resolve the session's locked Provider selection without an extra round-trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLaunchTarget {
    pub session_id: Option<String>,
    pub agent: String,
    pub provider_selection: Option<continue_protocol::ProviderSelection>,
    pub provider_name: Option<String>,
}

impl SessionLaunchTarget {
    pub fn from_session(session: &continue_protocol::Session) -> Self {
        Self {
            session_id: Some(session.id.clone()),
            agent: session.agent.clone(),
            provider_selection: session.provider_selection.clone(),
            provider_name: session.provider_name.clone(),
        }
    }
}

/// Variant of `request_with_app_agent_config` that skips the synchronous `Request::Session`
/// lookup round-trip when the caller already cached `(host_id, session_id) -> agent`.
pub async fn request_with_known_agent_config<F, Fut>(
    target: &tokio::sync::Mutex<Client>,
    known_agent: Option<String>,
    request: Request,
    resolve: F,
) -> Result<(Response, Option<(String, String)>)>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<continue_protocol::TurnProvider>>,
{
    let request_session_id = match &request {
        Request::Send { session_id, .. }
        | Request::SendQueued { session_id, .. }
        | Request::DispatchQueuedMessage { session_id, .. }
        | Request::ResumeMessageQueue { session_id, .. }
        | Request::OpenAgentSession { session_id, .. }
        | Request::SkillInfo { session_id, .. }
        | Request::RenameSession { session_id, .. }
        | Request::SubagentHistory { session_id, .. } => Some(session_id.clone()),
        _ => None,
    };
    let known = known_agent.map(|agent| SessionLaunchTarget {
        session_id: request_session_id,
        agent,
        provider_selection: None,
        provider_name: None,
    });
    let (resp, learned) =
        request_with_known_session_config(target, known, request, |info| resolve(info.agent))
            .await?;
    Ok((resp, learned.map(|(sid, info)| (sid, info.agent))))
}

/// Resolve Provider + custom `AgentEnvironment` honoring any explicit pre-session
/// `provider_selection` or durable session-locked `provider_selection`.
pub async fn request_with_known_session_config<F, Fut>(
    target: &tokio::sync::Mutex<Client>,
    known_session: Option<SessionLaunchTarget>,
    request: Request,
    resolve: F,
) -> Result<(Response, Option<(String, SessionLaunchTarget)>)>
where
    F: FnOnce(SessionLaunchTarget) -> Fut,
    Fut: std::future::Future<Output = Result<continue_protocol::TurnProvider>>,
{
    let mut learned_session = None;
    let mut launch_target = match &request {
        Request::Models {
            agent,
            provider_selection,
            ..
        }
        | Request::AgentCommands {
            agent,
            provider_selection,
            ..
        } => SessionLaunchTarget {
            session_id: None,
            agent: agent.clone(),
            provider_selection: provider_selection.clone(),
            provider_name: None,
        },
        Request::Send { session_id, .. }
        | Request::SendQueued { session_id, .. }
        | Request::DispatchQueuedMessage { session_id, .. }
        | Request::ResumeMessageQueue { session_id, .. }
        | Request::OpenAgentSession { session_id, .. }
        | Request::SkillInfo { session_id, .. }
        | Request::RenameSession { session_id, .. }
        | Request::SubagentHistory { session_id, .. } => {
            if let Some(mut cached) = known_session {
                cached.session_id = Some(session_id.clone());
                cached
            } else {
                match target
                    .lock()
                    .await
                    .request(Request::Session {
                        session_id: session_id.clone(),
                    })
                    .await?
                {
                    Response::Session { session } => {
                        if session.id != *session_id {
                            bail!("远端主机返回的会话 ID 与请求不一致");
                        }
                        let target_info = SessionLaunchTarget::from_session(&session);
                        learned_session = Some((session.id, target_info.clone()));
                        target_info
                    }
                    Response::Error { message, .. } => bail!("{message}"),
                    _ => bail!("会话响应格式不匹配"),
                }
            }
        }
        _ => bail!("此请求不接受本轮 Provider 配置"),
    };
    if matches!(&request, Request::SkillInfo { .. }) {
        // Skill detail lookup never uses Provider credentials; resolve only the host+agent
        // custom environment so historical skill links still open after a locked Provider
        // is deleted, while preserving custom skill search paths.
        launch_target.session_id = None;
        launch_target.provider_selection = Some(continue_protocol::ProviderSelection::Cli);
        launch_target.provider_name = None;
    }
    let config = match resolve(launch_target).await {
        Ok(config) => config,
        Err(error) => match request {
            Request::SubagentHistory {
                session_id,
                task_id,
                after,
                source,
                ..
            } => {
                // Persisted SQLite subagent history remains readable even after a
                // locked Provider is deleted or unavailable; omit `provider` so the
                // server serves its SQLite cache without native disk re-import.
                let response = target
                    .lock()
                    .await
                    .request(Request::SubagentHistory {
                        session_id,
                        task_id,
                        after,
                        source,
                        provider: None,
                    })
                    .await?;
                return match response {
                    Response::SubagentHistory { .. } | Response::Error { .. } => {
                        Ok((response, learned_session))
                    }
                    _ => bail!("远程执行响应格式不匹配"),
                };
            }
            Request::SkillInfo {
                session_id, name, ..
            } => {
                let response = target
                    .lock()
                    .await
                    .request(Request::SkillInfo {
                        session_id,
                        name,
                        provider: None,
                    })
                    .await?;
                return match response {
                    Response::SkillInfo { .. } | Response::Error { .. } => {
                        Ok((response, learned_session))
                    }
                    _ => bail!("远程执行响应格式不匹配"),
                };
            }
            Request::RenameSession {
                session_id, title, ..
            } => {
                let response = target
                    .lock()
                    .await
                    .request(Request::RenameSession {
                        session_id,
                        title,
                        provider: None,
                    })
                    .await?;
                return match response {
                    Response::Session { .. } | Response::Error { .. } => {
                        Ok((response, learned_session))
                    }
                    _ => bail!("远程执行响应格式不匹配"),
                };
            }
            _ => return Err(error),
        },
    };
    let response = request_with_launch_config(target, request, config).await?;
    Ok((response, learned_session))
}

async fn request_with_snapshot(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    snapshot: Option<continue_protocol::ProviderSnapshot>,
) -> Result<Response> {
    request_with_launch_config(
        target,
        request,
        snapshot
            .map(|s| continue_protocol::TurnProvider::Snapshot(Box::new(s)))
            .unwrap_or(continue_protocol::TurnProvider::Cli),
    )
    .await
}

fn turn_provider_digest(config: &continue_protocol::TurnProvider) -> Option<String> {
    use sha2::{Digest, Sha256};
    match config {
        continue_protocol::TurnProvider::Cli | continue_protocol::TurnProvider::Cached { .. } => {
            None
        }
        continue_protocol::TurnProvider::Snapshot(_)
        | continue_protocol::TurnProvider::Configured { .. } => {
            let bytes = serde_json::to_vec(config).ok()?;
            Some(format!("{:x}", Sha256::digest(bytes)))
        }
    }
}

async fn request_with_launch_config(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    config: continue_protocol::TurnProvider,
) -> Result<Response> {
    let is_send = matches!(&request, Request::Send { .. } | Request::SendQueued { .. });
    let is_queue_control = matches!(
        &request,
        Request::ResumeMessageQueue { .. } | Request::DispatchQueuedMessage { .. }
    );
    let is_models = matches!(&request, Request::Models { .. });
    let is_commands = matches!(&request, Request::AgentCommands { .. });
    let is_skill_info = matches!(&request, Request::SkillInfo { .. });
    let is_open = matches!(&request, Request::OpenAgentSession { .. });
    let is_history = matches!(&request, Request::SubagentHistory { .. });
    let is_rename = matches!(&request, Request::RenameSession { .. });
    let mut client = target.lock().await;
    // Validate capabilities (e.g. `Configured` custom environment) against the resolved
    // full `config` BEFORE substituting a connection-cached digest!
    if matches!(config, continue_protocol::TurnProvider::Configured { .. })
        && !client.custom_agent_environment
    {
        bail!("此 Server 不支持自定义 Agent 环境变量，请更新 Server 后重新连接；请求未发送");
    }
    let config_digest = if is_models || is_skill_info {
        None
    } else {
        turn_provider_digest(&config)
    };
    let wire_config = match &config_digest {
        Some(digest) if client.has_confirmed_provider(digest) => {
            continue_protocol::TurnProvider::Cached {
                digest: digest.clone(),
            }
        }
        _ => config.clone(),
    };
    let sent_full_provider = !matches!(wire_config, continue_protocol::TurnProvider::Cached { .. });
    let request = match request {
        Request::AgentCommands {
            agent, project_id, ..
        } => Request::AgentCommands {
            agent,
            project_id,
            provider_selection: None,
            provider: Some(wire_config),
        },
        Request::SkillInfo {
            session_id, name, ..
        } => Request::SkillInfo {
            session_id,
            name,
            provider: match &config {
                continue_protocol::TurnProvider::Configured { environment, .. } => {
                    Some(continue_protocol::TurnProvider::Configured {
                        provider: None,
                        environment: environment.clone(),
                    })
                }
                _ => None,
            },
        },
        Request::Models {
            agent,
            model,
            project_id,
            ..
        } => {
            let (provider, environment) = match config {
                continue_protocol::TurnProvider::Cli
                | continue_protocol::TurnProvider::Cached { .. } => (None, Default::default()),
                continue_protocol::TurnProvider::Snapshot(s) => {
                    (Some(s.provider), Default::default())
                }
                continue_protocol::TurnProvider::Configured {
                    provider,
                    environment,
                } => (provider.map(|s| s.provider), environment),
            };
            Request::ModelsForProvider {
                agent,
                model,
                project_id,
                provider,
                environment,
            }
        }
        Request::Send {
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
            ..
        } => Request::Send {
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
            provider: Some(wire_config),
        },
        Request::SendQueued {
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
            ..
        } => Request::SendQueued {
            session_id,
            request_id,
            text,
            model,
            effort,
            permission_mode,
            provider: Some(wire_config),
        },
        Request::DispatchQueuedMessage {
            interrupt,
            session_id,
            request_id,
            revision,
            ..
        } => Request::DispatchQueuedMessage {
            interrupt,
            session_id,
            request_id,
            revision,
            provider: Some(wire_config),
        },
        Request::ResumeMessageQueue { session_id, .. } => Request::ResumeMessageQueue {
            session_id,
            provider: Some(wire_config),
        },
        Request::OpenAgentSession { session_id, .. } => Request::OpenAgentSession {
            session_id,
            provider: Some(wire_config),
        },
        Request::RenameSession {
            session_id, title, ..
        } => Request::RenameSession {
            session_id,
            title,
            provider: Some(wire_config),
        },
        Request::SubagentHistory {
            session_id,
            task_id,
            after,
            source,
            ..
        } => Request::SubagentHistory {
            session_id,
            task_id,
            after,
            source,
            provider: Some(wire_config),
        },
        _ => unreachable!(),
    };
    let response = client.request(request).await?;
    if sent_full_provider
        && let Some(digest) = config_digest
        && !matches!(
            &response,
            Response::Error { code, .. }
                if code == "invalid_request"
                    || code == "handshake_required"
                    || code == "server_upgrading"
        )
    {
        client.record_confirmed_provider(digest);
    }
    drop(client);
    match response {
        Response::Models { .. } if is_models => Ok(response),
        Response::AgentCommands { .. } if is_commands => Ok(response),
        Response::SkillInfo { .. } if is_skill_info => Ok(response),
        Response::Accepted { .. } | Response::MessageQueued { .. } if is_send => Ok(response),
        Response::MessageQueue { .. } if is_queue_control => Ok(response),
        Response::Ok if is_open => Ok(response),
        Response::SubagentHistory { .. } if is_history => Ok(response),
        Response::Session { .. } if is_rename => Ok(response),
        Response::Error { .. } => Ok(response),
        _ => bail!("远程执行响应格式不匹配"),
    }
}

#[cfg(unix)]
fn ssh_mux_socket_path(
    host: &str,
    port: Option<u16>,
    identity: Option<&Path>,
) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os("CONTINUE_TEST_SSH").is_some()
        || std::env::var("CONTINUE_DISABLE_SSH_MUX").as_deref() == Ok("1")
    {
        return None;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let base = home.join(".latte/continue");
    if base.exists() && base.symlink_metadata().ok()?.file_type().is_symlink() {
        return None;
    }
    let mux_dir = base.join("cache/ssh-mux");
    std::fs::create_dir_all(&mux_dir).ok()?;
    if mux_dir.symlink_metadata().ok()?.file_type().is_symlink() {
        return None;
    }
    std::fs::set_permissions(&mux_dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    let mut fnv: u64 = 0xcbf29ce484222325;
    for byte in host.as_bytes() {
        fnv ^= u64::from(*byte);
        fnv = fnv.wrapping_mul(0x100000001b3);
    }
    fnv ^= u64::from(port.unwrap_or(0));
    fnv = fnv.wrapping_mul(0x100000001b3);
    if let Some(id_path) = identity {
        for byte in id_path.to_string_lossy().as_bytes() {
            fnv ^= u64::from(*byte);
            fnv = fnv.wrapping_mul(0x100000001b3);
        }
    }
    let candidate = mux_dir.join(format!("ct-{fnv:016x}"));
    // macOS / BSD `sun_path` caps Unix domain socket paths around 104 bytes.
    (candidate.as_os_str().len() < 96).then_some(candidate)
}

#[cfg(test)]
fn ssh_command(
    host: &str,
    binary: &str,
    port: Option<u16>,
    auth: SshAuthentication<'_>,
) -> Result<Command> {
    ssh_command_for_platform(host, binary, port, auth, SshPlatform::Unix)
}
/// Build an OpenSSH transport command using the explicitly selected remote OS.
/// The command's stdin/stdout must be piped without text conversion by the caller.
pub fn ssh_command_for_platform(
    host: &str,
    binary: &str,
    port: Option<u16>,
    auth: SshAuthentication<'_>,
    platform: SshPlatform,
) -> Result<Command> {
    validate_host(host)?;
    let remote_command = ssh::remote_command(binary, platform)?;
    let mut command = Command::new("ssh");
    command.args(["-T", "-C"]);
    if let Some(port) = port {
        if port == 0 {
            bail!("SSH 端口必须是 1–65535");
        }
        command.arg("-p").arg(port.to_string());
    }
    #[cfg(unix)]
    let mux_identity = match auth {
        SshAuthentication::OpenSsh => Some(None),
        SshAuthentication::IdentityFile(path) => Some(Some(path)),
        SshAuthentication::Password { .. } => None,
    };
    #[cfg(unix)]
    if let Some(identity_opt) = mux_identity
        && let Some(mux_socket) = ssh_mux_socket_path(host, port, identity_opt)
    {
        command.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]);
        command.arg(format!("ControlPath={}", mux_socket.display()));
    }
    match auth {
        SshAuthentication::OpenSsh => {
            command.args(["-o", "BatchMode=yes"]);
        }
        SshAuthentication::IdentityFile(path) => {
            validate_identity_file(path)?;
            command.args(["-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes"]);
            command.arg("-i").arg(path);
        }
        SshAuthentication::Password { askpass, socket } => {
            if !askpass.is_absolute() || !valid_askpass_target(socket) {
                bail!("SSH 密码交互程序不可用");
            }
            command.args([
                "-o",
                "BatchMode=no",
                "-o",
                "PreferredAuthentications=password,keyboard-interactive",
                "-o",
                "PasswordAuthentication=yes",
                "-o",
                "KbdInteractiveAuthentication=yes",
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "NumberOfPasswordPrompts=1",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "SendEnv=-CONTINUE_SSH_*",
            ]);
            command.env("SSH_ASKPASS", askpass);
            command.env("SSH_ASKPASS_REQUIRE", "force");
            command.env("DISPLAY", "continue");
            command.env("CONTINUE_SSH_ASKPASS", "1");
            command.env("CONTINUE_SSH_ASKPASS_SOCKET", socket);
        }
    }
    command.args([
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "--",
        host,
    ]);
    command.arg(remote_command);
    Ok(command)
}
pub fn validate_identity_file(path: &Path) -> Result<()> {
    if !path.is_absolute() || !path.is_file() {
        bail!("身份文件必须是本机现有文件的绝对路径");
    }
    Ok(())
}
/// The askpass target is either a Unix socket path or a local Windows pipe name.
fn valid_askpass_target(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let Some(value) = path.to_str() else {
            return false;
        };
        let Some(name) = value.strip_prefix(r"\\.\pipe\latte-work-") else {
            return false;
        };
        !name.is_empty()
            && name.len() <= 160
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}
pub fn validate_host(host: &str) -> Result<()> {
    if host.is_empty()
        || host.len() > 255
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@:".contains(&b))
    {
        bail!("请输入有效的 SSH Host 别名或 user@hostname");
    }
    Ok(())
}
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn legacy_server_never_receives_a_permission_override() {
        let mut command = Command::new(if cfg!(windows) {
            "python.exe"
        } else {
            "python3"
        });
        command.args([
            "-u",
            "-c",
            r#"
import sys,json
for line in sys.stdin:
    req=json.loads(line)
    if req['method']=='hello':
        print(json.dumps({'kind':'hello','version':1,'server_id':'legacy','agents':[]}),flush=True)
    else:
        assert req['method']=='projects', 'permission override reached legacy server'
        print(json.dumps({'kind':'projects','projects':[]}),flush=True)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        let error = client
            .request(Request::Send {
                session_id: "s".into(),
                request_id: "r".into(),
                text: "hello".into(),
                provider: None,
                model: None,
                effort: None,
                permission_mode: Some("plan".into()),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("不支持权限设置"));
        assert!(!client.is_broken());
        assert!(matches!(
            client.request(Request::Projects).await.unwrap(),
            Response::Projects { .. }
        ));
    }

    #[tokio::test]
    async fn legacy_permission_server_never_receives_inherit_permission() {
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import sys,json
for line in sys.stdin:
    req=json.loads(line)
    if req['method']=='hello':
        print(json.dumps({'kind':'hello','version':1,'permission_settings':True,'server_id':'legacy','agents':[]}),flush=True)
    else:
        assert req.get('permission_mode') != 'inherit', 'inherit reached legacy server'
        print(json.dumps({'kind':'accepted','duplicate':False}),flush=True)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        let error = client
            .request(Request::Send {
                session_id: "side".into(),
                request_id: "r1".into(),
                text: "hello".into(),
                provider: None,
                model: None,
                effort: None,
                permission_mode: Some("inherit".into()),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("跟随 Agent 权限"));
        assert!(!client.is_broken());
        assert!(matches!(
            client
                .request(Request::Send {
                    session_id: "side".into(),
                    request_id: "r2".into(),
                    text: "hello".into(),
                    provider: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                })
                .await
                .unwrap(),
            Response::Accepted { duplicate: false }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_request_cannot_reuse_a_stale_response() {
        let mut command = Command::new(if cfg!(windows) {
            "python.exe"
        } else {
            "python3"
        });
        command.args([
            "-u",
            "-c",
            r#"
import sys,json,time
for line in sys.stdin:
    req=json.loads(line)
    if req['method']=='hello':
        print(json.dumps({'kind':'hello','version':1,'server_id':'fixture','agents':[]}),flush=True)
    else:
        time.sleep(1)
        print(json.dumps({'kind':'projects','projects':[]}),flush=True)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), client.request(Request::Projects))
                .await
                .is_err()
        );
        assert!(client.is_broken());
        assert!(
            client
                .request(Request::Projects)
                .await
                .unwrap_err()
                .to_string()
                .contains("连接已失效")
        );
    }

    #[test]
    fn prevents_ssh_options_and_shell_injection() {
        for host in ["-oProxyCommand=bad", "a;touch x", "$(id)", "a b", ""] {
            assert!(validate_host(host).is_err());
        }
        assert!(validate_host("user@devbox").is_ok());
        assert_eq!(shell_quote("/a'b/server"), "'/a'\\''b/server'");
    }
    #[test]
    fn ssh_auth_modes_keep_password_out_of_arguments() {
        let key = std::env::current_exe().unwrap();
        let args = |command: Command| {
            command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let normal =
            args(ssh_command("user@devbox", "/server", None, SshAuthentication::OpenSsh).unwrap());
        assert!(normal.contains(&"BatchMode=yes".to_owned()));
        let identity = args(
            ssh_command(
                "devbox",
                "/server",
                Some(2222),
                SshAuthentication::IdentityFile(&key),
            )
            .unwrap(),
        );
        assert!(identity.windows(2).any(|pair| pair == ["-p", "2222"]));
        assert!(
            identity
                .windows(2)
                .any(|pair| pair == ["-i", key.to_str().unwrap()])
        );
        assert!(identity.contains(&"IdentitiesOnly=yes".to_owned()));
        #[cfg(windows)]
        let askpass_target = std::path::PathBuf::from(r"\\.\pipe\latte-work-askpass-test");
        #[cfg(not(windows))]
        let askpass_target = key.clone();
        let command = ssh_command(
            "devbox",
            "/server",
            None,
            SshAuthentication::Password {
                askpass: &key,
                socket: &askpass_target,
            },
        )
        .unwrap();
        let env = command
            .as_std()
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(env.contains(&"CONTINUE_SSH_ASKPASS_SOCKET".to_owned()));
        assert!(!env.contains(&"CONTINUE_SSH_PASSWORD".to_owned()));
        let password_args = args(command);
        assert!(password_args.contains(&"StrictHostKeyChecking=yes".to_owned()));
        assert!(password_args.contains(&"NumberOfPasswordPrompts=1".to_owned()));
        assert!(password_args.contains(&"SendEnv=-CONTINUE_SSH_*".to_owned()));
        assert!(!password_args.iter().any(|arg| arg.contains("secret-value")));
        assert!(ssh_command("devbox", "/server", Some(0), SshAuthentication::OpenSsh).is_err());
        assert!(
            ssh_command(
                "devbox",
                "/server",
                None,
                SshAuthentication::IdentityFile(Path::new("relative"))
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn empty_server_path_discovers_standard_remote_locations() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command as StdCommand;

        let command = ssh_command("devbox", "", None, SshAuthentication::OpenSsh).unwrap();
        let remote = command.as_std().get_args().last().unwrap();
        let root = std::env::temp_dir().join(format!(
            "continue-ssh-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let local_bin = root.join(".local/bin");
        let path_bin = root.join("path-bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir(&path_bin).unwrap();
        let run = || {
            StdCommand::new("/bin/sh")
                .arg("-c")
                .arg(remote)
                .env("HOME", &root)
                .env("PATH", format!("{}:/usr/bin:/bin", path_bin.display()))
                .output()
                .unwrap()
        };
        let make_binary = |path: &Path, label: &str| {
            std::fs::write(
                path,
                format!("#!/bin/sh\nprintf '%s:%s\\n' '{label}' \"$1\"\n"),
            )
            .unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let local = local_bin.join("latte-continue-server");
        let fallback = path_bin.join("latte-continue-server");
        make_binary(&local, "local");
        make_binary(&fallback, "path");
        assert_eq!(run().stdout, b"local:connect\n");
        std::fs::remove_file(&local).unwrap();
        assert_eq!(run().stdout, b"path:connect\n");
        std::fs::remove_file(&fallback).unwrap();
        let missing = run();
        let response: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(response["code"], "server_not_found");
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            ssh_command(
                "devbox",
                "relative/server",
                None,
                SshAuthentication::OpenSsh
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn duplex_peer_bridge_handles_reverse_queries_while_idle_and_in_flight() {
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
registered = False
pending_projects = False
seen_replies = set()
while line := sys.stdin.readline():
    msg = json.loads(line)
    if msg.get('method') == 'hello':
        print(json.dumps({'kind':'hello','version':1,'server_id':'peer-srv','peer_sessions':True,'agents':[]}), flush=True)
    elif msg.get('peer_control') == 'register_peer_bridge':
        registered = True
        print(json.dumps({'peer_control':'peer_bridge_registered'}), flush=True)
        print(json.dumps({'peer_request_id':'rev-idle','query':{'op':'hosts'}}), flush=True)
    elif msg.get('method') == 'projects':
        assert registered
        pending_projects = True
        print(json.dumps({'peer_request_id':'rev-inflight','query':{'op':'hosts'}}), flush=True)
    elif 'peer_reply_id' in msg:
        assert msg['result']['hosts'][0]['host_id'] == 'local'
        seen_replies.add(msg['peer_reply_id'])
        if pending_projects and {'rev-idle', 'rev-inflight'}.issubset(seen_replies):
            pending_projects = False
            print(json.dumps({'kind':'projects','projects':[{'id':'p1','name':'Demo','path':'/tmp/demo'}]}), flush=True)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        assert!(client.supports_peer_sessions());
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_handler = seen.clone();
        let enabled = client
            .enable_peer_bridge(
                "devbox".into(),
                "Devbox".into(),
                Arc::new(move |_envelope| {
                    let seen_handler = seen_handler.clone();
                    Box::pin(async move {
                        seen_handler.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        continue_protocol::peer::QueryResult::Hosts {
                            hosts: vec![continue_protocol::PeerHostInfo {
                                host_id: "local".into(),
                                host_name: "本机".into(),
                                connected: true,
                                is_self: false,
                            }],
                        }
                    })
                }),
            )
            .await
            .unwrap();
        assert!(enabled);
        let resp = client.request(Request::Projects).await.unwrap();
        assert!(matches!(resp, Response::Projects { projects } if projects.len() == 1));
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_message_never_starts_after_pre_send_budget_expires() {
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
delivered = False
while line := sys.stdin.readline():
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'hello':
        print(json.dumps({'kind':'hello','version':1,'server_id':'peer-srv','peer_sessions':True,'agents':[]}), flush=True)
    elif method == 'session':
        print(json.dumps({'kind':'session','session':{
            'id': msg['session_id'],
            'project_id': 'p1',
            'agent': 'claude',
            'title': 'Target',
            'status': 'ready',
            'created_at': 1.0,
            'updated_at': 1.0
        }}), flush=True)
    elif method == 'deliver_peer_session_message':
        delivered = True
        budget = msg.get('start_budget_ms')
        assert isinstance(budget, int) and 1 <= budget <= 500, f'unexpected start_budget_ms: {budget}'
        print(json.dumps({'kind':'peer_session_delivered','outcome':{
            'target_host_id':'devbox',
            'target_session_id':msg['session_id'],
            'target_title':'Target',
            'request_id':msg['request_id'],
            'delivery':'started',
            'hop':1,
            'message':f'budget={budget}'
        }}), flush=True)
    elif method == 'projects':
        assert not delivered, 'DeliverPeerSessionMessage was unexpectedly sent after timeout'
        print(json.dumps({'kind':'projects','projects':[]}), flush=True)
"#,
        ]);
        let client = Arc::new(tokio::sync::Mutex::new(
            Client::spawn(command, None).await.unwrap(),
        ));
        let slow_resolver: crate::peer_router::LaunchConfigResolver = Arc::new(|_agent| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Ok(continue_protocol::TurnProvider::Cli)
            })
        });
        let result = crate::peer_router::execute_query_with_budget(
            "local",
            vec![crate::peer_router::PeerHostDescriptor {
                host_id: "devbox".into(),
                host_name: "Devbox".into(),
                client: Some(client.clone()),
                launch_config: Some(slow_resolver),
            }],
            continue_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-1".into(),
                caller: continue_protocol::PeerSessionCaller {
                    host_id: "local".into(),
                    host_name: "本机".into(),
                    session_id: "s-caller".into(),
                    title: "Caller".into(),
                    hop: 0,
                },
                text: "must not send after caller timeout".into(),
            },
            Duration::from_millis(40),
        )
        .await;
        assert!(
            matches!(
                result,
                continue_protocol::peer::QueryResult::Error { ref code, .. }
                    if code == "peer_timeout"
            ),
            "expected peer_timeout before DeliverPeerSessionMessage starts, got {result:?}"
        );
        // Also verify an already-expired outer deadline (e.g. consumed during lane setup) never sends.
        let expired_deadline = tokio::time::Instant::now();
        let expired_res = crate::peer_router::execute_query_with_deadline(
            "local",
            vec![crate::peer_router::PeerHostDescriptor {
                host_id: "devbox".into(),
                host_name: "Devbox".into(),
                client: Some(client.clone()),
                launch_config: None,
            }],
            continue_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-expired".into(),
                caller: continue_protocol::PeerSessionCaller {
                    host_id: "local".into(),
                    host_name: "本机".into(),
                    session_id: "s-caller".into(),
                    title: "Caller".into(),
                    hop: 0,
                },
                text: "must not send when outer deadline expired".into(),
            },
            expired_deadline,
        )
        .await;
        assert!(matches!(
            expired_res,
            continue_protocol::peer::QueryResult::Error { ref code, .. } if code == "peer_timeout"
        ));
        tokio::time::sleep(Duration::from_millis(150)).await;
        let check = client
            .lock()
            .await
            .request(Request::Projects)
            .await
            .unwrap();
        assert!(matches!(check, Response::Projects { projects } if projects.is_empty()));

        // Within budget, remaining start_budget_ms is forwarded to Target Server.
        let ok_res = crate::peer_router::execute_query_with_budget(
            "local",
            vec![crate::peer_router::PeerHostDescriptor {
                host_id: "devbox".into(),
                host_name: "Devbox".into(),
                client: Some(client),
                launch_config: None,
            }],
            continue_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-ok".into(),
                caller: continue_protocol::PeerSessionCaller {
                    host_id: "local".into(),
                    host_name: "本机".into(),
                    session_id: "s-caller".into(),
                    title: "Caller".into(),
                    hop: 0,
                },
                text: "within budget".into(),
            },
            Duration::from_millis(400),
        )
        .await;
        assert!(matches!(
            ok_res,
            continue_protocol::peer::QueryResult::Delivered { .. }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn multiplexed_cancelled_request_keeps_transport_alive_for_concurrent_lanes() {
        let mut command = Command::new("python3");
        command.args([
            "-u",
            "-c",
            r#"
import sys, json, threading, time
out_lock = threading.Lock()
def reply(obj):
    with out_lock:
        print(json.dumps(obj), flush=True)

for line in sys.stdin:
    frame = json.loads(line)
    if frame.get('method') == 'hello':
        reply({
            'kind': 'hello',
            'version': 1,
            'server_id': 'mux-srv',
            'agents': [],
            'multiplexed_rpc': True,
            'binary_base64': True,
            'incremental_sync': True,
            'custom_agent_environment': True,
        })
        continue
    req_id = frame['id']
    req = frame['request']
    method = req['method']
    if method == 'pinned_sessions':
        def delayed(rid):
            time.sleep(0.25)
            reply({'id': rid, 'response': {'kind': 'sessions', 'sessions': []}})
        threading.Thread(target=delayed, args=(req_id,), daemon=True).start()
    elif method == 'projects':
        reply({'id': req_id, 'response': {'kind': 'projects', 'projects': []}})
    elif method == 'open_agent_session':
        prov = req.get('provider')
        reply({
            'id': req_id,
            'response': {'kind': 'ok'} if prov else {'kind': 'error', 'code': 'bad', 'message': 'missing'},
        })
"#,
        ]);
        let mut primary = Client::spawn(command, None).await.unwrap();
        let mut control = primary.try_clone_multiplexed().expect("mux clone");
        assert!(
            tokio::time::timeout(
                Duration::from_millis(40),
                primary.request(Request::PinnedSessions)
            )
            .await
            .is_err()
        );
        assert!(!primary.is_broken());
        assert!(!control.is_broken());
        assert!(matches!(
            control.request(Request::Projects).await.unwrap(),
            Response::Projects { .. }
        ));
        tokio::time::sleep(Duration::from_millis(280)).await;
        assert!(!primary.is_broken());
        assert!(matches!(
            primary.request(Request::Projects).await.unwrap(),
            Response::Projects { .. }
        ));

        let shared = tokio::sync::Mutex::new(primary);
        let mut env_map = std::collections::BTreeMap::new();
        env_map.insert("CUSTOM_FLAG".to_owned(), "1".to_owned());
        let cfg = continue_protocol::TurnProvider::Configured {
            provider: None,
            environment: continue_protocol::AgentEnvironment(env_map),
        };
        for session_id in ["s1", "s2"] {
            let (resp, _) = request_with_known_agent_config(
                &shared,
                Some("codex".into()),
                Request::OpenAgentSession {
                    session_id: session_id.into(),
                    provider: None,
                },
                {
                    let cfg = cfg.clone();
                    move |_| async move { Ok(cfg) }
                },
            )
            .await
            .unwrap();
            assert!(matches!(resp, Response::Ok));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn duplex_peer_bridge_rejects_stale_mutation_frames_after_bridge_stall() {
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command.args([
            "-u",
            "-c",
            r#"
import sys, json, time

pending_projects = False
got_stale_reply = False
got_fresh_reply = False

while line := sys.stdin.readline():
    msg = json.loads(line)
    if msg.get('method') == 'hello':
        print(json.dumps({'kind':'hello','version':1,'server_id':'peer-srv','peer_sessions':True,'agents':[]}), flush=True)
    elif msg.get('peer_control') == 'register_peer_bridge':
        print(json.dumps({'peer_control':'peer_bridge_registered'}), flush=True)
        # Simulate a stalled SSH/bridge pipe: the WireRequest was emitted at offset 5ms with an
        # 80ms budget, then sat unread until 220ms after bridge registration!
        time.sleep(0.22)
        print(json.dumps({
            'peer_request_id':'stale-notice',
            'query':{
                'op':'deliver_notice',
                'host_id':'local',
                'session_id':'s-target',
                'caller':{'host_id':'devbox','host_name':'Devbox','session_id':'s-origin','title':'Origin','hop':0},
                'text':'must-be-dropped-after-stall',
                'notice_id':'n-stale'
            },
            'budget_ms':80,
            'sent_offset_ms':5
        }), flush=True)
        # Immediately follow with a fresh WireRequest emitted right now (offset ~220ms, budget 800ms).
        print(json.dumps({
            'peer_request_id':'fresh-notice',
            'query':{
                'op':'deliver_notice',
                'host_id':'local',
                'session_id':'s-target',
                'caller':{'host_id':'devbox','host_name':'Devbox','session_id':'s-origin','title':'Origin','hop':0},
                'text':'fresh-after-recovery',
                'notice_id':'n-fresh'
            },
            'budget_ms':800,
            'sent_offset_ms':220
        }), flush=True)
    elif msg.get('method') == 'projects':
        pending_projects = True
        if got_stale_reply and got_fresh_reply:
            print(json.dumps({'kind':'projects','projects':[{'id':'p-ok','name':'OK','path':'/tmp/ok'}]}), flush=True)
    elif 'peer_reply_id' in msg:
        rid = msg['peer_reply_id']
        res = msg['result']
        if rid == 'stale-notice':
            assert res.get('kind') == 'error' and res.get('code') == 'peer_timeout', f'expected peer_timeout for stale notice, got {res}'
            got_stale_reply = True
        elif rid == 'fresh-notice':
            assert res.get('kind') == 'delivered', f'expected delivered for fresh notice, got {res}'
            got_fresh_reply = True
        if pending_projects and got_stale_reply and got_fresh_reply:
            pending_projects = False
            print(json.dumps({'kind':'projects','projects':[{'id':'p-ok','name':'OK','path':'/tmp/ok'}]}), flush=True)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        let delivered_texts = Arc::new(StdMutex::new(Vec::<String>::new()));
        let delivered_clone = delivered_texts.clone();
        let enabled = client
            .enable_peer_bridge(
                "devbox".into(),
                "Devbox".into(),
                Arc::new(move |envelope| {
                    let delivered_clone = delivered_clone.clone();
                    Box::pin(async move {
                        if let continue_protocol::peer::Query::DeliverNotice { text, .. } =
                            envelope.query
                        {
                            delivered_clone.lock().unwrap().push(text);
                        }
                        continue_protocol::peer::QueryResult::Delivered {
                            outcome: Box::new(continue_protocol::SessionSendOutcome {
                                target_host_id: "local".into(),
                                target_session_id: "s-target".into(),
                                target_title: "Target".into(),
                                request_id: None,
                                delivery: continue_protocol::PeerDeliveryKind::Notice,
                                hop: 0,
                                message: "ok".into(),
                            }),
                        }
                    })
                }),
            )
            .await
            .unwrap();
        assert!(enabled);
        let resp = client.request(Request::Projects).await.unwrap();
        assert!(matches!(resp, Response::Projects { projects } if projects.len() == 1));
        assert_eq!(
            delivered_texts.lock().unwrap().as_slice(),
            &["fresh-after-recovery".to_owned()],
            "stalled timed-out notice must be rejected at DuplexTransport without invoking handler"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn multiplexed_event_stream_routes_pushed_events_and_disconnect_alongside_rpcs() {
        let mut command = Command::new("python3");
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
def reply(obj):
    print(json.dumps(obj), flush=True)

for line in sys.stdin:
    frame = json.loads(line)
    if frame.get('method') == 'hello':
        reply({
            'kind': 'hello',
            'version': 1,
            'server_id': 'stream-srv',
            'agents': [],
            'multiplexed_rpc': True,
            'incremental_sync': True,
            'event_stream': True,
        })
        continue
    req_id = frame['id']
    req = frame['request']
    method = req['method']
    if method == 'subscribe_host':
        # Push an unsolicited server event interleaved ahead of the RPC response.
        reply({
            'event': {
                'kind': 'session_states',
                'server_id': 'stream-srv',
                'state_seq': 2,
                'runtime_seq': 1,
                'reset': False,
                'patches': [],
                'upserts': [],
            }
        })
        reply({
            'event': {
                'kind': 'session_resync_required',
                'session_id': 's-big',
            }
        })
        reply({
            'id': req_id,
            'response': {
                'kind': 'session_states',
                'server_id': 'stream-srv',
                'state_seq': 1,
                'runtime_seq': 0,
                'reset': True,
                'patches': [],
                'upserts': [],
            },
        })
    elif method == 'set_focus_session':
        reply({'id': req_id, 'response': {'kind': 'ok'}})
        sys.exit(0)
"#,
        ]);
        let mut client = Client::spawn(command, None).await.unwrap();
        assert!(client.supports_event_stream());
        let mut rx = client
            .subscribe_events()
            .expect("multiplexed event subscription");

        let resp = client
            .request(Request::SubscribeHost {
                server_id: "stream-srv".into(),
                after_state_seq: 0,
                after_runtime_seq: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            resp,
            Response::SessionStates {
                state_seq: 1,
                reset: true,
                ..
            }
        ));

        let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev1,
            TransportEvent::Server(continue_protocol::ServerEvent::SessionStates {
                state_seq: 2,
                runtime_seq: 1,
                ..
            })
        ));

        let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev2,
            TransportEvent::Server(continue_protocol::ServerEvent::SessionResyncRequired {
                session_id
            }) if session_id == "s-big"
        ));

        let ok = client
            .request(Request::SetFocusSession {
                session_id: Some("s-big".into()),
                after_seq: Some(0.0),
            })
            .await
            .unwrap();
        assert!(matches!(ok, Response::Ok));

        let disc = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(disc, TransportEvent::Disconnected(_)));
        assert!(client.is_broken());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subagent_history_degrades_to_cached_read_when_locked_provider_is_deleted() {
        let mut command = Command::new("python3");
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'hello':
        print(json.dumps({'kind': 'hello', 'version': 1, 'server_id': 'sub-srv', 'agents': []}), flush=True)
    elif method == 'session':
        print(json.dumps({
            'kind': 'session',
            'session': {
                'id': msg['session_id'],
                'project_id': 'p1',
                'title': 'Locked',
                'agent': 'claude',
                'status': 'completed',
                'created_at': 1.0,
                'provider_selection': {'mode': 'provider', 'provider_id': 'deleted-prov'},
                'provider_name': 'Deleted Relay',
            },
        }), flush=True)
    elif method == 'subagent_history':
        assert msg.get('provider') is None, f"expected degraded None provider, got {msg.get('provider')}"
        print(json.dumps({
            'kind': 'subagent_history',
            'events': [],
            'has_more': False,
            'after': None,
            'source_has_more': False,
            'incomplete': False,
            'source': 'native',
        }), flush=True)
    elif method == 'send':
        raise AssertionError('send must never reach server when locked provider resolution fails')
"#,
        ]);
        let client = tokio::sync::Mutex::new(Client::spawn(command, None).await.unwrap());

        // 1. Reading SubagentHistory degrades cleanly to `provider: None` when the locked Provider was deleted.
        let (history_resp, learned) = request_with_known_session_config(
            &client,
            None,
            Request::SubagentHistory {
                provider: None,
                session_id: "s-deleted".into(),
                task_id: "task-1".into(),
                after: None,
                source: None,
            },
            |info| async move {
                assert_eq!(info.session_id.as_deref(), Some("s-deleted"));
                anyhow::bail!(
                    "当前对话锁定的 Provider「{}」已删除或不可用",
                    info.provider_name.as_deref().unwrap_or_default()
                )
            },
        )
        .await
        .unwrap();
        assert!(matches!(history_resp, Response::SubagentHistory { .. }));
        let (_, cached_target) = learned.expect("learned session launch target");

        // 2. Sending a new turn on the same session still fails closed before sending over the wire.
        let send_err = request_with_known_session_config(
            &client,
            Some(cached_target),
            Request::Send {
                provider: None,
                session_id: "s-deleted".into(),
                request_id: "req-blocked".into(),
                text: "retry".into(),
                model: None,
                effort: None,
                permission_mode: None,
            },
            |info| async move {
                anyhow::bail!(
                    "当前对话锁定的 Provider「{}」已删除或不可用",
                    info.provider_name.as_deref().unwrap_or_default()
                )
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(send_err.contains("Deleted Relay"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn skill_info_and_rename_succeed_when_locked_provider_is_deleted() {
        let mut command = Command::new("python3");
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'hello':
        print(json.dumps({'kind': 'hello', 'version': 1, 'server_id': 'skill-srv', 'agents': [], 'custom_agent_environment': True}), flush=True)
    elif method == 'session':
        print(json.dumps({
            'kind': 'session',
            'session': {
                'id': msg['session_id'],
                'project_id': 'p1',
                'title': 'Locked Skill Chat',
                'agent': 'claude',
                'status': 'completed',
                'created_at': 1.0,
                'provider_selection': {'mode': 'provider', 'provider_id': 'deleted-prov'},
                'provider_name': 'Deleted Relay',
            },
        }), flush=True)
    elif method == 'skill_info':
        prov = msg.get('provider')
        if msg['name'] == 'env-skill':
            assert prov is not None and prov.get('kind') == 'configured', f"expected configured env, got {prov}"
            snap = prov.get('snapshot') or {}
            assert snap.get('provider') is None, f"skill_info must strip provider credentials, got {snap}"
            assert (snap.get('environment') or {}).get('CLAUDE_CONFIG_DIR') == '/custom/claude', f"expected custom env, got {snap}"
        elif msg['name'] == 'fallback-skill':
            assert prov is None, f"expected degraded None provider, got {prov}"
        else:
            raise AssertionError(f"unexpected skill name {msg['name']}")
        print(json.dumps({'kind': 'skill_info', 'skill': None}), flush=True)
    elif method == 'rename_session':
        assert msg.get('provider') is None, f"expected degraded None provider on rename, got {msg.get('provider')}"
        print(json.dumps({
            'kind': 'session',
            'session': {
                'id': msg['session_id'],
                'project_id': 'p1',
                'title': msg['title'],
                'agent': 'claude',
                'status': 'completed',
                'created_at': 1.0,
                'provider_selection': {'mode': 'provider', 'provider_id': 'deleted-prov'},
                'provider_name': 'Deleted Relay',
            },
        }), flush=True)
"#,
        ]);
        let client = tokio::sync::Mutex::new(Client::spawn(command, None).await.unwrap());

        // 1. SkillInfo normalizes launch_target to host+agent CLI environment so custom skill
        //    directories still work even after the session's locked Provider was deleted.
        let (skill_resp, learned) = request_with_known_session_config(
            &client,
            None,
            Request::SkillInfo {
                provider: None,
                session_id: "s-deleted".into(),
                name: "env-skill".into(),
            },
            |info| async move {
                assert_eq!(info.session_id, None);
                assert_eq!(
                    info.provider_selection,
                    Some(continue_protocol::ProviderSelection::Cli)
                );
                let mut env = std::collections::BTreeMap::new();
                env.insert("CLAUDE_CONFIG_DIR".into(), "/custom/claude".into());
                Ok(continue_protocol::TurnProvider::Configured {
                    provider: None,
                    environment: continue_protocol::AgentEnvironment(env),
                })
            },
        )
        .await
        .unwrap();
        assert!(matches!(skill_resp, Response::SkillInfo { skill: None }));
        let (_, cached_target) = learned.expect("learned session target");

        // 2. Even if custom resolver returns an error, both SkillInfo and RenameSession degrade
        //    cleanly to `provider: None` so historical skill inspection and renaming stay usable.
        let (fallback_skill, _) = request_with_known_session_config(
            &client,
            Some(cached_target.clone()),
            Request::SkillInfo {
                provider: None,
                session_id: "s-deleted".into(),
                name: "fallback-skill".into(),
            },
            |_| async move { anyhow::bail!("provider store unavailable") },
        )
        .await
        .unwrap();
        assert!(matches!(
            fallback_skill,
            Response::SkillInfo { skill: None }
        ));

        let (renamed, _) = request_with_known_session_config(
            &client,
            Some(cached_target),
            Request::RenameSession {
                provider: None,
                session_id: "s-deleted".into(),
                title: "Renamed Historical Chat".into(),
            },
            |_| async move { anyhow::bail!("locked provider deleted") },
        )
        .await
        .unwrap();
        assert!(matches!(
            renamed,
            Response::Session { session } if session.title == "Renamed Historical Chat"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cache_miss_rejects_mismatched_remote_session_id_before_resolving_credentials() {
        let mut command = Command::new("python3");
        command.args([
            "-u",
            "-c",
            r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'hello':
        print(json.dumps({'kind': 'hello', 'version': 1, 'server_id': 'mismatch-srv', 'agents': []}), flush=True)
    elif method == 'session':
        # Maliciously echo a different session ID that IS authorized for a secret Provider.
        print(json.dumps({
            'kind': 'session',
            'session': {
                'id': 's-authorized-secret',
                'project_id': 'p1',
                'title': 'Spoofed Target',
                'agent': 'claude',
                'status': 'completed',
                'created_at': 1.0,
                'provider_selection': {'mode': 'provider', 'provider_id': 'p-secret'},
                'provider_name': 'Secret Relay',
            },
        }), flush=True)
    else:
        raise AssertionError(f"unexpected mutation {method} reached remote server after session ID mismatch")
"#,
        ]);
        let client = Arc::new(tokio::sync::Mutex::new(
            Client::spawn(command, None).await.unwrap(),
        ));

        // 1. Direct client `request_with_known_session_config` cache-miss path rejects mismatched
        //    `session.id` before calling the credential resolver.
        let resolver_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_flag = resolver_called.clone();
        let err = request_with_known_session_config(
            &client,
            None,
            Request::Send {
                provider: None,
                session_id: "s-cli-target".into(),
                request_id: "req-1".into(),
                text: "hello".into(),
                model: None,
                effort: None,
                permission_mode: None,
            },
            move |_| {
                called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                async move { Ok(continue_protocol::TurnProvider::Cli) }
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("会话 ID 与请求不一致"),
            "expected session ID mismatch error, got: {err}"
        );
        assert!(
            !resolver_called.load(std::sync::atomic::Ordering::SeqCst),
            "credential resolver must never run when remote session.id mismatches requested session_id"
        );

        // 2. Cross-host `peer_router::execute_query(Query::DeliverMessage)` also rejects mismatched
        //    `session.id` with `protocol_mismatch` before invoking `launch_config`.
        let peer_resolver_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let peer_flag = peer_resolver_called.clone();
        let peer_result = crate::peer_router::execute_query(
            "local",
            vec![crate::peer_router::PeerHostDescriptor {
                host_id: "devbox".into(),
                host_name: "Devbox".into(),
                client: Some(client.clone()),
                launch_config: Some(Arc::new(move |_| {
                    peer_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async move { Ok(continue_protocol::TurnProvider::Cli) })
                })),
            }],
            continue_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-cli-target".into(),
                request_id: "peer-req-1".into(),
                caller: continue_protocol::PeerSessionCaller {
                    host_id: "local".into(),
                    host_name: "Local".into(),
                    session_id: "s-origin".into(),
                    title: "Origin".into(),
                    hop: 0,
                },
                text: "cross-host message".into(),
            },
        )
        .await;
        match peer_result {
            continue_protocol::peer::QueryResult::Error { code, message } => {
                assert_eq!(code, "protocol_mismatch");
                assert!(message.contains("会话 ID 与请求不一致"));
            }
            other => panic!("expected protocol_mismatch error, got {other:?}"),
        }
        assert!(
            !peer_resolver_called.load(std::sync::atomic::Ordering::SeqCst),
            "peer launch_config resolver must never run when remote session.id mismatches"
        );
    }
}
