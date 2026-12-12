//! App-owned Provider configuration. No Server connection or Agent installation is required.
pub mod discovery;
mod environment;
mod validation;
use anyhow::{Context, Result, bail};
use continue_protocol::{
    AgentEnvironment, AgentProviderBinding, Provider, ProviderDraft, ProviderSelection,
    ProviderSnapshot, Response, TurnProvider,
};
pub use environment::{validate_agent_environment, validate_agent_environment_for};
use latte_work_platform::{fs::PrivateDir, lock::FileLock};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
pub use validation::validate_provider;
const MAX_CONFIG: u64 = 128 * 1024;
const SESSION_GRANTS_FILE: &str = "host-session-providers.json";
const MAX_SESSION_GRANTS_BYTES: u64 = 16 * 1024 * 1024;
/// Bounded read cap permitted only when migrating an existing `providers.json` that still
/// contains inline `host_session_providers` from intermediate builds; stripped `providers.json`
/// must still serialize within `MAX_CONFIG`.
const MAX_LEGACY_INLINE_CONFIG: u64 = 4 * 1024 * 1024;

type SessionGrantsMap = BTreeMap<String, BTreeMap<String, ProviderSelection>>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LegacyHostSessionProvider {
    session_id: String,
    selection: ProviderSelection,
}

#[derive(Serialize, Deserialize)]
struct SessionGrantsDisk {
    schema: u32,
    /// `host_id -> (session_id -> "" for Cli | "<provider_id>" for Provider)`
    #[serde(default)]
    hosts: BTreeMap<String, BTreeMap<String, String>>,
}

// Keep schema 2 readable so existing App installations migrate without dropping associations.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    synced: bool,
    metadata: Provider,
    credential: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Config {
    schema: u32,
    #[serde(default)]
    bindings: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_id: Option<String>,
    #[serde(default)]
    host_bindings: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    host_authorized_providers: BTreeMap<String, BTreeSet<String>>,
    #[serde(rename = "host_session_providers", default, skip_serializing)]
    legacy_host_session_providers: BTreeMap<String, Vec<LegacyHostSessionProvider>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agent_environments: BTreeMap<String, BTreeMap<String, AgentEnvironment>>,
    providers: Vec<Record>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            schema: 2,
            bindings: BTreeMap::new(),
            active_id: None,
            host_bindings: BTreeMap::new(),
            host_authorized_providers: BTreeMap::new(),
            legacy_host_session_providers: BTreeMap::new(),
            agent_environments: BTreeMap::new(),
            providers: vec![],
        }
    }
}
/// Short-lived transaction: holds an OS lock and reloads configuration for every operation.
/// Intentionally not Debug/Serialize: credentials must never reach the WebView or logs.
pub struct ProviderStore {
    path: PathBuf,
    directory: PrivateDir,
    config: Config,
    session_grants: Arc<SessionGrantsMap>,
    _lock: FileLock,
}

/// Lock-free in-memory snapshot of validated Provider configuration.
/// Holds no OS file descriptor or lock, making it safe to cache across read operations.
/// Intentionally not Debug/Serialize: credentials must never reach the WebView or logs.
#[derive(Clone)]
pub struct ProviderView {
    config: Config,
    session_grants: Arc<SessionGrantsMap>,
}
fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && !latte_work_platform::fs::is_link(&meta) => Ok(true),
        Ok(_) => bail!("Provider 配置路径必须是普通文件"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn open_provider_file(path: &Path) -> Result<std::fs::File> {
    #[cfg(windows)]
    return latte_work_platform::fs::open_private_file(path)
        .context("Provider 配置权限不安全或文件无法打开");
    #[cfg(not(windows))]
    Ok(std::fs::File::open(path)?)
}
fn read_config(path: &Path, allow_legacy_inline_grants: bool) -> Result<Config> {
    regular(path)?;
    let read_limit = if allow_legacy_inline_grants {
        MAX_LEGACY_INLINE_CONFIG
    } else {
        MAX_CONFIG
    };
    let mut bytes = vec![];
    open_provider_file(path)?
        .take(read_limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > read_limit {
        bail!("Provider 配置超出大小限制");
    }
    let mut config: Config =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Provider 配置文件格式无效"))?;
    if bytes.len() as u64 > MAX_CONFIG && config.legacy_host_session_providers.is_empty() {
        bail!("Provider 配置超出大小限制");
    }
    if config.schema == 1 {
        config.schema = 2;
        // Schema 1's global selection only applied to Claude when compatible.
        // Preserve that legacy behavior without consulting any installed Agent.
        if let Some(id) = config.active_id.take()
            && config.providers.iter().any(|record| {
                record.metadata.id == id
                    && record.metadata.protocol
                        == continue_protocol::ProviderProtocol::AnthropicMessages
            })
        {
            config.bindings.insert("claude".into(), id);
        }
        for record in &mut config.providers {
            if record.metadata.revision.is_empty() {
                record.metadata.revision = uuid::Uuid::new_v4().to_string();
            }
        }
    }
    validate_config(&config)?;
    Ok(config)
}
fn read_session_grants(directory: &PrivateDir) -> Result<SessionGrantsMap> {
    let path = directory.path().join(SESSION_GRANTS_FILE);
    if !regular(&path)? {
        return Ok(BTreeMap::new());
    }
    directory.protect_file(SESSION_GRANTS_FILE)?;
    let mut bytes = Vec::new();
    open_provider_file(&path)?
        .take(MAX_SESSION_GRANTS_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SESSION_GRANTS_BYTES {
        bail!("会话 Provider 授权记录超出大小限制");
    }
    let disk: SessionGrantsDisk = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("会话 Provider 授权文件格式无效"))?;
    if disk.schema != 1 {
        bail!("会话 Provider 授权文件版本无效");
    }
    if disk.hosts.len() > 256 {
        bail!("会话授权主机数量超出限制");
    }
    let mut out = SessionGrantsMap::new();
    for (host, sessions) in disk.hosts {
        validate_id(&host)?;
        if host == "local" {
            bail!("本机会话无需单独保存远程主机授权");
        }
        let mut mapped = BTreeMap::new();
        for (session_id, raw_provider) in sessions {
            validate_id(&session_id)?;
            let selection = if raw_provider.is_empty() {
                ProviderSelection::Cli
            } else {
                validate_id(&raw_provider)?;
                ProviderSelection::Provider {
                    provider_id: raw_provider,
                }
            };
            mapped.insert(session_id, selection);
        }
        if !mapped.is_empty() {
            out.insert(host, mapped);
        }
    }
    Ok(out)
}
fn write_session_grants(directory: &PrivateDir, grants: &SessionGrantsMap) -> Result<()> {
    directory.verify()?;
    let path = directory.path().join(SESSION_GRANTS_FILE);
    if grants.len() > 256 {
        bail!("会话授权主机数量超出限制");
    }
    let mut hosts = BTreeMap::new();
    for (host, sessions) in grants {
        validate_id(host)?;
        if host == "local" {
            bail!("本机会话无需单独保存远程主机授权");
        }
        if sessions.is_empty() {
            continue;
        }
        let mut encoded = BTreeMap::new();
        for (session_id, selection) in sessions {
            validate_id(session_id)?;
            let value = match selection {
                ProviderSelection::Cli => String::new(),
                ProviderSelection::Provider { provider_id } => {
                    validate_id(provider_id)?;
                    provider_id.clone()
                }
            };
            encoded.insert(session_id.clone(), value);
        }
        hosts.insert(host.clone(), encoded);
    }
    if hosts.is_empty() && !regular(&path)? {
        return Ok(());
    }
    let bytes = serde_json::to_vec(&SessionGrantsDisk { schema: 1, hosts })?;
    if bytes.len() as u64 > MAX_SESSION_GRANTS_BYTES {
        bail!("会话 Provider 授权记录超出大小限制");
    }
    let mut file = directory.tempfile(".session-grants-", ".tmp")?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    directory.verify()?;
    if regular(&path)? {
        directory.protect_file(SESSION_GRANTS_FILE)?;
    }
    file.persist(&path)
        .map_err(|_| anyhow::anyhow!("无法保存会话 Provider 授权配置"))?;
    Ok(())
}
impl Config {
    fn bindings(&self, host: &str) -> Option<&BTreeMap<String, String>> {
        if host == "local" {
            Some(&self.bindings)
        } else {
            self.host_bindings.get(host)
        }
    }
    fn catalog<'a>(
        &self,
        bindings: impl Iterator<Item = (&'a str, &'a String, &'a String)>,
    ) -> Response {
        Response::Providers {
            providers: self.providers.iter().map(|r| r.metadata.clone()).collect(),
            bindings: bindings
                .map(|(host, agent, id)| AgentProviderBinding {
                    host_id: Some(host.to_owned()),
                    agent: agent.clone(),
                    provider_id: id.clone(),
                    provider_revision: self
                        .providers
                        .iter()
                        .find(|r| &r.metadata.id == id)
                        .expect("validated binding")
                        .metadata
                        .revision
                        .clone(),
                })
                .collect(),
        }
    }
    fn list(&self) -> Response {
        self.catalog(
            self.bindings
                .iter()
                .map(|(agent, id)| ("local", agent, id))
                .chain(self.host_bindings.iter().flat_map(|(host, b)| {
                    b.iter().map(move |(agent, id)| (host.as_str(), agent, id))
                })),
        )
    }
    fn list_for_host(&self, host: &str) -> Result<Response> {
        validate_id(host)?;
        Ok(self.catalog(
            self.bindings(host)
                .into_iter()
                .flat_map(|b| b.iter().map(move |(agent, id)| (host, agent, id))),
        ))
    }
    fn snapshot_for_host(&self, host: &str, agent: &str) -> Result<Option<ProviderSnapshot>> {
        validate_id(host)?;
        validate_id(agent)?;
        self.bindings(host)
            .and_then(|b| b.get(agent))
            .map(|id| {
                let record = self
                    .providers
                    .iter()
                    .find(|r| &r.metadata.id == id)
                    .context("关联的 Provider 不存在")?;
                Ok(ProviderSnapshot {
                    provider: record.metadata.clone(),
                    credential: record.credential.clone(),
                })
            })
            .transpose()
    }
    fn environments_for_host(&self, host: &str) -> Result<BTreeMap<String, AgentEnvironment>> {
        validate_id(host)?;
        Ok(self
            .agent_environments
            .get(host)
            .cloned()
            .unwrap_or_default())
    }
    fn session_provider<'a>(
        session_grants: &'a SessionGrantsMap,
        host: &str,
        session_id: &str,
    ) -> Option<&'a ProviderSelection> {
        session_grants.get(host)?.get(session_id)
    }
    fn is_new_chat_provider_authorized(&self, host: &str, provider_id: &str) -> bool {
        host == "local"
            || self
                .bindings(host)
                .is_some_and(|bindings| bindings.values().any(|bound| bound == provider_id))
            || self
                .host_authorized_providers
                .get(host)
                .is_some_and(|authorized| authorized.contains(provider_id))
    }
    fn is_host_provider_authorized(
        &self,
        session_grants: &SessionGrantsMap,
        host: &str,
        provider_id: &str,
    ) -> bool {
        self.is_new_chat_provider_authorized(host, provider_id)
            || session_grants.get(host).is_some_and(|entries| {
                entries.values().any(|selection| {
                    matches!(
                        selection,
                        ProviderSelection::Provider { provider_id: id } if id == provider_id
                    )
                })
            })
    }
    fn resolve_new_session_selection(
        &self,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<(ProviderSelection, Option<String>)> {
        validate_id(host)?;
        validate_id(agent)?;
        match selection {
            Some(ProviderSelection::Cli) => Ok((ProviderSelection::Cli, None)),
            Some(ProviderSelection::Provider { provider_id }) => {
                validate_id(provider_id)?;
                if !self.is_new_chat_provider_authorized(host, provider_id) {
                    bail!("当前主机未获授权使用所选 Provider 凭据");
                }
                let record = self
                    .providers
                    .iter()
                    .find(|r| &r.metadata.id == provider_id)
                    .with_context(|| {
                        match provider_name_hint.map(str::trim).filter(|s| !s.is_empty()) {
                            Some(name) => format!("所选 Provider「{name}」不存在或已删除"),
                            None => "所选 Provider 不存在或已删除".into(),
                        }
                    })?;
                Ok((
                    ProviderSelection::Provider {
                        provider_id: provider_id.clone(),
                    },
                    Some(record.metadata.name.clone()),
                ))
            }
            None => match self.snapshot_for_host(host, agent)? {
                Some(snapshot) => Ok((
                    ProviderSelection::Provider {
                        provider_id: snapshot.provider.id,
                    },
                    Some(snapshot.provider.name),
                )),
                None => Ok((ProviderSelection::Cli, None)),
            },
        }
    }
    fn launch_for_host(
        &self,
        session_grants: &SessionGrantsMap,
        host: &str,
        agent: &str,
    ) -> Result<TurnProvider> {
        self.launch_for_host_session(session_grants, host, None, agent, None, None)
    }
    fn launch_for_host_selection(
        &self,
        session_grants: &SessionGrantsMap,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        self.launch_for_host_session(
            session_grants,
            host,
            None,
            agent,
            selection,
            provider_name_hint,
        )
    }
    fn launch_for_host_session(
        &self,
        session_grants: &SessionGrantsMap,
        host: &str,
        session_id: Option<&str>,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        validate_id(host)?;
        validate_id(agent)?;
        let authorized_selection = if let Some(sid) = session_id {
            validate_id(sid)?;
            if let Some(recorded) = Self::session_provider(session_grants, host, sid) {
                if selection != Some(recorded) {
                    bail!("远端主机回传的会话 Provider 与本地授权记录不一致，已拒绝下发凭据");
                }
                Some(recorded)
            } else {
                if host != "local" && matches!(selection, Some(ProviderSelection::Provider { .. }))
                {
                    bail!("主机「{host}」上的当前对话未在本地授权使用该 Provider，已拒绝下发凭据");
                }
                selection
            }
        } else {
            if let Some(ProviderSelection::Provider { provider_id }) = selection
                && !self.is_host_provider_authorized(session_grants, host, provider_id)
            {
                bail!("当前主机未获授权使用所选 Provider 凭据");
            }
            selection
        };
        let provider = match authorized_selection {
            None => self.snapshot_for_host(host, agent)?,
            Some(ProviderSelection::Cli) => None,
            Some(ProviderSelection::Provider { provider_id }) => {
                let record = self
                    .providers
                    .iter()
                    .find(|r| &r.metadata.id == provider_id)
                    .with_context(|| {
                        match provider_name_hint.map(str::trim).filter(|s| !s.is_empty()) {
                            Some(name) => {
                                format!("当前对话锁定的 Provider「{name}」已删除或不可用")
                            }
                            None => "所选 Provider 不存在或已删除".into(),
                        }
                    })?;
                Some(ProviderSnapshot {
                    provider: record.metadata.clone(),
                    credential: record.credential.clone(),
                })
            }
        };
        let environment = self
            .agent_environments
            .get(host)
            .and_then(|agents| agents.get(agent))
            .cloned()
            .unwrap_or_default();
        // Keep existing identities byte-for-byte when no overrides are configured.
        if environment.0.is_empty() {
            Ok(provider
                .map(|p| TurnProvider::Snapshot(Box::new(p)))
                .unwrap_or(TurnProvider::Cli))
        } else {
            validate_agent_environment(&environment)?;
            Ok(TurnProvider::Configured {
                provider: provider.map(Box::new),
                environment,
            })
        }
    }
    fn model_endpoint(&self, draft: ProviderDraft) -> Result<discovery::ModelEndpoint> {
        let old = draft
            .id
            .as_ref()
            .and_then(|id| self.providers.iter().find(|p| &p.metadata.id == id));
        let credential = if draft.auth == continue_protocol::ProviderAuth::None {
            String::new()
        } else if let Some(value) = draft.credential {
            value
        } else {
            let old = old.context("请填写 API Key")?;
            if old.metadata.base_url.trim_end_matches('/') != draft.base_url.trim_end_matches('/')
                || old.metadata.auth != draft.auth
                || old.metadata.protocol != draft.protocol
            {
                bail!("地址或协议已更改，请重新填写 API Key 后获取模型");
            }
            old.credential.clone()
        };
        discovery::ModelEndpoint::new(draft.base_url, draft.protocol, draft.auth, credential)
    }
}

impl ProviderView {
    /// Opens `ProviderStore` under its short-lived OS lock, validates/initializes
    /// disk state, and immediately releases `providers.lock` before returning.
    pub fn open(directory: &Path, legacy: Option<&Path>) -> Result<Self> {
        Ok(ProviderStore::open(directory, legacy)?.into_view())
    }
    pub fn list(&self) -> Response {
        self.config.list()
    }
    pub fn list_for_host(&self, host: &str) -> Result<Response> {
        self.config.list_for_host(host)
    }
    pub fn snapshot_for_host(&self, host: &str, agent: &str) -> Result<Option<ProviderSnapshot>> {
        self.config.snapshot_for_host(host, agent)
    }
    pub fn environments_for_host(&self, host: &str) -> Result<BTreeMap<String, AgentEnvironment>> {
        self.config.environments_for_host(host)
    }
    pub fn session_provider(&self, host: &str, session_id: &str) -> Option<&ProviderSelection> {
        Config::session_provider(&self.session_grants, host, session_id)
    }
    pub fn resolve_new_session_selection(
        &self,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<(ProviderSelection, Option<String>)> {
        self.config
            .resolve_new_session_selection(host, agent, selection, provider_name_hint)
    }
    pub fn launch_for_host(&self, host: &str, agent: &str) -> Result<TurnProvider> {
        self.config
            .launch_for_host(&self.session_grants, host, agent)
    }
    pub fn launch_for_host_selection(
        &self,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        self.config.launch_for_host_selection(
            &self.session_grants,
            host,
            agent,
            selection,
            provider_name_hint,
        )
    }
    pub fn launch_for_host_session(
        &self,
        host: &str,
        session_id: Option<&str>,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        self.config.launch_for_host_session(
            &self.session_grants,
            host,
            session_id,
            agent,
            selection,
            provider_name_hint,
        )
    }
    pub fn model_endpoint(&self, draft: ProviderDraft) -> Result<discovery::ModelEndpoint> {
        self.config.model_endpoint(draft)
    }
}

impl ProviderStore {
    /// Open App-owned storage without starting a daemon. Windows uses a dedicated
    /// private child so unrelated App files keep their existing permissions.
    /// Import the old App file, then the supplied legacy file, only when the new
    /// configuration is absent. Migration sources are never modified; unsafe
    /// Windows permissions and invalid configuration fail closed before import.
    pub fn open(directory: &Path, legacy: Option<&Path>) -> Result<Self> {
        #[cfg(windows)]
        let old_app_path = directory.join("providers.json");
        #[cfg(windows)]
        let directory = {
            let root = latte_work_platform::fs::prepare_state_dir(directory)?;
            PrivateDir::prepare(&root.join("private-providers"))?
        };
        #[cfg(not(windows))]
        let directory = PrivateDir::prepare(directory)?;
        let lock_path = directory.path().join("providers.lock");
        regular(&lock_path)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let lock = loop {
            match FileLock::try_acquire(&lock_path) {
                Ok(guard) => break guard,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    bail!("Provider 配置正被其他窗口使用，请重试")
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(error).context("无法获取 Provider 配置锁");
                }
            }
        };
        directory.verify()?;
        let path = directory.path().join("providers.json");
        let exists = regular(&path)?;
        #[cfg(windows)]
        let legacy = if !exists && regular(&old_app_path)? {
            Some(old_app_path.as_path())
        } else {
            legacy
        };
        let mut config = if exists {
            read_config(&path, true)?
        } else if let Some(legacy) = legacy.filter(|p| p != &path) {
            if regular(legacy)? {
                read_config(legacy, false)?
            } else {
                Config::default()
            }
        } else {
            Config::default()
        };
        let mut grants = read_session_grants(&directory)?;
        let migrated_inline_grants = !config.legacy_host_session_providers.is_empty();
        if migrated_inline_grants {
            for (host, entries) in std::mem::take(&mut config.legacy_host_session_providers) {
                let host_map = grants.entry(host).or_default();
                for entry in entries {
                    host_map.entry(entry.session_id).or_insert(entry.selection);
                }
            }
            if serde_json::to_vec_pretty(&config)?.len() as u64 > MAX_CONFIG {
                bail!("Provider 配置超出大小限制");
            }
            write_session_grants(&directory, &grants)?;
        }
        let mut store = Self {
            path,
            directory,
            config,
            session_grants: Arc::new(grants),
            _lock: lock,
        };
        if !exists || migrated_inline_grants {
            store.persist(store.config.clone())?;
        } else {
            store.directory.protect_file("providers.json")?;
        }
        Ok(store)
    }
    /// Drops the exclusive OS file lock immediately and returns a lock-free read view.
    pub fn into_view(self) -> ProviderView {
        ProviderView {
            config: self.config,
            session_grants: self.session_grants,
        }
    }
    /// Clones a lock-free read view from the store's current validated state.
    pub fn view(&self) -> ProviderView {
        ProviderView {
            config: self.config.clone(),
            session_grants: Arc::clone(&self.session_grants),
        }
    }
    /// Includes every association so a Provider in use cannot be offered for deletion.
    pub fn list(&self) -> Response {
        self.config.list()
    }
    pub fn list_for_host(&self, host: &str) -> Result<Response> {
        self.config.list_for_host(host)
    }
    pub fn snapshot_for_host(&self, host: &str, agent: &str) -> Result<Option<ProviderSnapshot>> {
        self.config.snapshot_for_host(host, agent)
    }
    pub fn environments_for_host(&self, host: &str) -> Result<BTreeMap<String, AgentEnvironment>> {
        self.config.environments_for_host(host)
    }
    pub fn save_environment_for(
        &mut self,
        host: &str,
        agent: &str,
        environment: AgentEnvironment,
        syntax: continue_protocol::PathSyntax,
    ) -> Result<AgentEnvironment> {
        validate_agent_environment_for(&environment, syntax)?;
        self.save_environment(host, agent, environment)
    }
    pub fn save_environment(
        &mut self,
        host: &str,
        agent: &str,
        environment: AgentEnvironment,
    ) -> Result<AgentEnvironment> {
        validate_id(host)?;
        validate_id(agent)?;
        validate_agent_environment(&environment)?;
        let mut next = self.config.clone();
        if environment.0.is_empty() {
            if let Some(agents) = next.agent_environments.get_mut(host) {
                agents.remove(agent);
                if agents.is_empty() {
                    next.agent_environments.remove(host);
                }
            }
        } else {
            next.agent_environments
                .entry(host.into())
                .or_default()
                .insert(agent.into(), environment.clone());
        }
        self.persist(next)?;
        Ok(environment)
    }
    pub fn session_provider(&self, host: &str, session_id: &str) -> Option<&ProviderSelection> {
        Config::session_provider(&self.session_grants, host, session_id)
    }
    pub fn resolve_new_session_selection(
        &self,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<(ProviderSelection, Option<String>)> {
        self.config
            .resolve_new_session_selection(host, agent, selection, provider_name_hint)
    }
    pub fn authorize_host_provider(&mut self, host: &str, provider_id: &str) -> Result<()> {
        validate_id(host)?;
        validate_id(provider_id)?;
        if !self
            .config
            .providers
            .iter()
            .any(|r| r.metadata.id == provider_id)
        {
            bail!("Provider 不存在");
        }
        if host == "local" {
            return Ok(());
        }
        if self
            .config
            .host_authorized_providers
            .get(host)
            .is_some_and(|set| set.contains(provider_id))
        {
            return Ok(());
        }
        let mut next = self.config.clone();
        next.host_authorized_providers
            .entry(host.into())
            .or_default()
            .insert(provider_id.into());
        self.persist(next)?;
        Ok(())
    }
    pub fn record_host_session_provider(
        &mut self,
        host: &str,
        session_id: &str,
        selection: ProviderSelection,
    ) -> Result<()> {
        validate_id(host)?;
        validate_id(session_id)?;
        if let ProviderSelection::Provider { provider_id } = &selection {
            validate_id(provider_id)?;
            if !self
                .config
                .is_host_provider_authorized(&self.session_grants, host, provider_id)
            {
                bail!("当前主机未获授权使用所选 Provider 凭据");
            }
            if !self
                .config
                .providers
                .iter()
                .any(|r| &r.metadata.id == provider_id)
            {
                bail!("Provider 不存在");
            }
        }
        if host == "local" {
            return Ok(());
        }
        if let Some(existing) = Config::session_provider(&self.session_grants, host, session_id) {
            if existing == &selection {
                return Ok(());
            }
            bail!("当前对话已存在锁定的本地 Provider 授权记录，不能覆盖");
        }
        let mut next_grants = (*self.session_grants).clone();
        next_grants
            .entry(host.into())
            .or_default()
            .insert(session_id.into(), selection);
        write_session_grants(&self.directory, &next_grants)?;
        self.session_grants = Arc::new(next_grants);
        Ok(())
    }
    pub fn launch_for_host(&self, host: &str, agent: &str) -> Result<TurnProvider> {
        self.config
            .launch_for_host(&self.session_grants, host, agent)
    }
    pub fn launch_for_host_selection(
        &self,
        host: &str,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        self.config.launch_for_host_selection(
            &self.session_grants,
            host,
            agent,
            selection,
            provider_name_hint,
        )
    }
    pub fn launch_for_host_session(
        &self,
        host: &str,
        session_id: Option<&str>,
        agent: &str,
        selection: Option<&ProviderSelection>,
        provider_name_hint: Option<&str>,
    ) -> Result<TurnProvider> {
        self.config.launch_for_host_session(
            &self.session_grants,
            host,
            session_id,
            agent,
            selection,
            provider_name_hint,
        )
    }
    pub fn bind(&mut self, host: &str, agent: &str, id: Option<String>) -> Result<Response> {
        validate_id(host)?;
        validate_id(agent)?;
        let mut next = self.config.clone();
        let bindings = if host == "local" {
            &mut next.bindings
        } else {
            next.host_bindings.entry(host.into()).or_default()
        };
        if let Some(id) = id {
            bindings.insert(agent.into(), id);
        } else {
            bindings.remove(agent);
        }
        self.persist(next)?;
        self.list_for_host(host)
    }
    pub fn forget_host(&mut self, host: &str) -> Result<()> {
        validate_id(host)?;
        let mut next = self.config.clone();
        if host == "local" {
            next.bindings.clear();
        } else {
            next.host_bindings.remove(host);
            next.host_authorized_providers.remove(host);
            if self.session_grants.contains_key(host) {
                let mut next_grants = (*self.session_grants).clone();
                next_grants.remove(host);
                write_session_grants(&self.directory, &next_grants)?;
                self.session_grants = Arc::new(next_grants);
            }
        }
        next.agent_environments.remove(host);
        self.persist(next)?;
        Ok(())
    }
    fn bound(&self, id: &str) -> bool {
        self.config
            .bindings
            .values()
            .chain(self.config.host_bindings.values().flat_map(|b| b.values()))
            .any(|value| value == id)
    }
    pub fn delete(&mut self, id: &str) -> Result<Response> {
        let mut next = self.config.clone();
        next.providers.retain(|r| r.metadata.id != id);
        next.bindings.retain(|_, provider| provider != id);
        for bindings in next.host_bindings.values_mut() {
            bindings.retain(|_, provider| provider != id);
        }
        next.host_bindings
            .retain(|_, bindings| !bindings.is_empty());
        for authorized in next.host_authorized_providers.values_mut() {
            authorized.remove(id);
        }
        next.host_authorized_providers
            .retain(|_, authorized| !authorized.is_empty());
        if next.active_id.as_deref() == Some(id) {
            next.active_id = None;
        }
        self.persist(next)
    }
    fn persist(&mut self, config: Config) -> Result<Response> {
        validate_config(&config)?;
        let bytes = serde_json::to_vec_pretty(&config)?;
        if bytes.len() as u64 > MAX_CONFIG {
            bail!("Provider 配置超出大小限制");
        }
        self.directory.verify()?;
        if regular(&self.path)? {
            self.directory.protect_file("providers.json")?;
        }
        let mut file = self.directory.tempfile("providers-", ".json")?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        self.directory.verify()?;
        if regular(&self.path)? {
            self.directory.protect_file("providers.json")?;
        }
        file.persist(&self.path)
            .map_err(|_| anyhow::anyhow!("无法保存 Provider 配置"))?;
        self.config = config;
        Ok(self.list())
    }
    pub fn model_endpoint(&self, draft: ProviderDraft) -> Result<discovery::ModelEndpoint> {
        self.config.model_endpoint(draft)
    }
    pub fn save(&mut self, mut draft: ProviderDraft) -> Result<Response> {
        draft.name = draft.name.trim().to_owned();
        draft.base_url = draft.base_url.trim().trim_end_matches('/').to_owned();
        draft.model = draft.model.trim().to_owned();
        draft.models = draft
            .models
            .into_iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        draft.models.sort();
        draft.models.dedup();
        draft.models_1m = draft
            .models_1m
            .into_iter()
            .map(|m| m.trim().to_owned())
            .collect();
        draft.models_1m.sort();
        draft.models_1m.dedup();
        let existing = match &draft.id {
            Some(id) => Some(
                self.config
                    .providers
                    .iter()
                    .find(|r| &r.metadata.id == id)
                    .context("Provider 不存在")?,
            ),
            None => None,
        };
        if let Some(old) = existing
            && draft.auth != continue_protocol::ProviderAuth::None
            && draft.credential.is_none()
            && (old.metadata.base_url != draft.base_url || old.metadata.auth != draft.auth)
        {
            bail!("更改地址或认证方式时，请重新填写凭据");
        }
        if let Some(old) = existing
            && old.metadata.protocol != draft.protocol
            && self.bound(&old.metadata.id)
        {
            bail!("请先解除 Provider 关联，再更改接口协议");
        }
        let credential = if draft.auth == continue_protocol::ProviderAuth::None {
            String::new()
        } else {
            draft
                .credential
                .take()
                .or_else(|| existing.map(|r| r.credential.clone()))
                .context("请填写 Provider 凭据")?
        };
        let metadata = Provider {
            models_1m: draft.models_1m,
            id: draft.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            name: draft.name,
            protocol: draft.protocol,
            base_url: draft.base_url,
            model: draft.model,
            models: draft.models,
            model_labels: draft.model_labels,
            auth: draft.auth,
            has_credential: !credential.is_empty(),
            revision: uuid::Uuid::new_v4().to_string(),
        };
        validate_provider(&metadata, &credential)?;
        let mut next = self.config.clone();
        let record = Record {
            synced: false,
            metadata,
            credential,
        };
        if let Some(old) = next
            .providers
            .iter_mut()
            .find(|r| r.metadata.id == record.metadata.id)
        {
            *old = record;
        } else {
            next.providers.push(record);
        }
        self.persist(next)
    }
}
fn validate_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 255 || id.chars().any(char::is_control) {
        bail!("主机或 Agent ID 无效");
    }
    Ok(())
}
fn validate_config(config: &Config) -> Result<()> {
    if config.schema != 2 || config.providers.len() > 16 {
        bail!("Provider 配置版本或数量无效（最多 16 个）");
    }
    let mut ids = std::collections::HashSet::new();
    for record in &config.providers {
        validate_provider(&record.metadata, &record.credential)?;
        if !ids.insert(&record.metadata.id) {
            bail!("Provider ID 重复");
        }
    }
    if config.host_bindings.len() > 256 {
        bail!("主机关联数量超出限制");
    }
    for host in config.host_bindings.keys() {
        validate_id(host)?;
        if host == "local" {
            bail!("本机关联应使用 bindings 字段");
        }
    }
    for (agent, id) in config
        .bindings
        .iter()
        .chain(config.host_bindings.values().flat_map(|b| b.iter()))
    {
        validate_id(agent)?;
        if !ids.contains(id) {
            bail!("关联的 Provider 不存在");
        }
    }
    if config.agent_environments.len() > 256 {
        bail!("环境变量配置的主机数量超出限制");
    }
    for (host, agents) in &config.agent_environments {
        validate_id(host)?;
        if agents.len() > 64 {
            bail!("环境变量配置的 Agent 数量超出限制");
        }
        for (agent, environment) in agents {
            validate_id(agent)?;
            environment::validate_stored_agent_environment(environment)?;
        }
    }
    if config.host_authorized_providers.len() > 256 {
        bail!("授权主机数量超出限制");
    }
    for (host, authorized) in &config.host_authorized_providers {
        validate_id(host)?;
        if host == "local" {
            bail!("本机关联无需单独保存远程主机授权");
        }
        for id in authorized {
            validate_id(id)?;
            if !ids.contains(id) {
                bail!("授权的 Provider 不存在");
            }
        }
    }
    if config.legacy_host_session_providers.len() > 256 {
        bail!("会话授权主机数量超出限制");
    }
    for (host, sessions) in &config.legacy_host_session_providers {
        validate_id(host)?;
        if host == "local" {
            bail!("本机会话无需单独保存远程主机授权");
        }
        let mut seen = std::collections::HashSet::with_capacity(sessions.len());
        for entry in sessions {
            validate_id(&entry.session_id)?;
            if !seen.insert(&entry.session_id) {
                bail!("会话 Provider 授权记录重复");
            }
            if let ProviderSelection::Provider { provider_id } = &entry.selection {
                validate_id(provider_id)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
