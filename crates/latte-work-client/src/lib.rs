//! GUI-independent host connection. An SSH bridge is only a transport, never an agent.
pub mod peer_router;

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, future::BoxFuture};
use latte_work_protocol::lifecycle::{RESOURCE_BATCH_LIMIT, Resource};
use latte_work_protocol::{MAX_FRAME, Request, Response, VERSION};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::codec::{FramedRead, LinesCodec};

#[derive(Debug, Clone)]
pub struct PeerRequestEnvelope {
    pub query: latte_work_protocol::peer::Query,
    pub start_deadline: tokio::time::Instant,
}

pub type PeerHandler = Arc<
    dyn Fn(PeerRequestEnvelope) -> BoxFuture<'static, latte_work_protocol::peer::QueryResult>
        + Send
        + Sync,
>;

struct DuplexTransport {
    writer: mpsc::Sender<Vec<u8>>,
    pending: Arc<StdMutex<Option<oneshot::Sender<Result<String>>>>>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl Drop for DuplexTransport {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

enum Transport {
    Direct {
        input: ChildStdin,
        output: FramedRead<ChildStdout, LinesCodec>,
    },
    Duplex(DuplexTransport),
    Broken,
}

async fn send_peer_reply(
    writer: &mpsc::Sender<Vec<u8>>,
    peer_reply_id: String,
    result: latte_work_protocol::peer::QueryResult,
) {
    let reply = latte_work_protocol::peer::WireReply {
        peer_reply_id: peer_reply_id.clone(),
        result,
    };
    let mut bytes = match serde_json::to_vec(&reply) {
        Ok(bytes) if bytes.len() <= MAX_FRAME => bytes,
        _ => {
            let fallback = latte_work_protocol::peer::WireReply {
                peer_reply_id,
                result: latte_work_protocol::peer::QueryResult::Error {
                    code: "response_too_large".into(),
                    message: "跨设备会话响应超出限制".into(),
                },
            };
            let Ok(bytes) = serde_json::to_vec(&fallback) else {
                return;
            };
            bytes
        }
    };
    bytes.push(b'\n');
    let _ = writer.send(bytes).await;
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

impl DuplexTransport {
    fn spawn(
        mut input: ChildStdin,
        mut output: FramedRead<ChildStdout, LinesCodec>,
        handler: PeerHandler,
        (established_instant, established_wall): (tokio::time::Instant, std::time::SystemTime),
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
                latte_work_protocol::peer::MAX_IN_FLIGHT_QUERIES,
            ));
            loop {
                match output.next().await {
                    Some(Ok(line)) => {
                        if let Ok(wire) =
                            serde_json::from_str::<latte_work_protocol::peer::WireRequest>(&line)
                        {
                            let is_mutation = matches!(
                                wire.query,
                                latte_work_protocol::peer::Query::DeliverMessage { .. }
                                    | latte_work_protocol::peer::Query::DeliverNotice { .. }
                                    | latte_work_protocol::peer::Query::Watch { .. }
                            );
                            let budget = wire.budget_ms.map_or(
                                crate::peer_router::PEER_MUTATION_START_BUDGET,
                                |ms| {
                                    Duration::from_millis(ms)
                                        .min(crate::peer_router::PEER_MUTATION_START_BUDGET)
                                },
                            );
                            let effective_budget = if is_mutation || wire.budget_ms.is_some() {
                                let in_transit =
                                    wire.sent_offset_ms.map_or(Duration::ZERO, |off| {
                                        elapsed_since_anchor(established_instant, established_wall)
                                            .saturating_sub(Duration::from_millis(off))
                                    });
                                match budget.checked_sub(in_transit).filter(|d| !d.is_zero()) {
                                    Some(rem) => rem,
                                    None => {
                                        send_peer_reply(
                                            &reply_writer,
                                            wire.peer_request_id,
                                            latte_work_protocol::peer::QueryResult::Error {
                                                code: "peer_timeout".into(),
                                                message:
                                                    "跨会话请求在桥接通道等待超时，请求未执行；请稍后重试"
                                                        .into(),
                                            },
                                        )
                                        .await;
                                        continue;
                                    }
                                }
                            } else {
                                budget
                            };
                            let envelope = PeerRequestEnvelope {
                                query: wire.query,
                                start_deadline: tokio::time::Instant::now() + effective_budget,
                            };
                            let writer = reply_writer.clone();
                            let handler = handler.clone();
                            match permits.clone().try_acquire_owned() {
                                Ok(permit) => {
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        let result = handler(envelope).await;
                                        send_peer_reply(&writer, wire.peer_request_id, result)
                                            .await;
                                    });
                                }
                                Err(_) => {
                                    send_peer_reply(
                                        &writer,
                                        wire.peer_request_id,
                                        latte_work_protocol::peer::QueryResult::Error {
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
            writer: writer_tx,
            pending,
            reader_task,
            writer_task,
        }
    }
}

pub struct Client {
    child: Child,
    transport: Transport,
    broken: bool,
    permission_settings: bool,
    custom_agent_environment: bool,
    side_chat_inherit_permission: bool,
    peer_sessions: bool,
    server_id: String,
    connected_instant: tokio::time::Instant,
    connected_wall: std::time::SystemTime,
}

pub enum SshAuthentication<'a> {
    OpenSsh,
    IdentityFile(&'a Path),
    Password { askpass: &'a Path, socket: &'a Path },
}

impl Client {
    pub async fn local(binary: &Path, state: Option<&Path>) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg("connect-local");
        if let Some(state) = state {
            command.arg("--state-dir").arg(state);
        }
        Self::spawn(command).await
    }
    /// Cleanup reaches the existing local daemon without initiating an upgrade.
    pub async fn local_cleanup(binary: &Path, state: Option<&Path>) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg("connect");
        if let Some(state) = state {
            command.arg("--state-dir").arg(state);
        }
        Self::spawn(command).await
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
        let command = ssh_command(host, binary, port, auth)?;
        Self::spawn(command)
            .await
            .context("SSH 连接失败；请确认主机指纹已在终端验证，并检查认证方式和远程 Server")
    }
    async fn spawn(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("无法启动 Host 连接程序")?;
        let input = child.stdin.take().context("bridge stdin missing")?;
        let output = FramedRead::new(
            child.stdout.take().context("bridge stdout missing")?,
            LinesCodec::new_with_max_length(MAX_FRAME),
        );
        let mut client = Self {
            child,
            transport: Transport::Direct { input, output },
            broken: false,
            permission_settings: false,
            custom_agent_environment: false,
            side_chat_inherit_permission: false,
            peer_sessions: false,
            server_id: String::new(),
            connected_instant: tokio::time::Instant::now(),
            connected_wall: std::time::SystemTime::now(),
        };
        match client.request(Request::Hello { version: VERSION }).await? {
            Response::Hello {
                version: VERSION,
                permission_settings,
                custom_agent_environment,
                side_chat_inherit_permission,
                peer_sessions,
                server_id,
                ..
            } => {
                client.server_id = server_id;
                client.permission_settings = permission_settings;
                client.custom_agent_environment = custom_agent_environment;
                client.side_chat_inherit_permission = side_chat_inherit_permission;
                client.peer_sessions = peer_sessions;
                client.connected_instant = tokio::time::Instant::now();
                client.connected_wall = std::time::SystemTime::now();
                Ok(client)
            }
            Response::Error { code, message } if code == "version_mismatch" => bail!(
                "Server 与客户端不兼容，请等待任务结束并关闭终端后，更新并重启 Server：{message}"
            ),
            Response::Error { message, .. } => bail!("{message}"),
            other => bail!("不兼容的 Server: {other:?}"),
        }
    }
    /// A failed or cancelled exchange cannot safely reuse this transport.
    pub fn is_broken(&self) -> bool {
        self.broken
    }
    pub async fn request(&mut self, request: Request) -> Result<Response> {
        if self.broken {
            bail!("连接已失效，请重新连接；任务不会自动重发");
        }
        let custom_environment = match &request {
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
                Some(latte_work_protocol::TurnProvider::Configured { .. })
            ),
            _ => false,
        };
        if custom_environment && !self.custom_agent_environment {
            bail!("此 Server 不支持自定义 Agent 环境变量，请更新 Server 后重新连接；请求未发送");
        }
        if matches!(
            &request,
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
            &request,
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
            &request,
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
        self.exchange(&request).await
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
        let response: latte_work_protocol::peer::Response = self
            .exchange(&latte_work_protocol::peer::Request::RegisterPeerBridge {
                host_id,
                host_name,
            })
            .await?;
        let established_anchor = (tokio::time::Instant::now(), std::time::SystemTime::now());
        match response {
            latte_work_protocol::peer::Response::PeerBridgeRegistered => {}
            latte_work_protocol::peer::Response::Error { message, .. } => bail!("{message}"),
        }
        let previous = std::mem::replace(&mut self.transport, Transport::Broken);
        match previous {
            Transport::Direct { input, output } => {
                self.transport = Transport::Duplex(DuplexTransport::spawn(
                    input,
                    output,
                    handler,
                    established_anchor,
                ));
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
        resources: Vec<latte_work_protocol::lifecycle::Resource>,
    ) -> Result<()> {
        use latte_work_protocol::lifecycle;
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
        resources: Vec<latte_work_protocol::lifecycle::Resource>,
    ) -> Result<Vec<latte_work_protocol::lifecycle::Resource>> {
        use latte_work_protocol::lifecycle;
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
        resources: Vec<latte_work_protocol::lifecycle::Resource>,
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
        use latte_work_protocol::lifecycle;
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
        use latte_work_protocol::lifecycle;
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
        if self.broken {
            bail!("连接已失效，请重新连接；任务不会自动重发");
        }
        let mut data = serde_json::to_vec(request)?;
        if data.len() > MAX_FRAME {
            bail!("请求过大");
        }
        data.push(b'\n');
        // If this future is dropped after writing (for example by a quit deadline),
        // its response may still arrive. Never reuse a transport with an ambiguous frame boundary.
        self.broken = true;
        let result = tokio::time::timeout(Duration::from_secs(25), async {
            let line = match &mut self.transport {
                Transport::Direct { input, output } => {
                    input.write_all(&data).await?;
                    input.flush().await?;
                    output.next().await.context("Host 连接已关闭")??
                }
                Transport::Duplex(duplex) => {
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
                Transport::Broken => bail!("连接已失效，请重新连接；任务不会自动重发"),
            };
            Ok::<_, anyhow::Error>(serde_json::from_str::<R>(&line)?)
        })
        .await;
        match result {
            Ok(Ok(response)) => {
                self.broken = false;
                Ok(response)
            }
            other => {
                self.broken = true;
                self.transport = Transport::Broken;
                let _ = self.child.start_kill();
                match other {
                    Ok(Err(error)) => Err(error),
                    _ => bail!("Host 响应超时；请求可能已执行，请重连查看状态"),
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
    Fut: std::future::Future<Output = Result<Option<latte_work_protocol::ProviderSnapshot>>>,
{
    request_with_app_agent_config(target, request, |agent| async move {
        Ok(resolve(agent)
            .await?
            .map(|s| latte_work_protocol::TurnProvider::Snapshot(Box::new(s)))
            .unwrap_or(latte_work_protocol::TurnProvider::Cli))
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
    Fut: std::future::Future<Output = Result<latte_work_protocol::TurnProvider>>,
{
    let agent = match &request {
        Request::Models { agent, .. } | Request::AgentCommands { agent, .. } => agent.clone(),
        Request::Send { session_id, .. }
        | Request::SendQueued { session_id, .. }
        | Request::DispatchQueuedMessage { session_id, .. }
        | Request::ResumeMessageQueue { session_id, .. }
        | Request::OpenAgentSession { session_id, .. }
        | Request::SkillInfo { session_id, .. }
        | Request::RenameSession { session_id, .. }
        | Request::SubagentHistory { session_id, .. } => {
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
                _ => bail!("会话响应格式不匹配"),
            }
        }
        _ => bail!("此请求不接受本轮 Provider 配置"),
    };
    let config = resolve(agent).await?;
    request_with_launch_config(target, request, config).await
}

async fn request_with_snapshot(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    snapshot: Option<latte_work_protocol::ProviderSnapshot>,
) -> Result<Response> {
    request_with_launch_config(
        target,
        request,
        snapshot
            .map(|s| latte_work_protocol::TurnProvider::Snapshot(Box::new(s)))
            .unwrap_or(latte_work_protocol::TurnProvider::Cli),
    )
    .await
}

async fn request_with_launch_config(
    target: &tokio::sync::Mutex<Client>,
    request: Request,
    config: latte_work_protocol::TurnProvider,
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
    let request = match request {
        Request::AgentCommands {
            agent, project_id, ..
        } => Request::AgentCommands {
            agent,
            project_id,
            provider: Some(config),
        },
        Request::SkillInfo {
            session_id, name, ..
        } => Request::SkillInfo {
            session_id,
            name,
            provider: matches!(
                &config,
                latte_work_protocol::TurnProvider::Configured { .. }
            )
            .then_some(config),
        },
        Request::Models {
            agent,
            model,
            project_id,
        } => {
            let (provider, environment) = match config {
                latte_work_protocol::TurnProvider::Cli => (None, Default::default()),
                latte_work_protocol::TurnProvider::Snapshot(s) => {
                    (Some(s.provider), Default::default())
                }
                latte_work_protocol::TurnProvider::Configured {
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
            provider: Some(config),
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
            provider: Some(config),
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
            provider: Some(config),
        },
        Request::ResumeMessageQueue { session_id, .. } => Request::ResumeMessageQueue {
            session_id,
            provider: Some(config),
        },
        Request::OpenAgentSession { session_id, .. } => Request::OpenAgentSession {
            session_id,
            provider: Some(config),
        },
        Request::RenameSession {
            session_id, title, ..
        } => Request::RenameSession {
            session_id,
            title,
            provider: Some(config),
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
            provider: Some(config),
        },
        _ => unreachable!(),
    };
    let response = target.lock().await.request(request).await?;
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

fn ssh_command(
    host: &str,
    binary: &str,
    port: Option<u16>,
    auth: SshAuthentication<'_>,
) -> Result<Command> {
    validate_host(host)?;
    if (!binary.is_empty() && !binary.starts_with('/')) || binary.contains(['\n', '\r', '\0']) {
        bail!("远程 Server 必须是绝对路径");
    }
    let mut command = Command::new("ssh");
    command.arg("-T");
    if let Some(port) = port {
        if port == 0 {
            bail!("SSH 端口必须是 1–65535");
        }
        command.arg("-p").arg(port.to_string());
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
            if !askpass.is_absolute() || !socket.is_absolute() {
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
                "SendEnv=-LATTE_WORK_SSH_*",
            ]);
            command.env("SSH_ASKPASS", askpass);
            command.env("SSH_ASKPASS_REQUIRE", "force");
            command.env("DISPLAY", "latte-work");
            command.env("LATTE_WORK_SSH_ASKPASS", "1");
            command.env("LATTE_WORK_SSH_ASKPASS_SOCKET", socket);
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
    let remote_command = if binary.is_empty() {
        // Noninteractive SSH often omits ~/.local/bin from PATH.
        let discover = r#"if [ -x "$HOME/.local/bin/latte-continue-server" ]; then
  exec "$HOME/.local/bin/latte-continue-server" connect
fi
candidate=$(command -v latte-continue-server 2>/dev/null || true)
if [ -n "$candidate" ] && [ -x "$candidate" ]; then
  exec "$candidate" connect
fi
printf '%s\n' '{"kind":"error","code":"server_not_found","message":"远程未找到 latte-continue-server；请先安装或填写绝对路径"}'"#;
        format!("exec /bin/sh -c {}", shell_quote(discover))
    } else {
        format!("exec {} connect", shell_quote(binary))
    };
    command.arg(remote_command);
    Ok(command)
}
pub fn validate_identity_file(path: &Path) -> Result<()> {
    if !path.is_absolute() || !path.is_file() {
        bail!("身份文件必须是本机现有文件的绝对路径");
    }
    Ok(())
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
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_server_never_receives_a_permission_override() {
        let mut command = Command::new("python3");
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
        let mut client = Client::spawn(command).await.unwrap();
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

    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_permission_server_never_receives_inherit_permission() {
        let mut command = Command::new("python3");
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
        let mut client = Client::spawn(command).await.unwrap();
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
        let mut command = Command::new("python3");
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
        let mut client = Client::spawn(command).await.unwrap();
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
        let command = ssh_command(
            "devbox",
            "/server",
            None,
            SshAuthentication::Password {
                askpass: &key,
                socket: &key,
            },
        )
        .unwrap();
        let env = command
            .as_std()
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(env.contains(&"LATTE_WORK_SSH_ASKPASS_SOCKET".to_owned()));
        assert!(!env.contains(&"LATTE_WORK_SSH_PASSWORD".to_owned()));
        let password_args = args(command);
        assert!(password_args.contains(&"StrictHostKeyChecking=yes".to_owned()));
        assert!(password_args.contains(&"NumberOfPasswordPrompts=1".to_owned()));
        assert!(password_args.contains(&"SendEnv=-LATTE_WORK_SSH_*".to_owned()));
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
            "latte-work-ssh-discovery-{}-{}",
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
        let mut command = Command::new("python3");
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
        let mut client = Client::spawn(command).await.unwrap();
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
                        latte_work_protocol::peer::QueryResult::Hosts {
                            hosts: vec![latte_work_protocol::PeerHostInfo {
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
        let mut command = Command::new("python3");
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
            Client::spawn(command).await.unwrap(),
        ));
        let slow_resolver: crate::peer_router::LaunchConfigResolver = Arc::new(|_agent| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Ok(latte_work_protocol::TurnProvider::Cli)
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
            latte_work_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-1".into(),
                caller: latte_work_protocol::PeerSessionCaller {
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
                latte_work_protocol::peer::QueryResult::Error { ref code, .. }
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
            latte_work_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-expired".into(),
                caller: latte_work_protocol::PeerSessionCaller {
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
            latte_work_protocol::peer::QueryResult::Error { ref code, .. } if code == "peer_timeout"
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
            latte_work_protocol::peer::Query::DeliverMessage {
                host_id: "devbox".into(),
                session_id: "s-target".into(),
                request_id: "req-ok".into(),
                caller: latte_work_protocol::PeerSessionCaller {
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
            latte_work_protocol::peer::QueryResult::Delivered { .. }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn duplex_peer_bridge_rejects_stale_mutation_frames_after_bridge_stall() {
        let mut command = Command::new("python3");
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
        let mut client = Client::spawn(command).await.unwrap();
        let delivered_texts = Arc::new(StdMutex::new(Vec::<String>::new()));
        let delivered_clone = delivered_texts.clone();
        let enabled = client
            .enable_peer_bridge(
                "devbox".into(),
                "Devbox".into(),
                Arc::new(move |envelope| {
                    let delivered_clone = delivered_clone.clone();
                    Box::pin(async move {
                        if let latte_work_protocol::peer::Query::DeliverNotice { text, .. } =
                            envelope.query
                        {
                            delivered_clone.lock().unwrap().push(text);
                        }
                        latte_work_protocol::peer::QueryResult::Delivered {
                            outcome: Box::new(latte_work_protocol::SessionSendOutcome {
                                target_host_id: "local".into(),
                                target_session_id: "s-target".into(),
                                target_title: "Target".into(),
                                request_id: None,
                                delivery: latte_work_protocol::PeerDeliveryKind::Notice,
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
}
