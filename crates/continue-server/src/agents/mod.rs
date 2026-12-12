//! Protocol adapters translate native agent messages; they do not own storage or UI.
mod adapter;
mod agy;
mod app_server;
pub(crate) mod claude;
mod claude_models;
mod claude_sessions;
pub(crate) mod claude_skills;
pub(crate) mod codex;
pub(crate) mod codex_jobs;
mod codex_skills;
pub use codex_skills::{CommandSkillCache, NativeSkillEntry};
pub(crate) mod codex_title;
mod opencode;
mod process_io;
mod titles;
pub(crate) mod traex;
pub use adapter::Sideband;
pub use adapter::{Action, AgentAdapter, AgentCommand, Input, TransportLifetime};
pub(crate) mod cursor;
use anyhow::{Context, Result, bail};

#[derive(Default)]
struct ToolImages {
    count: usize,
    bytes: usize,
}

impl ToolImages {
    fn inline(&mut self, mime: &str, data: &str) -> serde_json::Value {
        if matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) && !data.is_empty()
            && self.bytes + data.len() <= 384 * 1024
            && self.count < 4
            && data
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            self.count += 1;
            self.bytes += data.len();
            serde_json::json!({"type":"image", "mime_type":mime, "data_base64":data})
        } else {
            serde_json::json!({"type":"text", "text":"图片未展示：格式不支持或内容超过预览上限。"})
        }
    }
}
pub(crate) use agy::commands as agy_commands;
pub(crate) use cursor::commands as cursor_commands;
pub(crate) use opencode::commands as opencode_commands;
#[allow(clippy::too_many_arguments)]
pub(crate) async fn opencode_child_history(
    binary: &str,
    cwd: &std::path::Path,
    former_paths: &[String],
    parent: &str,
    child: &str,
    known_children: &std::collections::HashSet<String>,
    session_id: &str,
    config: &crate::providers::LaunchConfig,
) -> Result<Option<ChildHistoryPage>> {
    let _permit = child_read_permit()?;
    opencode::child_history(
        binary,
        cwd,
        former_paths,
        parent,
        child,
        known_children,
        session_id,
        config,
    )
    .await
}
pub type ChildTranscript = (Vec<continue_protocol::Event>, bool);
pub fn normalize_history_event(
    agent: &str,
    mut event: continue_protocol::EventKind,
) -> continue_protocol::EventKind {
    if agent == "claude"
        && let continue_protocol::EventKind::ToolResult { content, .. } = &mut event
    {
        *content = claude::tool_content(std::mem::take(content));
    }
    event
}
#[cfg(test)]
mod image_tests {
    use super::*;
    #[test]
    fn image_outputs_have_one_agent_neutral_bounded_contract() {
        let image = |source| serde_json::json!({"type":"image","source":source});
        let native = serde_json::json!([
            {"type":"text","text":"caption"},
            image(serde_json::json!({"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="})),
            image(serde_json::json!({"type":"url","url":"https://example.test/image.png"})),
            image(serde_json::json!({"type":"base64","media_type":"image/svg+xml","data":"PHN2Zz4="})),
            image(serde_json::json!({"type":"base64","media_type":"image/png","data":"a".repeat(384*1024+1)})),
        ]);
        let normalized = claude::tool_content(native);
        assert_eq!(normalized[0]["text"], "caption");
        let block: continue_protocol::ToolOutputBlock =
            serde_json::from_value(normalized[1].clone()).unwrap();
        assert!(
            matches!(block, continue_protocol::ToolOutputBlock::Image{mime_type,..} if mime_type == "image/png")
        );
        for i in 2..5 {
            assert_eq!(normalized[i]["type"], "text");
        }
        assert!(!normalized.to_string().contains("example.test"));
        assert_eq!(claude::tool_content(normalized.clone()), normalized);
    }
}
pub fn confirmed_child_report(
    tool: &continue_protocol::EventKind,
    result: &continue_protocol::EventKind,
) -> Option<String> {
    claude::confirmed_child_report(tool, result)
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChildHistoryCursor {
    pub offset: u64,
    pub identity: String,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub pending_tail: bool,
    pub handbacks: std::collections::HashMap<String, String>,
}
pub struct ChildHistoryPage {
    pub events: Vec<continue_protocol::Event>,
    pub cursor: ChildHistoryCursor,
    pub has_more: bool,
}
#[allow(clippy::too_many_arguments)]
pub async fn child_history(
    cwd: std::path::PathBuf,
    former_paths: Vec<String>,
    parent: String,
    child: String,
    session_id: String,
    config: crate::providers::LaunchConfig,
    cursor: ChildHistoryCursor,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Option<ChildHistoryPage>> {
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Some(raw) = claude_sessions::read_child_page(
                &cwd,
                &former_paths,
                &parent,
                &child,
                &config.environment,
                cursor,
            )?
            else {
                return Ok(None);
            };
            claude::parse_child_history(raw, &parent, &child, &session_id, &config).map(Some)
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("读取子智能体过程超时"))??
}
pub fn normalize_child_transcript(
    agent: &str,
    snapshot: ChildTranscript,
) -> Result<ChildTranscript> {
    match agent {
        "claude" => claude::normalize_child_transcript(snapshot),
        "opencode" => Ok(snapshot),
        _ => bail!("此 Agent 尚未实现子智能体过程：{agent}"),
    }
}
pub fn child_read_permit() -> Result<tokio::sync::OwnedSemaphorePermit> {
    static READS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    READS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| anyhow::anyhow!("子智能体过程正在读取，请稍后重试"))
}

/// Read only a child owned by the caller's existing runtime/redaction context.
pub async fn child_transcript(
    cwd: std::path::PathBuf,
    former_paths: Vec<String>,
    parent: String,
    child: String,
    session_id: String,
    config: crate::providers::LaunchConfig,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Option<ChildTranscript>> {
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Some(bytes) = claude_sessions::read_child(
                &cwd,
                &former_paths,
                &parent,
                &child,
                &config.environment,
            )?
            else {
                return Ok(None);
            };
            claude::parse_child_transcript(bytes, &parent, &child, &session_id, &config).map(Some)
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("读取子智能体过程超时"))??
}

/// Concrete adapters are constructed only here; unsupported IDs never fall back.
pub fn create(agent: &str) -> Result<Box<dyn AgentAdapter>> {
    match agent {
        "agy" => Ok(Box::<agy::Agy>::default()),
        "cursor" => Ok(Box::<cursor::Cursor>::default()),
        "claude" => Ok(Box::<claude::Claude>::default()),
        "traex" => Ok(Box::<traex::Traex>::default()),
        "codex" => Ok(Box::new(app_server::AppServer::codex())),
        "opencode" => Ok(Box::<opencode::OpenCode>::default()),
        _ => bail!("此 Agent 尚未实现：{agent}"),
    }
}

/// Discovery and CLI identities stay implementation-owned.
pub async fn discover() -> Vec<(String, continue_protocol::AgentInfo)> {
    let (claude, traex, codex, opencode, cursor, agy) = tokio::join!(
        claude::discover(),
        traex::discover(),
        codex::discover(),
        opencode::discover(),
        cursor::discover(),
        agy::discover()
    );
    vec![claude, traex, codex, opencode, cursor, agy]
}

/// Protocol compatibility belongs to the adapter registry, never to presentation code.
pub fn provider_protocols(agent: &str) -> Option<&'static [continue_protocol::ProviderProtocol]> {
    match agent {
        "cursor" | "agy" => Some(&[]),
        "claude" => Some(&[continue_protocol::ProviderProtocol::AnthropicMessages]),
        "codex" => Some(&[continue_protocol::ProviderProtocol::OpenaiResponses]),
        "traex" | "opencode" => Some(&[
            continue_protocol::ProviderProtocol::AnthropicMessages,
            continue_protocol::ProviderProtocol::OpenaiChat,
            continue_protocol::ProviderProtocol::OpenaiResponses,
        ]),
        _ => None,
    }
}

pub fn has_native_models(agent: &str) -> bool {
    matches!(agent, "codex" | "traex" | "opencode" | "cursor" | "agy")
}

/// Prompt-free catalogs share probe bounds; each adapter owns its model semantics.
pub async fn native_models(
    agent: &str,
    binary: &str,
    path: Option<&str>,
    selected: Option<&str>,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<continue_protocol::Response> {
    match agent {
        "codex" => codex::models(binary, path, selected, environment).await,
        "traex" => traex::models(binary, path, selected, environment).await,
        "opencode" => opencode::models(binary, path, selected, environment).await,
        "agy" => agy::models(binary, path, selected, environment).await,
        "cursor" => cursor::models(binary, path, selected, environment).await,
        _ => bail!("此 Agent 尚未实现原生模型目录：{agent}"),
    }
}

/// Built-in choices when an agent has no custom Provider binding.
pub fn model_aliases(agent: &str) -> &'static [&'static str] {
    match agent {
        "claude" => claude::MODEL_ALIASES,
        _ => &[],
    }
}

/// Only the selected adapter defines valid levels. Never share a fallback scale.
pub fn effort_levels(agent: &str, model: Option<&str>) -> &'static [continue_protocol::Effort] {
    match agent {
        "claude" => claude::effort_levels(model),
        _ => &[],
    }
}

/// Probe the selected host's executable; unknown adapters never inherit another policy.
pub async fn permission_modes(
    agent: &str,
    binary: &str,
    context: Option<(&str, &crate::providers::LaunchConfig)>,
) -> Result<Vec<continue_protocol::AgentPermissionMode>> {
    match agent {
        "agy" => {
            let (path, config) = context.context("请选择项目后读取 Antigravity 权限模式")?;
            agy::permission_modes(binary, path, config).await
        }
        "claude" => claude::permission_modes(binary).await,
        "traex" => traex::permission_modes(binary).await,
        "codex" => codex::permission_modes(binary).await,
        "opencode" => opencode::permission_modes(binary).await,
        "cursor" => cursor::permission_modes(binary).await,
        _ => bail!("此 Agent 尚未实现权限设置：{agent}"),
    }
}

/// Return display-only model names from the selected Host's native Agent settings.
pub fn model_labels(
    agent: &str,
    project: Option<&std::path::Path>,
    environment: &continue_protocol::AgentEnvironment,
) -> std::collections::BTreeMap<String, String> {
    match agent {
        "claude" => claude_models::labels(project, environment),
        _ => std::collections::BTreeMap::new(),
    }
}

/// Provider capabilities remain Agent-specific; Claude suffixes never reach Traex.
pub fn provider_model_variants(
    agent: &str,
    models: &mut Vec<String>,
    labels: &mut std::collections::BTreeMap<String, String>,
    models_1m: &[String],
) -> std::collections::BTreeMap<String, Vec<continue_protocol::ModelVariant>> {
    match agent {
        "claude" => claude_models::provider_variants(models, labels, models_1m),
        _ => std::collections::BTreeMap::new(),
    }
}

fn codex_skill_info(
    project: &std::path::Path,
    name: &str,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Option<continue_protocol::SkillInfo>> {
    codex_skills::find(project, name, environment)
}

pub(crate) fn traex_skill_info(
    project: &std::path::Path,
    name: &str,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Option<continue_protocol::SkillInfo>> {
    if !codex_skills::is_valid_lookup_name(name) {
        bail!("Skill 名称无效");
    }
    let home = crate::agent_environment::configured_variable("HOME", environment)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let codex_home = crate::agent_environment::configured_variable("CODEX_HOME", environment)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let state = codex_skills::load_effective_config_state("traex", project, environment);
    let mut repo_roots = Vec::new();
    for parent in project.ancestors().take(32) {
        repo_roots
            .extend([".trae/skills", ".traex/skills", ".agents/skills"].map(|r| parent.join(r)));
        if parent.join(".git").exists() {
            break;
        }
    }
    for root in &repo_roots {
        if let Some(found) =
            codex_skills::find_enabled_in_roots(&[(root.clone(), false)], name, &state.rules)?
        {
            return Ok(Some(found));
        }
    }
    if name.contains(':') {
        let parts: Vec<_> = name.split(':').collect();
        let can_check_index = parts.len() == 2 && parts.iter().all(|p| crate::skills::component(p));
        let traex_dirs = codex_skills::traex_home_dirs(environment, home.as_deref());
        for dir in &traex_dirs {
            if can_check_index && let Some(found) = claude_skills::find_in(project, dir, name)? {
                return Ok(Some(found));
            }
            if let Some(found) = codex_skills::find_traex_plugin_in_home(dir, name, &state)? {
                return Ok(Some(found));
            }
        }
    }
    let mut user_roots = Vec::new();
    for dir in codex_skills::traex_home_dirs(environment, home.as_deref()) {
        user_roots.push(dir.join("skills"));
    }
    if let Some(codex_home) = codex_home {
        user_roots.push(codex_home.join("skills"));
    }
    if let Some(home) = home {
        user_roots.push(home.join(".agents/skills"));
    }
    for root in &user_roots {
        if let Some(found) =
            codex_skills::find_enabled_in_roots(&[(root.clone(), false)], name, &state.rules)?
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

pub async fn cache_command_skill_paths(
    cache: &std::sync::Arc<std::sync::Mutex<CommandSkillCache>>,
    agent: &str,
    project_path: &str,
    environment: &continue_protocol::AgentEnvironment,
    paths: std::collections::HashMap<String, NativeSkillEntry>,
) {
    let cache = cache.clone();
    let agent = agent.to_owned();
    let project = std::path::PathBuf::from(project_path);
    let env = environment.clone();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            CommandSkillCache::record_blocking(&cache, &agent, &project, &env, paths);
        }),
    )
    .await;
}

/// Inspect known native skill locations. This never starts an Agent or grants file access.
pub async fn skill_info(
    agent: &str,
    project: std::path::PathBuf,
    name: String,
    environment: continue_protocol::AgentEnvironment,
    session_skill_path: Option<NativeSkillEntry>,
    command_skill_cache: Option<std::sync::Arc<std::sync::Mutex<CommandSkillCache>>>,
) -> Result<Option<continue_protocol::SkillInfo>> {
    type SkillFinder = fn(
        &std::path::Path,
        &str,
        &continue_protocol::AgentEnvironment,
    ) -> Result<Option<continue_protocol::SkillInfo>>;
    let find: SkillFinder = match agent {
        "claude" => claude_skills::find_with_env,
        "opencode" => opencode::skill_info,
        "codex" => codex_skill_info,
        "traex" => traex_skill_info,
        "cursor" => cursor::skill_info,
        _ => bail!("此 Agent 尚不支持 Skill 信息"),
    };
    let agent_id = agent.to_owned();
    static READS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let permit = READS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| anyhow::anyhow!("Skill 信息正在读取，请稍后重试"))?;
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if let Some(entry) = session_skill_path
                && let Some(found) = codex_skills::inspect_verified_native_path(
                    &agent_id,
                    &project,
                    &environment,
                    &entry,
                    &name,
                    None,
                )
            {
                return Ok(Some(found));
            }
            if let Some(cache) = command_skill_cache
                && let Some(cached) = CommandSkillCache::lookup_blocking(
                    &cache,
                    &agent_id,
                    &project,
                    &environment,
                    &name,
                )
                && let Some(found) = codex_skills::inspect_verified_native_path(
                    &agent_id,
                    &project,
                    &environment,
                    &cached.entry,
                    &name,
                    cached.stamp,
                )
            {
                return Ok(Some(found));
            }
            find(&project, &name, &environment)
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("读取 Skill 信息超时"))??
}

pub use claude_sessions::Title as NativeTitle;
pub fn session_title(
    agent: &str,
    path: &std::path::Path,
    former_paths: &[String],
    id: &str,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Option<NativeTitle>> {
    match agent {
        "claude" => claude_sessions::read(path, former_paths, id, environment),
        _ => bail!("此 Agent 尚不支持读取会话标题"),
    }
}
pub fn rename_saved_session(
    agent: &str,
    path: &std::path::Path,
    former_paths: &[String],
    id: &str,
    title: &str,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<String> {
    match agent {
        "claude" => claude_sessions::rename(path, former_paths, id, title, environment),
        _ => bail!("此 Agent 尚不支持修改会话标题"),
    }
}
pub fn ensure_claude_resumable(
    agent: &str,
    cwd: &std::path::Path,
    former_paths: &[String],
    id: &str,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<()> {
    if agent == "claude" && !former_paths.is_empty() {
        claude_sessions::ensure_resumable_in_cwd(cwd, former_paths, id, environment)?;
    }
    Ok(())
}

// Before relaunching a saved conversation, an agent may reveal the directory
// its native session now lives in. None keeps the project directory.
pub async fn resume_directory(
    agent: &str,
    binary: &str,
    project: &std::path::Path,
    former_paths: &[String],
    id: &str,
    config: &crate::providers::LaunchConfig,
) -> Result<Option<String>> {
    match agent {
        "opencode" => opencode::resume_directory(binary, project, former_paths, id, config).await,
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cursor_registry_has_explicit_isolated_capabilities() {
        let mut adapter = super::create("cursor").expect("Cursor adapter must be registered");
        assert!(adapter.advance(super::Input::Open).unwrap().is_empty());
        assert_eq!(super::provider_protocols("cursor"), Some(&[][..]));
        assert!(super::has_native_models("cursor"));
        assert!(super::model_aliases("cursor").is_empty());
        assert!(super::effort_levels("cursor", Some("opus")).is_empty());
        assert!(adapter.advance(super::Input::DiscoverCommands).is_err());
        assert!(adapter.advance(super::Input::Interrupt).is_err());
        assert!(
            adapter
                .advance(super::Input::Queue {
                    request_id: "r",
                    prompt: "p"
                })
                .is_err()
        );
        assert!(adapter.set_side_parent("parent".into()).is_err());
    }

    #[test]
    fn unimplemented_agents_do_not_inherit_claude_effort() {
        for agent in ["unknown", ""] {
            assert!(super::create(agent).is_err());
            assert!(super::effort_levels(agent, Some("opus")).is_empty());
            assert!(super::effort_levels(agent, None).is_empty());
        }
        assert!(!super::effort_levels("claude", Some("opus")).is_empty());
    }
}
