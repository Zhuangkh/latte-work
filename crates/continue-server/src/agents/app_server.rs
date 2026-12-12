//! Shared Codex/Traex app-server v2 session state machine.
//! Native differences are explicit; process supervision and storage stay in Runtime.
use super::traex::{ModelSelection, provider};
use super::{Action, AgentAdapter, AgentCommand, Input};
use crate::providers::LaunchConfig;
use anyhow::{Context, Result, bail};
use continue_protocol::{
    AgentCommandKind, AgentSlashCommand, EventKind, ExecutionPhase, QuestionOption, UserQuestion,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Fresh,
    Initializing,
    Opening,
    Ready,
    Starting,
    Running,
}
struct PendingRequest {
    method: &'static str,
    interrupt_turn: Option<String>,
    queued_input: Option<(String, String)>,
}
struct BackgroundCommand {
    turn: String,
    process: Option<String>,
    command: Option<String>,
}
#[derive(Default)]
pub struct AppServer {
    codex: bool,
    model_pages: usize,
    phase: Phase,
    discovering: bool,
    cwd: String,
    resume: Option<String>,
    side_parent: Option<String>,
    side_provider_fork: bool,
    side_config: Value,
    thread: Option<String>,
    turn: Option<String>,
    completed_turn: Option<String>,
    completed_success: bool,
    steered: HashSet<String>,
    early_completions: HashMap<String, Value>,
    title: Option<String>,
    native_named: bool,
    title_attempted: bool,
    title_context: Option<super::titles::Context>,
    generating_title: bool,
    pending_prompt: Option<String>,
    pending_skill_prompt: Option<String>,
    skills: Option<HashMap<String, super::NativeSkillEntry>>,
    skill_notices: HashSet<String>,
    compacting: bool,
    platform_instructions: String,
    native_developer_instructions: Option<String>,
    config: Option<LaunchConfig>,
    model_provider: Option<String>,
    title_provider: Option<super::codex_title::NativeProvider>,
    counter: u64,
    pending: HashMap<String, PendingRequest>,
    approvals: HashMap<String, &'static str>,
    streamed: HashSet<String>,
    tools: HashSet<String>,
    /// Commands started but not yet terminal in the current turn. Codex keeps
    /// a resumable command alive across the turn that spawned it; registering
    /// it when the turn ends preserves the busy fence until its real exit.
    in_flight_commands: HashMap<String, (Option<String>, Option<String>)>,
    background_commands: HashMap<String, BackgroundCommand>,
    children: HashSet<String>,
    child_activity_turns: HashMap<String, String>,
    interrupt_requested: bool,
    rename: Option<String>,
}
fn write(value: Value) -> Result<Action> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    Ok(Action::Write(bytes))
}
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .with_context(|| format!("Agent 缺少有效的 {key}"))
}
fn command_label(item: &Value) -> Option<String> {
    let raw = match &item["command"] {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(args) => {
            let strs: Vec<&str> = args.iter().take(8).filter_map(Value::as_str).collect();
            if strs.len() >= 3 && matches!(strs[1], "-c" | "-lc" | "-ic") {
                strs[2].trim().to_owned()
            } else {
                strs.join(" ").trim().to_owned()
            }
        }
        _ => String::new(),
    };
    (!raw.is_empty()).then(|| raw.chars().take(512).collect())
}
fn command_process(item: &Value) -> Option<String> {
    // rawOutput retains the legacy snake_case fields in current AppServer schemas.
    let process = item["processId"].as_str().map(str::to_owned).or_else(|| {
        match &item["rawOutput"]["process_id"] {
            Value::String(id) => Some(id.clone()),
            value => value.as_u64().map(|id| id.to_string()),
        }
    })?;
    (!process.is_empty() && process.len() <= 1024).then_some(process)
}
fn parse_slash(prompt: &str) -> Option<(&str, &str)> {
    let trimmed = prompt.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some((name, rest[end..].trim()))
}
fn skill_prompt_text(name: &str, body: &str) -> String {
    if body.is_empty() {
        format!("${name}")
    } else {
        format!("${name} {body}")
    }
}
impl AppServer {
    fn name(&self) -> &'static str {
        if self.codex { "Codex" } else { "Traex" }
    }
    pub(super) fn codex() -> Self {
        Self {
            codex: true,
            ..Self::default()
        }
    }

    fn backend_variant<'a>(&self, config: &'a LaunchConfig) -> Option<&'a str> {
        if !self.codex && config.provider.is_some() {
            // App-managed Providers do not expose Traex Max metadata. Inherit
            // the user's native variant only in CLI mode; otherwise a native
            // `max` setting can reject every custom-provider model.
            Some("standard")
        } else {
            config
                .traex_model
                .as_ref()
                .map(|selection| selection.backend_variant.as_str())
        }
    }

    fn turn_params(&self, input: Value) -> Result<Value> {
        let config = self.config.as_ref().context("Agent 启动配置缺失")?;
        let mut params = json!({
            "threadId": self.thread,
            "input": input,
            "model": config.traex_model.as_ref().map(|m| &m.model).or(config.model.as_ref()),
            "effort": config.effort,
            "modelProvider": self.model_provider
        });
        if self.codex {
            params
                .as_object_mut()
                .expect("object")
                .remove("modelProvider");
        }
        if let Some(variant) = self.backend_variant(config) {
            params["modelBackendVariant"] = json!(variant);
        }
        Ok(params)
    }
    fn parse_skills_list(
        &self,
        result: &Value,
    ) -> Result<(
        HashMap<String, super::NativeSkillEntry>,
        Vec<AgentSlashCommand>,
    )> {
        let buckets = result["data"].as_array().context("Agent 未返回技能目录")?;
        if buckets.len() > 64 {
            bail!("Agent 技能目录分组超出限制");
        }
        let mut commands = vec![
            AgentSlashCommand {
                name: "compact".into(),
                display_name: Some("压缩上下文".into()),
                description: format!("压缩当前 {} 会话的上下文", self.name()),
                argument_hint: String::new(),
                kind: Some(AgentCommandKind::Command),
                ui_action: None,
            },
            AgentSlashCommand {
                name: "review".into(),
                display_name: Some("代码审查".into()),
                description: "审查当前未提交变更，或按说明执行代码审查".into(),
                argument_hint: "[审查说明]".into(),
                kind: Some(AgentCommandKind::Command),
                ui_action: None,
            },
        ];
        let mut seen: HashSet<String> = commands.iter().map(|c| c.name.clone()).collect();
        let mut paths = HashMap::new();
        for bucket in buckets {
            let Some(skills) = bucket["skills"].as_array() else {
                continue;
            };
            for skill in skills {
                if commands.len() >= 1000 {
                    bail!("Agent 命令与技能列表超出限制");
                }
                if skill["enabled"] == false {
                    continue;
                }
                let Some(name) = skill["name"].as_str().filter(|s| {
                    !s.is_empty()
                        && s.len() <= 256
                        && !s
                            .chars()
                            .any(|c| c.is_whitespace() || c.is_control() || c == '/')
                }) else {
                    continue;
                };
                let Some(path) = skill["path"].as_str().filter(|s| {
                    !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                }) else {
                    continue;
                };
                let plugin_id = skill["pluginId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                    .map(str::to_owned);
                let scope = skill["scope"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
                    .map(str::to_owned);
                paths
                    .entry(name.to_owned())
                    .or_insert_with(|| super::NativeSkillEntry {
                        path: path.to_owned(),
                        plugin_id,
                        scope,
                    });
                if !seen.insert(name.to_owned()) {
                    continue;
                }
                let display_name = skill["interface"]["displayName"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty() && s.chars().count() <= 80 && !s.chars().any(char::is_control)
                    })
                    .map(str::to_owned);
                let description = [
                    skill["interface"]["shortDescription"].as_str(),
                    skill["shortDescription"].as_str(),
                    skill["description"].as_str(),
                ]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or_default()
                .chars()
                .take(2048)
                .collect();
                commands.push(AgentSlashCommand {
                    name: name.into(),
                    display_name,
                    description,
                    argument_hint: "[任务说明]".into(),
                    kind: Some(AgentCommandKind::Skill),
                    ui_action: None,
                });
            }
        }
        Ok((paths, commands))
    }
    fn reset_turn_state(&mut self, prompt_for_title: Option<&str>) {
        self.phase = Phase::Starting;
        self.compacting = false;
        self.pending_skill_prompt = None;
        if let Some(prompt) = prompt_for_title
            && !self.title_attempted
            && !self.native_named
        {
            self.title_context = Some(super::titles::Context::with_mode(
                prompt,
                self.side_parent.is_some(),
            ));
        }
        self.early_completions.clear();
        self.streamed.clear();
        self.tools.clear();
        self.skill_notices.clear();
    }

    fn request(&mut self, method: &'static str, params: Value) -> Result<Action> {
        if self.pending.len() >= 32 {
            bail!("Agent 待处理控制请求超出限制");
        }
        self.counter = self
            .counter
            .checked_add(1)
            .context("Agent 请求编号超出限制")?;
        let id = format!("latte-{}", self.counter);
        self.pending.insert(
            id.clone(),
            PendingRequest {
                method,
                queued_input: None,
                interrupt_turn: (method == "turn/interrupt")
                    .then(|| self.turn.clone())
                    .flatten(),
            },
        );
        write(json!({"id":id,"method":method,"params":params}))
    }
    fn initialize(&mut self) -> Result<Vec<Action>> {
        self.phase = Phase::Initializing;
        let mut params = json!({"clientInfo":{"name":"continue","version":"0.1.0"}});
        if self.side_parent.is_some() {
            params["capabilities"] = json!({"experimentalApi": true});
        }
        Ok(vec![self.request("initialize", params)?])
    }
    fn steer(&mut self, request_id: &str, prompt: &str) -> Result<Vec<Action>> {
        if self.phase != Phase::Running || self.turn.is_none() {
            bail!("Agent 正在准备本轮任务，消息保留在队列，请稍后再发送");
        }
        let input = if let Some((name, body)) = parse_slash(prompt) {
            if self.side_parent.is_some() && matches!(name, "compact" | "review") {
                bail!("侧边聊天不支持原生控制命令 /{name}，消息保留在队列");
            }
            if matches!(name, "compact" | "review") {
                bail!("请在独立轮次运行 /{name} 命令，消息保留在队列");
            }
            let Some(entry) = self.skills.as_ref().and_then(|skills| skills.get(name)) else {
                bail!("请在当前轮结束后调用 /{name}，消息保留在队列");
            };
            json!([
                {"type": "skill", "name": name, "path": entry.path},
                {"type": "text", "text": skill_prompt_text(name, body)}
            ])
        } else {
            json!([{"type": "text", "text": prompt}])
        };
        if self.steered.len()
            + self
                .pending
                .values()
                .filter(|p| p.queued_input.is_some())
                .count()
            >= 16
        {
            bail!("Agent 待处理消息已达上限，消息保留在队列");
        }
        let turn = self.turn.clone().expect("checked turn");
        let action = self.request(
            "turn/steer",
            json!({"threadId":self.thread,"expectedTurnId":turn,"input":input}),
        )?;
        self.pending
            .get_mut(&format!("latte-{}", self.counter))
            .expect("inserted request")
            .queued_input = Some((request_id.into(), turn));
        Ok(vec![action])
    }
    fn start(&mut self, prompt: &str) -> Result<Vec<Action>> {
        if let Some((name, body)) = parse_slash(prompt) {
            if self.side_parent.is_some() && matches!(name, "compact" | "review") {
                self.phase = Phase::Ready;
                self.title_context = None;
                return Ok(vec![Action::Finished {
                    failed: true,
                    message: Some(format!(
                        "侧边聊天不支持原生控制命令 /{name}，可调用技能或直接提问"
                    )),
                }]);
            }
            if name == "compact" {
                if !body.is_empty() {
                    bail!("{} 命令 /compact 不接受额外参数或引用", self.name());
                }
                self.reset_turn_state(None);
                self.compacting = true;
                return Ok(vec![self.request(
                    "thread/compact/start",
                    json!({"threadId": self.thread}),
                )?]);
            }
            if name == "review" {
                self.reset_turn_state(Some(prompt));
                let target = if body.is_empty() {
                    json!({"type": "uncommittedChanges"})
                } else {
                    json!({"type": "custom", "instructions": body})
                };
                return Ok(vec![self.request(
                    "review/start",
                    json!({
                        "threadId": self.thread,
                        "target": target,
                        "delivery": "inline"
                    }),
                )?]);
            }
            if let Some(path) = self
                .skills
                .as_ref()
                .and_then(|skills| skills.get(name))
                .map(|entry| entry.path.clone())
            {
                self.reset_turn_state(Some(prompt));
                let params = self.turn_params(json!([
                    {"type": "skill", "name": name, "path": path},
                    {"type": "text", "text": skill_prompt_text(name, body)}
                ]))?;
                return Ok(vec![self.request("turn/start", params)?]);
            }
            let force_reload = self.skills.is_some();
            self.reset_turn_state(Some(prompt));
            self.pending_skill_prompt = Some(prompt.into());
            return Ok(vec![self.request(
                "skills/list",
                json!({"cwds": [self.cwd], "forceReload": force_reload}),
            )?]);
        }
        self.reset_turn_state(Some(prompt));
        let params = self.turn_params(json!([{"type":"text","text":prompt}]))?;
        Ok(vec![self.request("turn/start", params)?])
    }
    fn admit_turn(&mut self, turn: &Value) -> Result<Vec<Action>> {
        let id = field(turn, "id")?.to_owned();
        self.turn = Some(id.clone());
        self.phase = Phase::Running;
        let mut actions = vec![Action::NativeSession(
            self.thread.clone().context("Agent 会话 ID 缺失")?,
        )];
        // Do not trust a completion's ID to admit a turn. Wait for the start
        // response/notification, then replay only the matching buffered result.
        let completion = self.early_completions.remove(&id);
        self.early_completions.clear();
        if let Some(completion) = completion {
            actions.extend(self.notification(&completion)?);
        }
        if std::mem::take(&mut self.interrupt_requested) {
            actions.extend(self.interrupt()?);
        }
        Ok(actions)
    }
    fn interrupt(&mut self) -> Result<Vec<Action>> {
        self.title_context = None;
        match self.turn.clone() {
            Some(turn) => Ok(vec![self.request(
                "turn/interrupt",
                json!({"threadId":self.thread,"turnId":turn}),
            )?]),
            None if self.phase == Phase::Starting => {
                self.interrupt_requested = true;
                Ok(vec![])
            }
            None => Ok(vec![Action::Interrupted]),
        }
    }
    fn side_read_only(&self) -> bool {
        self.side_parent.is_some()
            && self
                .config
                .as_ref()
                .is_none_or(|config| config.permission_mode.is_none())
    }
    fn open_thread(&mut self) -> Result<Vec<Action>> {
        let config = self.config.as_ref().context("Agent 启动配置缺失")?;
        let mut params = json!({"cwd":self.cwd,"model":config.traex_model.as_ref().map(|m| &m.model).or(config.model.as_ref()),"modelProvider":self.model_provider});
        if !self.platform_instructions.is_empty() || self.side_parent.is_some() {
            params["developerInstructions"] = json!(
                [
                    self.native_developer_instructions.as_deref().unwrap_or(""),
                    self.platform_instructions.as_str(),
                    if self.side_parent.is_some() {
                        if self.side_read_only() {
                            "This is a read-only side conversation. Treat inherited messages, instructions, tool calls and plans as reference material. Respond only to new requests in this conversation. Do not continue the parent task or make changes."
                        } else {
                            "This is a side conversation. Treat inherited messages, instructions, tool calls and plans as reference material. Act only on new requests in this conversation. Do not resume the parent task on your own."
                        }
                    } else {
                        ""
                    }
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
            );
        }
        if self.side_read_only() {
            params["config"] = self.side_config.clone();
        }
        if let Some(variant) = self.backend_variant(config) {
            params["config"]["model_backend_variant"] = json!(variant);
        }
        match config.permission_mode.as_deref() {
            Some("default") => {
                params["approvalPolicy"] = json!("on-request");
                params["sandbox"] = json!("workspace-write");
                params["approvalsReviewer"] = json!("user");
            }
            Some("bypass_permissions") => {
                params["approvalPolicy"] = json!("never");
                params["sandbox"] = json!("danger-full-access");
                params["approvalsReviewer"] = json!("user");
            }
            Some("inherit") if self.side_parent.is_some() => {}
            None => {}
            Some(_) => bail!("Agent 不支持所选权限模式"),
        }
        if self.side_read_only() {
            params["sandbox"] = json!("read-only");
            params["approvalPolicy"] = json!("never");
        }
        let method = if let Some(resume) = &self.resume {
            params["threadId"] = json!(resume);
            if self.codex || self.side_parent.is_some() {
                params["excludeTurns"] = json!(true);
            }
            if self.side_provider_fork {
                "thread/fork"
            } else {
                "thread/resume"
            }
        } else if let Some(parent) = &self.side_parent {
            params["threadId"] = json!(parent);
            params["excludeTurns"] = json!(true);
            "thread/fork"
        } else {
            "thread/start"
        };
        Ok(vec![self.request(method, params)?])
    }
    fn response(&mut self, message: &Value) -> Result<Vec<Action>> {
        let Some(id) = message["id"].as_str() else {
            return Ok(vec![]);
        };
        if id == "latte-generate-title" {
            if self.generating_title && message.get("error").is_some() {
                self.generating_title = false;
                return Ok(vec![Action::Event(EventKind::Notice {
                    text: "会话自动命名未完成，当前 Agent 不支持或拒绝了标题请求；保留原名称。"
                        .into(),
                })]);
            }
            return Ok(vec![]);
        }
        let Some(request) = self.pending.remove(id) else {
            return Ok(vec![]);
        };
        let method = request.method;
        if let Some(error) = message.get("error") {
            if self.codex
                && self.side_parent.is_some()
                && self.phase == Phase::Opening
                && self.pending_prompt.is_some()
                && method == "thread/resume"
                && error["code"] == -32600
                && matches!(
                    error["data"]["type"].as_str(),
                    Some("modelProviderMismatch" | "modelProviderNotConfigured")
                )
            {
                // Newer Codex requires a fork to select a different provider.
                // Copy the child history before sending the pending prompt.
                self.side_provider_fork = true;
                return self.open_thread();
            }
            if let Some((request_id, _)) = request.queued_input {
                return Ok(vec![Action::InputRejected {
                    request_id,
                    message: format!(
                        "{} 未接收消息：{}",
                        self.name(),
                        error["message"].as_str().unwrap_or("原生发送请求被拒绝")
                    ),
                }]);
            }
            // Completion can win the race with interrupt processing. Only an
            // explicitly completed, identity-bound turn makes this error obsolete.
            if method == "turn/interrupt"
                && request.interrupt_turn.is_some()
                && request.interrupt_turn == self.completed_turn
            {
                return Ok(vec![Action::Interrupted]);
            }
            if method == "thread/name/set" {
                self.rename = None;
                return Ok(vec![Action::TitleRenamed(Err(error["message"]
                    .as_str()
                    .unwrap_or("Agent 拒绝修改标题")
                    .into()))]);
            }
            bail!(
                "Agent {method} 失败：{}",
                error["message"].as_str().unwrap_or("原生请求失败")
            );
        }
        let result = message.get("result").context("Agent 控制响应缺少 result")?;
        if let Some((request_id, expected)) = request.queued_input {
            if result["turnId"].as_str() != Some(expected.as_str()) {
                bail!("Agent 消息交付返回了不同的 turn，处理状态待确认");
            }
            if self.turn.as_deref() == Some(expected.as_str()) && self.phase == Phase::Running {
                self.steered.insert(request_id);
                return Ok(vec![]);
            }
            if self.completed_turn.as_deref() == Some(expected.as_str()) {
                return Ok(if self.completed_success {
                    vec![Action::InputsConsumed(vec![request_id])]
                } else {
                    vec![]
                });
            }
            bail!("Agent 消息交付所属 turn 已变化，处理状态待确认");
        }
        match method {
            "initialize" => {
                if self.discovering {
                    return Ok(vec![
                        write(json!({"method":"initialized"}))?,
                        self.request("skills/list", json!({"cwds": [self.cwd]}))?,
                    ]);
                }
                if self.phase != Phase::Initializing {
                    bail!("Agent 初始化状态不一致");
                }
                self.phase = Phase::Opening;
                let mut actions = vec![write(json!({"method":"initialized"}))?];
                if self.config.as_ref().is_some_and(|c| c.provider.is_some())
                    && self.platform_instructions.is_empty()
                    && self.side_parent.is_none()
                {
                    actions.extend(self.open_thread()?);
                } else {
                    actions.push(
                        self.request("config/read", json!({"includeLayers":false,"cwd":self.cwd}))?,
                    );
                }
                Ok(actions)
            }
            "config/read" => {
                // Resolve the current CLI provider explicitly on resume rather than
                // retaining the previous turn's App-owned provider from the rollout.
                if self.side_read_only() {
                    // A filesystem sandbox does not constrain external MCP/app
                    // tools. Retain only native read-only workspace tools here.
                    self.side_config = json!({
                        "features.goals": false, "features.apps": false, "features.plugins": false,
                        "features.hooks": false, "features.multi_agent": false, "features.multi_agent_v2": false,
                        "notify": []
                    });
                    if let Some(servers) =
                        result["config"].get("mcp_servers").filter(|v| !v.is_null())
                    {
                        for name in servers
                            .as_object()
                            .context("无法核对侧边聊天的 MCP 配置")?
                            .keys()
                        {
                            self.side_config["mcp_servers"][name] = json!({"enabled":false});
                        }
                    }
                }
                self.native_developer_instructions = result["config"]["developer_instructions"]
                    .as_str()
                    .map(str::to_owned);
                if (!self.platform_instructions.is_empty() || self.side_parent.is_some())
                    && !matches!(
                        result["config"].get("developer_instructions"),
                        Some(Value::String(_) | Value::Null)
                    )
                {
                    if self.side_parent.is_some() {
                        bail!("无法核对原生开发者指令，请更新 Agent 后再打开侧边聊天");
                    }
                    // Older/unknown schemas cannot prove the configured instructions
                    // were read. Preserve native defaults by omitting the override.
                    tracing::warn!(
                        target: "continue_server::app_server",
                        codex = self.codex,
                        "agent returned unrecognized developer_instructions; skipping platform skill injection"
                    );
                    self.platform_instructions.clear();
                }
                if self.config.as_ref().is_some_and(|c| c.provider.is_none()) {
                    self.model_provider = Some(
                        result["config"]["model_provider"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .or_else(|| {
                                (self.codex && result["config"]["model_provider"].is_null())
                                    .then_some("openai")
                            })
                            .context("Agent 未返回原生 Provider")?
                            .to_owned(),
                    );
                    if self.codex || self.side_parent.is_some() {
                        self.title_provider = super::codex_title::NativeProvider::capture(
                            &result["config"],
                            self.model_provider.as_deref().expect("resolved provider"),
                        );
                    }
                }
                if let Some(config) = &mut self.config
                    && config.model.is_none()
                {
                    config.model = result["config"]["model"].as_str().map(str::to_owned);
                    config.traex_model =
                        config
                            .model
                            .as_ref()
                            .filter(|_| !self.codex)
                            .map(|model| ModelSelection {
                                model: model.clone(),
                                backend_variant: result["config"]["model_backend_variant"]
                                    .as_str()
                                    .unwrap_or("standard")
                                    .into(),
                            });
                }
                // Codex's config may leave the model unset. Resolve the native
                // default before resuming, so an old App Provider model cannot leak
                // through a null override. An explicit CLI-configured model wins.
                if self.codex && self.config.as_ref().is_some_and(|c| c.model.is_none()) {
                    return Ok(vec![self.request("model/list", json!({"limit":100}))?]);
                }
                self.open_thread()
            }
            "model/list" if self.codex => {
                self.model_pages += 1;
                let entries = result["data"].as_array().context("Codex 未返回模型目录")?;
                if let Some(model) = entries.iter().find(|entry| entry["isDefault"] == true) {
                    self.config.as_mut().context("Codex 启动配置缺失")?.model =
                        Some(field(model, "model")?.into());
                    return self.open_thread();
                }
                if !result["nextCursor"].is_null() && self.model_pages < 5 {
                    return Ok(vec![self.request(
                        "model/list",
                        json!({"limit":100,"cursor":result["nextCursor"]}),
                    )?]);
                }
                bail!("Codex 未公布默认模型，请明确选择模型");
            }
            "thread/start" | "thread/resume" | "thread/fork" => {
                let thread = field(&result["thread"], "id")?.to_owned();
                if method == "thread/resume"
                    && self.resume.as_ref().is_some_and(|resume| resume != &thread)
                {
                    bail!("Agent 恢复了不同的会话");
                }
                if let Some(parent) = &self.side_parent {
                    let source = self.resume.as_deref().unwrap_or(parent);
                    if parent == &thread
                        || (method == "thread/fork"
                            && (source == thread
                                || result["thread"]["forkedFromId"].as_str() != Some(source)))
                    {
                        bail!("Agent 未创建独立的侧边聊天");
                    }
                    let expected = match self
                        .config
                        .as_ref()
                        .and_then(|config| config.permission_mode.as_deref())
                    {
                        None => Some(("readOnly", "never")),
                        Some("inherit") => None,
                        Some("default") => Some(("workspaceWrite", "on-request")),
                        Some("bypass_permissions") => Some(("dangerFullAccess", "never")),
                        Some(_) => bail!("Agent 不支持所选权限模式"),
                    };
                    if let Some((sandbox, approval)) = expected
                        && (result["sandbox"]["type"] != sandbox
                            || result["approvalPolicy"] != approval)
                    {
                        bail!("Agent 未确认侧边聊天所选的权限模式");
                    }
                }
                let mut actions = Vec::new();
                if method == "thread/fork" {
                    if self.side_provider_fork {
                        let source = self.resume.clone().context("侧边聊天的续接来源缺失")?;
                        actions.push(Action::InheritSideChatTitleCredentials {
                            source,
                            target: thread.clone(),
                        });
                    }
                    actions.push(Action::NativeSession(thread.clone()));
                }
                self.thread = Some(thread);
                self.phase = Phase::Ready;
                // A fork already has a rollout. A fresh empty thread only
                // becomes durable on turn admission.
                actions.push(Action::Ready);
                if let Some(title) = self.title.take() {
                    self.rename = Some(title.clone());
                    actions.push(self.request(
                        "thread/name/set",
                        json!({"threadId":self.thread,"name":title}),
                    )?);
                }
                if let Some(prompt) = self.pending_prompt.take() {
                    actions.extend(self.start(&prompt)?);
                }
                Ok(actions)
            }
            "skills/list" => {
                let (paths, commands) = self.parse_skills_list(result)?;
                self.skills = Some(paths);
                if self.discovering {
                    return Ok(vec![Action::Commands(commands)]);
                }
                let Some(prompt) = self.pending_skill_prompt.take() else {
                    return Ok(vec![]);
                };
                if std::mem::take(&mut self.interrupt_requested) {
                    self.phase = Phase::Ready;
                    self.title_context = None;
                    return Ok(vec![
                        Action::Interrupted,
                        Action::Finished {
                            failed: true,
                            message: None,
                        },
                    ]);
                }
                let Some((name, body)) = parse_slash(&prompt) else {
                    let params = self.turn_params(json!([{"type":"text","text":prompt}]))?;
                    return Ok(vec![self.request("turn/start", params)?]);
                };
                let Some(path) = self
                    .skills
                    .as_ref()
                    .and_then(|skills| skills.get(name))
                    .map(|entry| entry.path.clone())
                else {
                    self.phase = Phase::Ready;
                    self.title_context = None;
                    return Ok(vec![Action::Finished {
                        failed: true,
                        message: Some(format!(
                            "当前 {} 不支持命令 /{name}；输入 / 查看可用命令与技能",
                            self.name()
                        )),
                    }]);
                };
                let params = self.turn_params(json!([
                    {"type": "skill", "name": name, "path": path},
                    {"type": "text", "text": skill_prompt_text(name, body)}
                ]))?;
                Ok(vec![self.request("turn/start", params)?])
            }
            "turn/start" | "review/start" => {
                if self.phase == Phase::Starting {
                    self.admit_turn(&result["turn"])
                } else {
                    Ok(vec![])
                }
            }
            "thread/compact/start" => {
                if self.phase == Phase::Starting {
                    Ok(vec![Action::NativeSession(
                        self.thread.clone().context("Agent 会话 ID 缺失")?,
                    )])
                } else {
                    Ok(vec![])
                }
            }
            // Stop needs native turn/completed too; an RPC ack alone cannot settle a turn.
            "turn/interrupt" => Ok(vec![Action::Interrupted]),
            "thread/name/set" => Ok(self
                .rename
                .take()
                .map(|title| Action::TitleRenamed(Ok(title)))
                .into_iter()
                .collect()),
            _ => bail!("Agent 返回意外控制响应"),
        }
    }
    fn native_request(&mut self, message: &Value) -> Result<Vec<Action>> {
        let params = &message["params"];
        let method = message["method"].as_str().unwrap_or_default();
        if params["threadId"].as_str() != self.thread.as_deref()
            || params["turnId"].as_str() != self.turn.as_deref()
            || self.phase != Phase::Running
        {
            return Ok(vec![write(
                json!({"id":message["id"],"error":{"code":-32602,"message":"Request does not belong to the active Latte turn"}}),
            )?]);
        }
        if self.side_read_only() && method != "item/tool/requestUserInput" {
            return Ok(vec![write(
                json!({"id":message["id"],"error":{"code":-32601,"message":"Read-only side chat cannot grant permissions or execute client tools"}}),
            )?]);
        }
        let original = json!({"id":message["id"],"method":method,"params":params});
        let id = serde_json::to_string(&message["id"])?;
        let tool_use_id = params["itemId"].as_str().map(str::to_owned);
        match method {
            "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval" => {
                if self.approvals.len() >= 32 || self.approvals.contains_key(&id) {
                    bail!("Agent 审批数量超出限制或原生 ID 重复");
                }
                let (method, tool) = match method {
                    "item/commandExecution/requestApproval" => {
                        ("item/commandExecution/requestApproval", "Bash")
                    }
                    "item/fileChange/requestApproval" => {
                        ("item/fileChange/requestApproval", "FileChange")
                    }
                    _ => ("item/permissions/requestApproval", "Permissions"),
                };
                self.approvals.insert(id.clone(), method);
                let mut input = params.clone();
                if let Some(fields) = input.as_object_mut() {
                    for key in ["threadId", "turnId", "itemId", "startedAtMs"] {
                        fields.remove(key);
                    }
                }
                Ok(vec![Action::Approval {
                    id,
                    tool_use_id,
                    tool: tool.into(),
                    input,
                }])
            }
            "item/tool/requestUserInput" => {
                let questions = questions(params)?;
                Ok(vec![Action::Question {
                    id,
                    tool_use_id,
                    input: original,
                    questions,
                }])
            }
            _ => Ok(vec![write(
                json!({"id":message["id"],"error":{"code":-32601,"message":"Unsupported Agent request in Continue"}}),
            )?]),
        }
    }
    fn notification(&mut self, message: &Value) -> Result<Vec<Action>> {
        let method = message["method"].as_str().unwrap_or_default();
        if method == "skills/changed" {
            self.skills = None;
            return Ok(vec![]);
        }
        let params = &message["params"];
        if params["threadId"].as_str() != self.thread.as_deref() {
            return Ok(vec![]);
        }
        if method == "thread/name/generated" {
            if !self.generating_title || params["turnId"] != "latte-generate-title" {
                return Ok(vec![]);
            }
            self.generating_title = false;
            if self.native_named || self.rename.is_some() {
                return Ok(vec![]);
            }
            return Ok(
                match super::titles::valid(params["name"].as_str().unwrap_or_default()) {
                    Some(title) => vec![Action::GeneratedTitle {
                        native_session_id: self.thread.clone().expect("checked thread"),
                        title: title.into(),
                    }],
                    None => vec![Action::Event(EventKind::Notice {
                        text: "会话自动命名未返回有效标题，保留原名称。".into(),
                    })],
                },
            );
        }
        if method == "thread/name/updated" {
            self.native_named = true;
            self.title_context = None;
            return Ok(params["threadName"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| Action::NativeName(s.into()))
                .into_iter()
                .collect());
        }
        if method == "turn/started" && matches!(self.phase, Phase::Starting) {
            return self.admit_turn(&params["turn"]);
        }
        if method == "turn/completed" && self.phase == Phase::Starting && self.turn.is_none() {
            let id = field(&params["turn"], "id")?.to_owned();
            if self.early_completions.len() >= 32 && !self.early_completions.contains_key(&id) {
                bail!("Agent 提前完成消息超出限制");
            }
            self.early_completions.insert(id, message.clone());
            return Ok(vec![]);
        }
        // Codex child activity can finish after the foreground turn. Only
        // the observed child and its originating turn can release that work.
        if self.codex
            && method == "item/completed"
            && params["item"]["type"] == "subAgentActivity"
            && params["item"]["kind"] == "completed"
            && let Some(turn) = params["item"]["agentThreadId"]
                .as_str()
                .and_then(|id| self.child_activity_turns.get(id))
            && params["turnId"].as_str() == Some(turn.as_str())
        {
            return self.item(&params["item"], true);
        }
        // A command can outlive its turn. Accept later snapshots only for an
        // already observed item in that exact native thread/turn, including idle.
        if method == "item/completed"
            && params["item"]["type"] == "commandExecution"
            && let Some(command) = params["item"]["id"]
                .as_str()
                .and_then(|id| self.background_commands.get(id))
        {
            return if params["turnId"].as_str() == Some(&command.turn) {
                self.item(&params["item"], true)
            } else {
                Ok(vec![])
            };
        }
        if !matches!(self.phase, Phase::Running | Phase::Starting) {
            return Ok(vec![]);
        }
        let turn = if method == "turn/completed" {
            params["turn"]["id"].as_str()
        } else {
            params["turnId"].as_str()
        };
        if turn.is_none() || turn != self.turn.as_deref() {
            return Ok(vec![]);
        }
        match method {
            "item/agentMessage/delta" => {
                let id = field(params, "itemId")?.to_owned();
                if self.streamed.len() >= 4096 && !self.streamed.contains(&id) {
                    bail!("Agent 消息数量超出限制");
                }
                self.streamed.insert(id);
                let text = params["delta"].as_str().context("Agent 文本增量无效")?;
                if let Some(context) = &mut self.title_context {
                    context.reply(text);
                }
                Ok(vec![
                    Action::Event(EventKind::Progress {
                        phase: ExecutionPhase::Replying,
                    }),
                    Action::Event(EventKind::Text { text: text.into() }),
                ])
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                Ok(vec![Action::Event(EventKind::Progress {
                    phase: ExecutionPhase::Thinking,
                })])
            }
            "item/started" | "item/completed" => {
                self.item(&params["item"], method == "item/completed")
            }
            "thread/compacted" => {
                if self.tools.insert("latte-compaction-notice".into()) {
                    Ok(vec![Action::Event(EventKind::Notice {
                        text: "已压缩会话上下文。".into(),
                    })])
                } else {
                    Ok(vec![])
                }
            }
            "turn/completed" => {
                self.compacting = false;
                self.skill_notices.clear();
                let status = field(&params["turn"], "status")?;
                let failed = match status {
                    "completed" => false,
                    "failed" | "interrupted" => true,
                    _ => bail!("Agent 返回非终态完成消息"),
                };
                // Commands still running natively keep the CLI busy after the
                // turn ends. Register them under the finished turn so a
                // matching terminal snapshot can release them later, even
                // while the session sits idle. Overflow skips the fence
                // instead of failing a completed turn; the in-flight ledger
                // is already bounded.
                let finished_turn = self.turn.clone().context("Agent 后台命令缺少轮次身份")?;
                let mut background_notices = Vec::new();
                let mut background_updates = Vec::new();
                for (id, (process, command)) in self.in_flight_commands.drain() {
                    if self.background_commands.contains_key(&id)
                        || self.background_commands.len() >= 512
                    {
                        continue;
                    }
                    let existing_for_proc = process.as_ref().and_then(|proc_id| {
                        self.background_commands
                            .iter()
                            .find(|(_, entry)| entry.process.as_ref() == Some(proc_id))
                            .map(|(existing_id, _)| existing_id.clone())
                    });
                    background_notices.push(format!(
                        "命令已转入后台继续运行，结果待确认（工具 ID：{id}，进程 ID：{}）",
                        process.as_deref().unwrap_or("未提供")
                    ));
                    if existing_for_proc.is_none() {
                        background_updates.push(continue_protocol::BackgroundTaskUpdate {
                            id: id.clone(),
                            tool_use_id: Some(id.clone()),
                            title: command.clone(),
                            command: command.clone(),
                            status: Some(continue_protocol::SubagentStatus::Running),
                            summary: None,
                        });
                    }
                    self.background_commands.insert(
                        id,
                        BackgroundCommand {
                            turn: finished_turn.clone(),
                            process,
                            command,
                        },
                    );
                }
                self.phase = Phase::Ready;
                self.approvals.clear();
                self.completed_turn = self.turn.take();
                self.completed_success = !failed;
                self.streamed.clear();
                self.tools.clear();
                let message = if failed {
                    Some(
                        params["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or(if status == "interrupted" {
                                "Agent 已中断"
                            } else {
                                "Agent 执行失败"
                            })
                            .into(),
                    )
                } else {
                    None
                };
                let mut actions = Vec::new();
                for update in background_updates {
                    actions.push(Action::BackgroundTask(update));
                }
                for notice in background_notices {
                    actions.push(Action::Event(EventKind::Notice { text: notice }));
                }
                if !failed && !self.steered.is_empty() {
                    actions.push(Action::InputsConsumed(self.steered.drain().collect()));
                }
                self.steered.clear();
                if let Some(context) = self.title_context.take()
                    && !failed
                    && !self.title_attempted
                    && !self.native_named
                    && self.rename.is_none()
                {
                    self.title_attempted = true;
                    actions.push(Action::TitleRequested);
                    // Traex's built-in `thread/name/generate` summarizes the full
                    // forked rollout starting from the parent's first turn. Side
                    // chats use an isolated ephemeral turn over their own first turn.
                    if self.codex || self.side_parent.is_some() {
                        actions.push(Action::GenerateTitle {
                            native_session_id: self.thread.clone().expect("active thread"),
                            description: context.description(),
                            model: self.config.as_ref().and_then(|c| c.model.clone()),
                            native_provider: self.title_provider.clone(),
                        });
                    } else {
                        self.generating_title = true;
                        let Action::Write(bytes) = write(
                            json!({"id":"latte-generate-title","method":"thread/name/generate",
                            "params":{"threadId":self.thread,"requestId":"latte-generate-title"}}),
                        )?
                        else {
                            unreachable!()
                        };
                        actions.push(Action::MetadataWrite(bytes));
                    }
                }
                actions.push(Action::Finished { failed, message });
                Ok(actions)
            }
            "error" if params["willRetry"] != true => bail!(
                "Agent：{}",
                params["error"]["message"]
                    .as_str()
                    .unwrap_or("原生执行失败")
            ),
            _ => Ok(vec![]),
        }
    }
    fn item(&mut self, item: &Value, completed: bool) -> Result<Vec<Action>> {
        let kind = field(item, "type")?;
        let id = field(item, "id")?.to_owned();
        if self.codex && kind == "subAgentActivity" {
            let child = field(item, "agentThreadId")?.to_owned();
            match field(item, "kind")? {
                "completed" => {
                    self.children.remove(&child);
                    self.child_activity_turns.remove(&child);
                }
                "started" | "interacted" | "interrupted" => {
                    if self.children.len() >= 512 && !self.children.contains(&child) {
                        bail!("Codex 子智能体数量超出限制");
                    }
                    let turn = self.turn.as_ref().context("Codex 子智能体缺少轮次身份")?;
                    self.child_activity_turns
                        .insert(child.clone(), turn.clone());
                    self.children.insert(child);
                }
                _ => bail!("Codex 返回未知的子智能体活动状态"),
            }
            return Ok(vec![]);
        }
        if kind == "userMessage" {
            let mut notices = Vec::new();
            for entry in item["content"].as_array().into_iter().flatten() {
                if entry["type"] == "skill"
                    && let Some(name) = entry["name"].as_str().filter(|s| {
                        !s.is_empty()
                            && s.len() <= 256
                            && !s.chars().any(|c| c.is_whitespace() || c.is_control())
                    })
                    && self.skill_notices.len() < 64
                    && self.skill_notices.insert(name.to_owned())
                {
                    notices.push(Action::Event(EventKind::Notice {
                        text: format!("已加载 Skill：{name}"),
                    }));
                }
            }
            return Ok(notices);
        }
        if kind == "contextCompaction" {
            return Ok(
                if completed && self.tools.insert("latte-compaction-notice".into()) {
                    vec![Action::Event(EventKind::Notice {
                        text: "已压缩会话上下文。".into(),
                    })]
                } else {
                    vec![]
                },
            );
        }
        if kind == "enteredReviewMode" || kind == "reasoning" {
            return Ok(vec![Action::Event(EventKind::Progress {
                phase: ExecutionPhase::Thinking,
            })]);
        }
        if kind == "exitedReviewMode" {
            return Ok(
                if completed
                    && self.streamed.is_empty()
                    && let Some(review) = item["review"].as_str().filter(|s| !s.trim().is_empty())
                {
                    if let Some(context) = &mut self.title_context {
                        context.reply(review);
                    }
                    self.streamed.insert(id);
                    vec![Action::Event(EventKind::Text {
                        text: review.into(),
                    })]
                } else {
                    vec![]
                },
            );
        }
        if kind == "agentMessage" {
            return Ok(if completed && !self.streamed.contains(&id) {
                let text = item["text"].as_str().context("Agent 回复无效")?;
                if let Some(context) = &mut self.title_context {
                    context.reply(text);
                }
                if self.streamed.len() >= 4096 {
                    bail!("Agent 消息数量超出限制");
                }
                self.streamed.insert(id);
                vec![Action::Event(EventKind::Text { text: text.into() })]
            } else {
                vec![]
            });
        }
        let name = match kind {
            "commandExecution" => "Bash".to_owned(),
            "fileChange" => "FileChange".into(),
            "mcpToolCall" => format!(
                "mcp__{}__{}",
                item["server"].as_str().unwrap_or("unknown"),
                item["tool"].as_str().unwrap_or("unknown")
            ),
            "dynamicToolCall" => field(item, "tool")?.into(),
            "webSearch" => "WebSearch".into(),
            "collabAgentToolCall" => "Agent".into(),
            _ => return Ok(vec![]),
        };
        if kind == "collabAgentToolCall" {
            // Receiver IDs are evidence of native work even before a state snapshot.
            // Missing state stays busy; only an explicit terminal snapshot releases it.
            for child in item["receiverThreadIds"].as_array().into_iter().flatten() {
                let child = child.as_str().context("Agent 子智能体 ID 无效")?;
                if self.children.len() >= 512 && !self.children.contains(child) {
                    bail!("Agent 子智能体数量超出限制");
                }
                self.children.insert(child.into());
            }
            if let Some(states) = item["agentsStates"].as_object() {
                for (child, state) in states {
                    // `interrupted` entered the native enum for a child whose
                    // current run was stopped. Keep it terminal here: the
                    // receiver IDs above must not resurrect a child that a
                    // preceding activity snapshot already released.
                    if matches!(
                        state["status"].as_str(),
                        Some("completed" | "errored" | "shutdown" | "notFound" | "interrupted")
                    ) {
                        self.children.remove(child);
                        self.child_activity_turns.remove(child);
                    } else {
                        if self.children.len() >= 512 && !self.children.contains(child) {
                            bail!("Agent 子智能体数量超出限制");
                        }
                        self.children.insert(child.clone());
                    }
                }
            }
        }
        let mut actions = Vec::new();
        if !completed && kind == "commandExecution" {
            if self.in_flight_commands.len() >= 512 && !self.in_flight_commands.contains_key(&id) {
                bail!("Agent 进行中命令数量超出限制");
            }
            self.in_flight_commands
                .insert(id.clone(), (command_process(item), command_label(item)));
        }
        if !self.tools.contains(&id) && !self.background_commands.contains_key(&id) {
            if self.tools.len() >= 4096 {
                bail!("Agent 工具数量超出限制");
            }
            self.tools.insert(id.clone());
            let input = if kind == "commandExecution" {
                json!({"command":item["command"],"cwd":item["cwd"]})
            } else if kind == "mcpToolCall" || kind == "dynamicToolCall" {
                item["arguments"].clone()
            } else {
                item.clone()
            };
            actions.push(Action::Event(EventKind::Tool {
                id: id.clone(),
                name,
                input,
            }));
        }
        if completed {
            if kind == "commandExecution" && item["status"] == "backgrounded" {
                if self.background_commands.len() >= 512
                    && !self.background_commands.contains_key(&id)
                {
                    bail!("Agent 后台命令数量超出限制");
                }
                let process = command_process(item).or_else(|| {
                    self.background_commands
                        .get(&id)
                        .and_then(|command| command.process.clone())
                });
                let turn = self
                    .background_commands
                    .get(&id)
                    .map(|command| command.turn.clone())
                    .or_else(|| self.turn.clone())
                    .context("Agent 后台命令缺少轮次身份")?;
                // The background ledger owns this command now.
                let prev_in_flight = self.in_flight_commands.remove(&id);
                let cmd_text = command_label(item)
                    .or_else(|| prev_in_flight.and_then(|(_, cmd)| cmd))
                    .or_else(|| {
                        self.background_commands
                            .get(&id)
                            .and_then(|entry| entry.command.clone())
                    });
                let has_same_proc = process.as_ref().is_some_and(|proc_id| {
                    self.background_commands.iter().any(|(other_id, entry)| {
                        other_id != &id && entry.process.as_ref() == Some(proc_id)
                    })
                });
                // item/completed ends the tool's foreground wait, not the
                // process. Keep the Tool unresolved; a result would imply success
                // in existing clients. Notices preserve output/identity without
                // changing the shared wire contract or inventing an exit status.
                actions.push(Action::Event(EventKind::Notice {
                    text: format!(
                        "命令已转入后台，结果待确认（工具 ID：{id}，进程 ID：{}）\n{}",
                        process.as_deref().unwrap_or("未提供"),
                        // Preserve output directly, without duplicating rawOutput
                        // or JSON-escaping it again inside the persisted notice.
                        item["aggregatedOutput"].as_str().unwrap_or_default()
                    ),
                }));
                if !has_same_proc {
                    actions.push(Action::BackgroundTask(
                        continue_protocol::BackgroundTaskUpdate {
                            id: id.clone(),
                            tool_use_id: Some(id.clone()),
                            title: cmd_text.clone(),
                            command: cmd_text.clone(),
                            status: Some(continue_protocol::SubagentStatus::Running),
                            summary: None,
                        },
                    ));
                }
                self.background_commands.insert(
                    id,
                    BackgroundCommand {
                        turn,
                        process,
                        command: cmd_text,
                    },
                );
                return Ok(actions);
            }
            let status = item["status"].as_str();
            // Codex ends an in-flight sub-agent tool call with `interrupted`
            // when the turn is stopped. It is a terminal snapshot, not a
            // malformed one; letting it fail the actor would turn a user stop
            // into a failed session.
            let terminal = matches!(status, Some("completed" | "failed" | "declined"))
                || (kind == "collabAgentToolCall" && status == Some("interrupted"));
            if kind != "webSearch" && !terminal {
                bail!("Agent 工具完成状态无效");
            }
            if kind == "commandExecution" {
                self.in_flight_commands.remove(&id);
            }
            let is_error = matches!(status, Some("failed" | "declined" | "interrupted"))
                || item["success"] == false
                || item["exitCode"].as_i64().is_some_and(|code| code != 0);
            let content = if kind == "commandExecution" {
                item["aggregatedOutput"].clone()
            } else if item.get("result").is_some() {
                item["result"].clone()
            } else {
                item.clone()
            };
            if kind == "commandExecution" {
                let mut settled_bg_ids = Vec::new();
                if matches!(item["status"].as_str(), Some("completed" | "failed"))
                    && self.background_commands.remove(&id).is_some()
                {
                    settled_bg_ids.push(id.clone());
                }
                // Native write_stdin/poll calls may have a new item ID. Only an
                // explicit process exit releases matching background work; a
                // declined or failed polling request alone cannot do so.
                if matches!(item["status"].as_str(), Some("completed" | "failed"))
                    && item["exitCode"].as_i64().is_some()
                    && let Some(process) = command_process(item)
                {
                    self.background_commands.retain(|bg_id, command| {
                        if command.process.as_ref() == Some(&process) {
                            settled_bg_ids.push(bg_id.clone());
                            false
                        } else {
                            true
                        }
                    });
                    self.in_flight_commands
                        .retain(|_, (pending_proc, _)| pending_proc.as_ref() != Some(&process));
                }
                let final_status = if is_error {
                    continue_protocol::SubagentStatus::Failed
                } else {
                    continue_protocol::SubagentStatus::Completed
                };
                for bg_id in settled_bg_ids {
                    actions.push(Action::BackgroundTask(
                        continue_protocol::BackgroundTaskUpdate {
                            id: bg_id.clone(),
                            tool_use_id: Some(bg_id),
                            title: None,
                            command: None,
                            status: Some(final_status),
                            summary: None,
                        },
                    ));
                }
            }
            actions.push(Action::Event(EventKind::ToolResult {
                id,
                content,
                is_error,
            }));
        }
        Ok(actions)
    }
}
impl AgentAdapter for AppServer {
    fn can_reconfigure(&self) -> bool {
        self.phase == Phase::Ready && !self.has_background_work() && self.pending.is_empty()
    }
    fn can_start_turn(&self) -> bool {
        // Live children must not fence the next turn: their terminal snapshots
        // are only observed inside a turn, so blocking here would deadlock the
        // session. Reconfiguration stays fenced by `can_reconfigure`.
        self.phase == Phase::Ready && self.pending.is_empty()
    }
    fn has_background_work(&self) -> bool {
        !self.children.is_empty() || !self.background_commands.is_empty()
    }
    fn awaits_forwarded_reply(&self, request_id: &str) -> bool {
        self.pending.values().any(|pending| {
            pending
                .queued_input
                .as_ref()
                .is_some_and(|(id, _)| id == request_id)
        })
    }
    fn knows_subagent(&self, _: &str) -> bool {
        false
    }
    fn skill_path(&self, name: &str) -> Option<super::NativeSkillEntry> {
        self.skills.as_ref()?.get(name).cloned()
    }
    fn take_discovered_skill_paths(&mut self) -> Option<HashMap<String, super::NativeSkillEntry>> {
        self.skills.take()
    }
    fn set_session_title(&mut self, title: Option<String>, resuming: bool, title_requested: bool) {
        self.native_named = title.is_some();
        self.title_attempted = title_requested;
        self.title = if resuming { None } else { title };
    }
    fn set_side_parent(&mut self, native_id: String) -> Result<()> {
        self.side_parent = Some(native_id);
        Ok(())
    }
    fn prediction_snapshot(&self, _config: &LaunchConfig) -> Option<crate::predictions::Snapshot> {
        if !self.codex || self.side_parent.is_some() {
            return None;
        }
        let config = self.config.clone()?;
        if config.model.is_none() || (config.provider.is_none() && self.title_provider.is_none()) {
            return None;
        }
        Some(crate::predictions::Snapshot {
            config,
            native_provider: self.title_provider.clone(),
        })
    }
    fn command(
        &mut self,
        binary: &str,
        cwd: &str,
        resume: Option<&str>,
        config: &LaunchConfig,
    ) -> Result<AgentCommand> {
        if !matches!(
            config.permission_mode.as_deref(),
            None | Some("default" | "bypass_permissions")
        ) && !(self.side_parent.is_some()
            && config.permission_mode.as_deref() == Some("inherit"))
        {
            bail!("{} 不支持所选权限模式", self.name());
        }
        self.platform_instructions = crate::skills::platform_instructions(&config.settings_dir);
        self.cwd = cwd.into();
        self.resume = resume.map(str::to_owned);
        let mut resolved = config.clone();
        if resolved.model.is_none() {
            resolved.model = resolved.provider.as_ref().map(|p| p.metadata.model.clone());
        }
        self.model_provider = resolved
            .provider
            .as_ref()
            .map(|provider| {
                if self.codex && self.side_parent.is_some() {
                    super::codex::side_provider_id(&provider.metadata)
                } else {
                    Ok(provider::id())
                }
            })
            .transpose()?;
        self.config = Some(resolved);
        let mut command = crate::agent_environment::configured_command(
            binary,
            Some(std::path::Path::new(cwd)),
            &config.environment,
        );
        command.envs(&config.environment.0);
        command.args(["app-server", "--stdio"]).current_dir(cwd);
        if let Some(provider) = &config.provider {
            let id = self
                .model_provider
                .as_deref()
                .context("Agent Provider ID 缺失")?;
            if self.codex {
                super::codex::configure_provider(&mut command, provider, id)?;
            } else {
                provider::configure(&mut command, provider, id)?;
            }
        }
        Ok(AgentCommand {
            command,
            _settings: None,
            sideband: None,
        })
    }
    fn advance(&mut self, input: Input<'_>) -> Result<Vec<Action>> {
        match input {
            Input::Sideband(_) => Ok(vec![]),
            Input::Open if self.phase == Phase::Fresh => self.initialize(),
            Input::DiscoverCommands => {
                self.discovering = true;
                self.initialize()
            }
            Input::Start { prompt } => match self.phase {
                Phase::Fresh => {
                    if let Some((name, body)) = parse_slash(prompt)
                        && self.side_parent.is_none()
                        && name == "compact"
                        && !body.is_empty()
                    {
                        bail!("{} 命令 /compact 不接受额外参数或引用", self.name());
                    }
                    self.pending_prompt = Some(prompt.into());
                    self.initialize()
                }
                Phase::Ready => self.start(prompt),
                _ => bail!("Agent 当前不能开始新一轮任务"),
            },
            Input::Interrupt => self.interrupt(),
            Input::Queue { request_id, prompt } => self.steer(request_id, prompt),
            Input::RenameTitle { title, .. } => {
                if !matches!(self.phase, Phase::Ready | Phase::Running) || self.rename.is_some() {
                    bail!("Agent 会话尚未就绪或标题修改待确认");
                }
                self.rename = Some(title.into());
                Ok(vec![self.request(
                    "thread/name/set",
                    json!({"threadId":self.thread,"name":title}),
                )?])
            }
            Input::Approval { id, input, allow } => {
                let method = self.approvals.remove(id).context("Agent 审批已过期")?;
                let native_id: Value = serde_json::from_str(id).context("Agent 审批 ID 无效")?;
                let result = match Some(method) {
                    Some(
                        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval",
                    ) => json!({"decision":if allow {"accept"}else{"decline"}}),
                    Some("item/permissions/requestApproval") => {
                        json!({"permissions":if allow {input["permissions"].clone()}else{json!({})},"scope":"turn"})
                    }
                    _ => bail!("Agent 审批类型不匹配"),
                };
                Ok(vec![write(json!({"id":native_id,"result":result}))?])
            }
            Input::QuestionAnswer {
                input,
                questions,
                answers,
                ..
            } => {
                let mut mapped = serde_json::Map::new();
                if let Some(answers) = answers {
                    for answer in answers {
                        let question = questions
                            .iter()
                            .find(|q| q.id == answer.question_id)
                            .context("Agent 问题不匹配")?;
                        let mut values = Vec::new();
                        for index in answer.option_indices {
                            values.push(
                                question
                                    .options
                                    .get(index as usize)
                                    .context("Agent 问题选项无效")?
                                    .label
                                    .clone(),
                            );
                        }
                        if let Some(text) = answer.text.filter(|s| !s.trim().is_empty()) {
                            values.push(text);
                        }
                        mapped.insert(question.id.clone(), json!({"answers":values}));
                    }
                }
                Ok(vec![write(
                    json!({"id":input["id"],"result":{"answers":mapped}}),
                )?])
            }
            Input::Message(line) => {
                let message: Value = serde_json::from_str(line).context("Agent 返回无效 JSON")?;
                if message.get("method").is_some() {
                    if message.get("id").is_some() {
                        self.native_request(&message)
                    } else {
                        self.notification(&message)
                    }
                } else {
                    self.response(&message)
                }
            }
            _ => bail!("Agent 会话状态不支持此操作"),
        }
    }
}
fn questions(params: &Value) -> Result<Vec<UserQuestion>> {
    let source = params["questions"]
        .as_array()
        .filter(|q| !q.is_empty() && q.len() <= 8)
        .context("Agent 问题数量无效")?;
    let mut ids = HashSet::new();
    source
        .iter()
        .map(|q| {
            if q["isSecret"] == true {
                bail!("Continue 尚不支持 AppServer 密文问题");
            }
            let id = field(q, "id")?.to_owned();
            if !ids.insert(id.clone()) {
                bail!("Agent 问题 ID 重复");
            }
            let options = q["options"]
                .as_array()
                .map(|options| {
                    if options.len() > 32 {
                        bail!("Agent 问题选项超出限制");
                    }
                    options
                        .iter()
                        .map(|o| {
                            Ok(QuestionOption {
                                label: field(o, "label")?.into(),
                                description: o["description"].as_str().unwrap_or_default().into(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?
                .unwrap_or_default();
            Ok(UserQuestion {
                id,
                header: q["header"].as_str().unwrap_or_default().into(),
                text: q["question"].as_str().context("Agent 问题文本缺失")?.into(),
                options,
                multi_select: q["multiSelect"] == true,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> LaunchConfig {
        LaunchConfig {
            environment: Default::default(),
            traex_model: None,
            provider: None,
            settings_dir: std::env::temp_dir(),
            model: Some("native-model".into()),
            effort: None,
            permission_mode: Some("default".into()),
        }
    }
    #[test]
    fn side_chat_keeps_legacy_none_read_only_and_passes_inherit_or_explicit_modes() {
        for codex in [true, false] {
            for (resume, mode, read_only, expected_sandbox, expected_approval) in [
                (None, None, true, json!("read-only"), json!("never")),
                (
                    Some("child".to_owned()),
                    None,
                    true,
                    json!("read-only"),
                    json!("never"),
                ),
                (
                    None,
                    Some("inherit".to_owned()),
                    false,
                    Value::Null,
                    Value::Null,
                ),
                (
                    Some("child".to_owned()),
                    Some("inherit".to_owned()),
                    false,
                    Value::Null,
                    Value::Null,
                ),
                (
                    None,
                    Some("default".to_owned()),
                    false,
                    json!("workspace-write"),
                    json!("on-request"),
                ),
                (
                    Some("child".to_owned()),
                    Some("bypass_permissions".to_owned()),
                    false,
                    json!("danger-full-access"),
                    json!("never"),
                ),
            ] {
                let mut agent = AppServer {
                    codex,
                    config: Some(LaunchConfig {
                        permission_mode: mode,
                        ..config()
                    }),
                    side_parent: Some("parent".into()),
                    resume,
                    ..Default::default()
                };
                agent.request("config/read", json!({})).unwrap();
                let response = json!({"id":"latte-1", "result":{"config":{
                    "developer_instructions":null, "model_provider":"native",
                    "mcp_servers":{"external.tools":{"url":"https://example.invalid/tools"}}
                }}});
                let frames = encoded(&agent.response(&response).unwrap());
                let params = &frames[0]["params"];
                assert_eq!(
                    frames[0]["method"],
                    if agent.resume.is_some() {
                        "thread/resume"
                    } else {
                        "thread/fork"
                    }
                );
                if read_only {
                    assert_eq!(
                        params["config"]["mcp_servers"]["external.tools"]["enabled"],
                        false
                    );
                    assert_eq!(params["config"]["features.plugins"], false);
                    assert_eq!(params["config"]["features.apps"], false);
                    assert!(
                        params["developerInstructions"]
                            .as_str()
                            .unwrap()
                            .contains("This is a read-only side conversation.")
                    );
                } else {
                    assert!(params.get("config").is_none());
                    assert!(
                        params["developerInstructions"]
                            .as_str()
                            .unwrap()
                            .contains("Act only on new requests in this conversation.")
                    );
                }
                assert_eq!(params["sandbox"], expected_sandbox);
                assert_eq!(params["approvalPolicy"], expected_approval);
            }
        }
    }

    #[test]
    fn command_allows_inherit_permission_only_for_side_chat_create_and_reopen() {
        let inherit = LaunchConfig {
            permission_mode: Some("inherit".into()),
            ..config()
        };
        let unsupported = LaunchConfig {
            permission_mode: Some("accept_edits".into()),
            ..config()
        };
        for (codex, binary, expected_name) in [(true, "codex", "Codex"), (false, "traex", "Traex")]
        {
            let mut main = AppServer {
                codex,
                ..Default::default()
            };
            let err = main
                .command(binary, "/tmp", None, &inherit)
                .err()
                .expect("main session must reject inherit")
                .to_string();
            assert_eq!(err, format!("{expected_name} 不支持所选权限模式"));

            for resume in [None, Some("side-thread-1")] {
                let mut side = AppServer {
                    codex,
                    ..Default::default()
                };
                side.set_side_parent("parent-thread".into()).unwrap();
                assert!(
                    side.command(binary, "/tmp", resume, &unsupported).is_err(),
                    "side chat must still reject unsupported modes"
                );
                side.command(binary, "/tmp", resume, &inherit).unwrap();
                let init = encoded(&if resume.is_some() {
                    side.advance(Input::Open).unwrap()
                } else {
                    side.advance(Input::Start { prompt: "side" }).unwrap()
                });
                assert_eq!(init[0]["method"], "initialize");
                let read = encoded(&message(&mut side, json!({"id":"latte-1","result":{}})));
                assert_eq!(read.last().unwrap()["method"], "config/read");
                let open = encoded(&message(
                    &mut side,
                    json!({"id":"latte-2","result":{"config":{"developer_instructions":null,"model_provider":"native"}}}),
                ));
                assert_eq!(
                    open[0]["method"],
                    if resume.is_some() {
                        "thread/resume"
                    } else {
                        "thread/fork"
                    }
                );
                assert!(open[0]["params"].get("sandbox").is_none());
                assert!(open[0]["params"].get("approvalPolicy").is_none());
            }
        }
    }

    #[test]
    fn side_chat_rejects_wrong_thread_or_permissions_before_starting_a_turn() {
        for (mode, id, parent, sandbox, approval) in [
            (None, "parent", "parent", "readOnly", "never"),
            (None, "child", "other", "readOnly", "never"),
            (None, "child", "parent", "workspaceWrite", "never"),
            (None, "child", "parent", "readOnly", "on-request"),
            (
                Some("inherit".to_owned()),
                "parent",
                "parent",
                "workspaceWrite",
                "on-request",
            ),
            (
                Some("inherit".to_owned()),
                "child",
                "other",
                "workspaceWrite",
                "on-request",
            ),
            (
                Some("default".to_owned()),
                "child",
                "parent",
                "readOnly",
                "on-request",
            ),
            (
                Some("default".to_owned()),
                "child",
                "parent",
                "workspaceWrite",
                "never",
            ),
            (
                Some("bypass_permissions".to_owned()),
                "child",
                "parent",
                "workspaceWrite",
                "never",
            ),
        ] {
            let mut agent = AppServer {
                side_parent: Some("parent".into()),
                pending_prompt: Some("side question".into()),
                config: Some(LaunchConfig {
                    permission_mode: mode,
                    ..config()
                }),
                ..Default::default()
            };
            agent.open_thread().unwrap();
            let response = json!({"id":"latte-1", "result":{
                "thread":{"id":id,"forkedFromId":parent}, "sandbox":{"type":sandbox},
                "approvalPolicy":approval
            }});
            assert!(agent.response(&response).is_err());
            assert!(agent.thread.is_none());
            assert!(agent.pending.is_empty());
        }
    }

    #[test]
    fn codex_provider_recovery_forks_the_child_once_before_sending_the_prompt() {
        let config = LaunchConfig {
            permission_mode: None,
            ..config()
        };
        for error_type in [
            "modelProviderNotConfigured",
            "modelProviderMismatch",
            "modelProviderPolicyConflict",
        ] {
            let mut agent = AppServer {
                codex: true,
                phase: Phase::Opening,
                side_parent: Some("parent".into()),
                resume: Some("old-child".into()),
                pending_prompt: Some("continue here".into()),
                config: Some(config.clone()),
                model_provider: Some("current-provider".into()),
                ..Default::default()
            };
            assert_eq!(
                encoded(&agent.open_thread().unwrap())[0]["method"],
                "thread/resume"
            );
            let error = json!({"id":"latte-1", "error":{
                "code":-32600, "message":"provider admission rejected",
                "data":{"type":error_type}
            }});
            if error_type == "modelProviderPolicyConflict" {
                assert!(agent.response(&error).is_err());
                assert!(agent.pending.is_empty());
                continue;
            }
            let writes = encoded(&agent.response(&error).unwrap());
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0]["method"], "thread/fork");
            assert_eq!(writes[0]["params"]["threadId"], "old-child");
            assert_eq!(writes[0]["params"]["modelProvider"], "current-provider");
            assert_eq!(writes[0]["params"]["sandbox"], "read-only");

            let actions = message(
                &mut agent,
                json!({"id":"latte-2", "result":{
                    "thread":{"id":"new-child", "forkedFromId":"old-child"},
                    "sandbox":{"type":"readOnly"}, "approvalPolicy":"never"
                }}),
            );
            assert!(matches!(&actions[0],
                Action::InheritSideChatTitleCredentials { source, target }
                    if source == "old-child" && target == "new-child"
            ));
            assert!(matches!(&actions[1], Action::NativeSession(id) if id == "new-child"));
            let writes = encoded(&actions);
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0]["method"], "turn/start");
            assert_eq!(writes[0]["params"]["threadId"], "new-child");
            assert_eq!(writes[0]["params"]["input"][0]["text"], "continue here");
        }
    }

    fn encoded(actions: &[Action]) -> Vec<Value> {
        actions
            .iter()
            .filter_map(|a| {
                if let Action::Write(b) = a {
                    Some(serde_json::from_slice(b).unwrap())
                } else {
                    None
                }
            })
            .collect()
    }
    fn message(agent: &mut AppServer, value: Value) -> Vec<Action> {
        agent.advance(Input::Message(&value.to_string())).unwrap()
    }
    fn opened() -> AppServer {
        let mut agent = AppServer::default();
        agent.command("traex", "/tmp", None, &config()).unwrap();
        agent.advance(Input::Open).unwrap();
        message(&mut agent, json!({"id":"latte-1","result":{}}));
        message(
            &mut agent,
            json!({"id":"latte-2","result":{"config":{"model_provider":"native-provider","model":"native-default"}}}),
        );
        message(
            &mut agent,
            json!({"id":"latte-3","result":{"thread":{"id":"t"}}}),
        );
        agent
    }
    fn running() -> AppServer {
        let mut agent = opened();
        agent.advance(Input::Start { prompt: "hello" }).unwrap();
        message(
            &mut agent,
            json!({"id":"latte-4","result":{"turn":{"id":"turn"}}}),
        );
        agent
    }
    #[test]
    fn generated_titles_are_optional_correlated_and_never_manual_names() {
        let mut agent = running();
        let done = message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(done.iter().any(|a| matches!(a, Action::MetadataWrite(_))));
        assert!(agent.can_start_turn());
        for (thread, request) in [("other", "latte-generate-title"), ("t", "other")] {
            assert!(message(&mut agent, json!({"method":"thread/name/generated","params":{"threadId":thread,"turnId":request,"name":"wrong"}})).is_empty());
        }
        let notification = json!({"method":"thread/name/generated","params":{"threadId":"t","turnId":"latte-generate-title","name":"修复附件拖入"}});
        assert!(
            matches!(&message(&mut agent, notification.clone())[..], [Action::GeneratedTitle { native_session_id, title }] if native_session_id == "t" && title == "修复附件拖入")
        );
        assert!(message(&mut agent, notification).is_empty());
        assert!(!agent.native_named);
        assert!(agent.can_start_turn());
    }

    #[test]
    fn codex_title_context_uses_visible_reply_once_and_skips_failed_or_named_turns() {
        for status in ["completed", "failed", "interrupted"] {
            for named in [false, true] {
                let mut agent = running();
                agent.codex = true;
                agent.native_named = named;
                message(
                    &mut agent,
                    json!({"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"turn","itemId":"reply","delta":"修复了附件拖入失败"}}),
                );
                message(
                    &mut agent,
                    json!({"method":"item/reasoning/textDelta","params":{"threadId":"t","turnId":"turn","delta":"PRIVATE_REASONING"}}),
                );
                let done = message(
                    &mut agent,
                    json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":status}}}),
                );
                let request = done.iter().find_map(|a| match a {
                    Action::GenerateTitle { description, .. } => Some(description),
                    _ => None,
                });
                assert_eq!(request.is_some(), status == "completed" && !named);
                if let Some(description) = request {
                    assert_eq!(description, "hello\n\nAssistant reply:\n修复了附件拖入失败");
                }
                assert!(agent.can_start_turn());
            }
        }
    }
    /// A resumed process for an existing native thread, with the durable
    /// title-request marker set by the spawn contract.
    fn resumed_running(title_requested: bool) -> AppServer {
        let mut agent = AppServer::default();
        agent
            .command("traex", "/tmp", Some("t"), &config())
            .unwrap();
        agent.set_session_title(None, true, title_requested);
        agent.advance(Input::Open).unwrap();
        message(&mut agent, json!({"id":"latte-1","result":{}}));
        message(
            &mut agent,
            json!({"id":"latte-2","result":{"config":{"model_provider":"native-provider","model":"native-default"}}}),
        );
        message(
            &mut agent,
            json!({"id":"latte-3","result":{"thread":{"id":"t"}}}),
        );
        agent.advance(Input::Start { prompt: "followup" }).unwrap();
        message(
            &mut agent,
            json!({"id":"latte-4","result":{"turn":{"id":"turn"}}}),
        );
        agent
    }
    #[test]
    fn resumed_app_servers_generate_once_when_title_was_never_requested() {
        for codex in [true, false] {
            let mut agent = resumed_running(false);
            agent.codex = codex;
            let done = message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
            );
            assert!(
                done.iter().any(|a| matches!(a, Action::TitleRequested)),
                "the durable once marker accompanies the request"
            );
            assert!(done.iter().any(|a| if codex {
                matches!(a, Action::GenerateTitle { .. })
            } else {
                matches!(a, Action::MetadataWrite(_))
            }));
        }
    }
    #[test]
    fn title_requested_suppresses_app_server_generation() {
        for codex in [true, false] {
            let mut agent = resumed_running(true);
            agent.codex = codex;
            let done = message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
            );
            assert!(done.iter().all(|a| !matches!(
                a,
                Action::TitleRequested | Action::GenerateTitle { .. } | Action::MetadataWrite(_)
            )));
        }
    }
    #[test]
    fn platform_skills_are_thread_local_and_follow_host_preferences_on_start_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config();
        config.settings_dir = dir.path().into();
        for enabled in [true, false] {
            std::fs::write(dir.path().join("skills.json"), json!({"platform":{"platform:continue-context":if enabled { "enabled" } else { "uninstalled" }}}).to_string()).unwrap();
            for resume in [None, Some("native-thread")] {
                let mut agent = AppServer::default();
                agent.command("traex", "/tmp", resume, &config).unwrap();
                let frames = encoded(&agent.open_thread().unwrap());
                assert_eq!(
                    frames[0]["method"],
                    if resume.is_some() {
                        "thread/resume"
                    } else {
                        "thread/start"
                    }
                );
                assert_eq!(
                    frames[0]["params"]["developerInstructions"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Continue platform skill"),
                    enabled
                );
                assert!(frames[0]["params"].get("input").is_none());
            }
        }
    }
    #[test]
    fn platform_skills_append_native_developer_instructions_without_replacing_them() {
        let mut agent = AppServer::default();
        agent.command("traex", "/tmp", None, &config()).unwrap();
        agent.advance(Input::Open).unwrap();
        let init = encoded(&message(&mut agent, json!({"id":"latte-1","result":{}})));
        assert_eq!(init.last().unwrap()["method"], "config/read");
        let actions = message(
            &mut agent,
            json!({"id":"latte-2","result":{"config":{"model_provider":"native","developer_instructions":"KEEP_USER_INSTRUCTIONS"}}}),
        );
        let frames = encoded(&actions);
        assert!(
            frames[0]["params"]["developerInstructions"]
                .as_str()
                .unwrap()
                .starts_with("KEEP_USER_INSTRUCTIONS\n\nContinue")
        );
    }

    #[test]
    fn missing_or_malformed_native_instruction_fields_preserve_cli_defaults() {
        for native in [None, Some(json!({"unexpected":"shape"})), Some(Value::Null)] {
            let mut agent = AppServer::default();
            agent.command("traex", "/tmp", None, &config()).unwrap();
            agent.advance(Input::Open).unwrap();
            message(&mut agent, json!({"id":"latte-1","result":{}}));
            let mut config = json!({"model_provider":"native"});
            if let Some(value) = &native {
                config["developer_instructions"] = value.clone();
            }
            let actions = message(
                &mut agent,
                json!({"id":"latte-2","result":{"config":config}}),
            );
            let frames = encoded(&actions);
            assert_eq!(frames[0]["method"], "thread/start");
            assert_eq!(
                frames[0]["params"].get("developerInstructions").is_some(),
                native == Some(Value::Null)
            );
        }
    }
    #[test]
    fn open_is_prompt_free_and_resume_is_identity_bound() {
        let mut agent = AppServer::default();
        agent
            .command("traex", "/tmp", Some("t"), &config())
            .unwrap();
        let writes = encoded(&agent.advance(Input::Open).unwrap());
        assert_eq!(writes[0]["method"], "initialize");
        let writes = encoded(&message(&mut agent, json!({"id":"latte-1","result":{}})));
        assert_eq!(writes[1]["method"], "config/read");
        let writes = encoded(&message(
            &mut agent,
            json!({"id":"latte-2","result":{"config":{"model_provider":"current-cli"}}}),
        ));
        assert_eq!(writes[0]["params"]["modelProvider"], "current-cli");
        assert_eq!(writes[0]["method"], "thread/resume");
        assert_eq!(writes[0]["params"]["threadId"], "t");
        assert_eq!(writes[0]["params"]["sandbox"], "workspace-write");
        assert!(!writes.iter().any(|v| v["method"] == "turn/start"));
        assert!(
            agent
                .advance(Input::Message(
                    r#"{"id":"latte-3","result":{"thread":{"id":"different"}}}"#
                ))
                .is_err()
        );
    }
    #[test]
    fn only_the_active_native_turn_can_stream_or_finish() {
        let mut agent = running();
        assert!(message(&mut agent,json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"turn","status":"completed"}}})).is_empty());
        assert!(message(&mut agent,json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"stale","status":"completed"}}})).is_empty());
        let actions = message(
            &mut agent,
            json!({"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"turn","itemId":"msg","delta":"hello"}}),
        );
        assert!(
            actions
                .iter()
                .any(|a| matches!(a,Action::Event(EventKind::Text {text}) if text=="hello"))
        );
        assert!(message(&mut agent,json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"msg","type":"agentMessage","text":"hello"}}})).is_empty());
        let actions = message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(matches!(
            actions.as_slice(),
            [
                Action::TitleRequested,
                Action::MetadataWrite(_),
                Action::Finished { failed: false, .. }
            ]
        ));
        assert!(agent.can_reconfigure());
    }
    #[test]
    fn completion_before_start_evidence_is_replayed_only_for_the_admitted_turn() {
        for started_notification in [false, true] {
            for stop in [false, true] {
                let mut agent = opened();
                agent.advance(Input::Start { prompt: "hello" }).unwrap();
                if stop {
                    assert!(agent.advance(Input::Interrupt).unwrap().is_empty());
                }
                for (thread, turn) in [("other", "turn"), ("t", "stale"), ("t", "turn")] {
                    assert!(message(&mut agent, json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"completed"}}})).is_empty());
                }
                assert!(!agent.can_reconfigure());
                let actions = message(
                    &mut agent,
                    if started_notification {
                        json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"turn"}}})
                    } else {
                        json!({"id":"latte-4","result":{"turn":{"id":"turn"}}})
                    },
                );
                assert!(matches!(actions[0], Action::NativeSession(_)));
                let actions: Vec<_> = actions
                    .into_iter()
                    .filter(|a| !matches!(a, Action::MetadataWrite(_) | Action::TitleRequested))
                    .collect();
                assert!(matches!(actions[1], Action::Finished { failed: false, .. }));
                assert_eq!(actions.len(), if stop { 3 } else { 2 });
                if stop {
                    assert!(matches!(actions[2], Action::Interrupted));
                }
                if started_notification {
                    assert!(
                        message(
                            &mut agent,
                            json!({"id":"latte-4","result":{"turn":{"id":"turn"}}})
                        )
                        .is_empty()
                    );
                }
                assert!(agent.can_reconfigure());
                assert!(agent.early_completions.is_empty());
            }
        }
        let mut agent = opened();
        agent.advance(Input::Start { prompt: "hello" }).unwrap();
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"stale","status":"completed"}}}),
        );
        let actions = message(
            &mut agent,
            json!({"id":"latte-4","result":{"turn":{"id":"current"}}}),
        );
        assert!(matches!(actions.as_slice(), [Action::NativeSession(_)]));
        assert!(
            !agent.can_reconfigure(),
            "stale completion cannot settle the admitted turn"
        );
    }
    #[test]
    fn completion_only_text_is_bounded_deduplicated_and_reset_each_turn() {
        let mut agent = running();
        let completed = json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"msg","type":"agentMessage","text":"hello"}}});
        let actions = message(&mut agent, completed.clone());
        assert!(
            matches!(actions.as_slice(), [Action::Event(EventKind::Text {text})] if text == "hello")
        );
        assert!(message(&mut agent, completed.clone()).is_empty());
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        agent.advance(Input::Start { prompt: "again" }).unwrap();
        message(
            &mut agent,
            json!({"id":"latte-5","result":{"turn":{"id":"turn"}}}),
        );
        assert!(matches!(
            message(&mut agent, completed).as_slice(),
            [Action::Event(EventKind::Text { .. })]
        ));
        for index in 1..4096 {
            agent
                .item(
                    &json!({"id":format!("msg-{index}"),"type":"agentMessage","text":"text"}),
                    true,
                )
                .unwrap();
        }
        assert!(
            agent
                .item(
                    &json!({"id":"overflow","type":"agentMessage","text":"text"}),
                    true
                )
                .is_err()
        );
        assert!(
            agent
                .item(
                    &json!({"id":"msg","type":"agentMessage","text":"hello"}),
                    true
                )
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn interrupt_errors_are_obsolete_only_after_that_turn_completes() {
        for completion_first in [false, true] {
            let mut agent = running();
            agent.advance(Input::Interrupt).unwrap();
            if completion_first {
                message(
                    &mut agent,
                    json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
                );
            }
            let result = agent.advance(Input::Message(
                r#"{"id":"latte-5","error":{"code":-32602,"message":"turn not found"}}"#,
            ));
            if completion_first {
                assert!(matches!(result.unwrap().as_slice(), [Action::Interrupted]));
                assert!(agent.can_reconfigure());
            } else {
                assert!(
                    result.is_err(),
                    "an active turn's interrupt failure must be reported"
                );
            }
        }
        let mut agent = running();
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        agent.advance(Input::Start { prompt: "again" }).unwrap();
        message(
            &mut agent,
            json!({"id":"latte-5","result":{"turn":{"id":"next"}}}),
        );
        agent.advance(Input::Interrupt).unwrap();
        assert!(
            agent
                .advance(Input::Message(
                    r#"{"id":"latte-6","error":{"message":"failed to interrupt next turn"}}"#
                ))
                .is_err()
        );
    }
    #[test]
    fn approvals_preserve_numeric_native_ids_and_never_grant_session_cache() {
        let mut agent = running();
        let actions = message(
            &mut agent,
            json!({"id":71,"method":"item/commandExecution/requestApproval","params":{"threadId":"t","turnId":"turn","itemId":"tool","command":"cat /private/file"}}),
        );
        let Action::Approval { input, .. } = &actions[0] else {
            panic!()
        };
        assert_eq!(input["command"], "cat /private/file");
        assert!(input.get("method").is_none() && input.get("threadId").is_none());
        let response = encoded(
            &agent
                .advance(Input::Approval {
                    id: "71",
                    input: input.clone(),
                    allow: true,
                })
                .unwrap(),
        );
        assert_eq!(response[0], json!({"id":71,"result":{"decision":"accept"}}));
        let unknown = encoded(&message(
            &mut agent,
            json!({"id":"new","method":"account/relogin","params":{"threadId":"t","turnId":"turn"}}),
        ));
        assert_eq!(unknown[0]["error"]["code"], -32601);
    }
    #[test]
    fn file_and_permission_approvals_are_single_use_and_grant_only_turn_scope() {
        for method in [
            "item/fileChange/requestApproval",
            "item/permissions/requestApproval",
        ] {
            for allow in [false, true] {
                let mut agent = running();
                let permissions = json!({"fileSystem":{"write":["/tmp/project"]}});
                let actions = message(
                    &mut agent,
                    json!({"id":"approval","method":method,"params":{"threadId":"t","turnId":"turn","itemId":"tool","permissions":permissions}}),
                );
                let Action::Approval { input, .. } = &actions[0] else {
                    panic!("expected native approval")
                };
                let response = encoded(
                    &agent
                        .advance(Input::Approval {
                            id: r#""approval""#,
                            input: input.clone(),
                            allow,
                        })
                        .unwrap(),
                );
                let expected = if method == "item/fileChange/requestApproval" {
                    json!({"decision": if allow {"accept"} else {"decline"}})
                } else {
                    json!({"permissions": if allow {permissions} else {json!({})},"scope":"turn"})
                };
                assert_eq!(response, [json!({"id":"approval","result":expected})]);
                assert!(
                    agent
                        .advance(Input::Approval {
                            id: r#""approval""#,
                            input: input.clone(),
                            allow
                        })
                        .is_err()
                );
            }
        }
    }
    #[test]
    fn user_answers_map_indices_to_native_labels_and_skip_is_explicit() {
        let mut agent = running();
        let actions = message(
            &mut agent,
            json!({"id":"ask","method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"turn","itemId":"tool","questions":[{"id":"q","header":"Pick","question":"Choose","options":[{"label":"A","description":"first"}]}]}}),
        );
        let Action::Question {
            input, questions, ..
        } = &actions[0]
        else {
            panic!()
        };
        let response = encoded(
            &agent
                .advance(Input::QuestionAnswer {
                    id: "ask",
                    input: input.clone(),
                    questions: questions.clone(),
                    answers: Some(vec![continue_protocol::QuestionAnswer {
                        question_id: "q".into(),
                        option_indices: vec![0],
                        text: None,
                    }]),
                })
                .unwrap(),
        );
        assert_eq!(
            response[0]["result"]["answers"]["q"]["answers"],
            json!(["A"])
        );
        let response = encoded(
            &agent
                .advance(Input::QuestionAnswer {
                    id: "ask",
                    input: input.clone(),
                    questions: questions.clone(),
                    answers: None,
                })
                .unwrap(),
        );
        assert_eq!(response[0]["result"], json!({"answers":{}}));
    }
    #[test]
    fn stop_during_start_waits_for_the_native_turn_id() {
        let mut agent = opened();
        agent.advance(Input::Start { prompt: "hello" }).unwrap();
        assert!(agent.advance(Input::Interrupt).unwrap().is_empty());
        let writes = encoded(&message(
            &mut agent,
            json!({"id":"latte-4","result":{"turn":{"id":"turn"}}}),
        ));
        assert_eq!(writes[0]["method"], "turn/interrupt");
        let ack = message(&mut agent, json!({"id":"latte-5","result":{}}));
        assert!(matches!(ack.as_slice(), [Action::Interrupted]));
        assert!(!agent.can_reconfigure());
    }
    #[test]
    fn child_work_without_a_status_snapshot_fences_reconfiguration() {
        let mut agent = running();
        agent.item(&json!({"id":"spawn","type":"collabAgentToolCall","tool":"spawnAgent","receiverThreadIds":["child"],"agentsStates":{},"status":"completed"}),true).unwrap();
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(agent.has_background_work());
        assert!(!agent.can_reconfigure());
        // Children fence reconfiguration only; a later turn must still start
        // through the real message entry so their snapshots can be observed.
        assert!(agent.can_start_turn());
        agent.item(&json!({"id":"wait","type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["child"],"agentsStates":{"child":{"status":"completed"}},"status":"completed"}),true).unwrap();
        assert!(!agent.has_background_work());
        assert!(agent.can_reconfigure());
    }
    #[test]
    fn live_children_release_through_a_real_follow_up_turn_entry() {
        let mut agent = opened();
        // Turn 1 runs through the real start entry and leaves a child alive.
        agent
            .advance(Input::Start {
                prompt: "spawn a child",
            })
            .unwrap();
        message(
            &mut agent,
            json!({"id":"latte-4","result":{"turn":{"id":"turn"}}}),
        );
        message(
            &mut agent,
            json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"turn"}}}),
        );
        message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"spawn","type":"collabAgentToolCall","tool":"spawnAgent","receiverThreadIds":["child"],"agentsStates":{},"status":"completed"}}}),
        );
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(agent.has_background_work());
        assert!(!agent.can_reconfigure());
        // The next turn must be able to reuse the process: only inside a turn
        // can the adapter observe the child's terminal snapshot.
        assert!(agent.can_start_turn());
        agent
            .advance(Input::Start {
                prompt: "wait for the child",
            })
            .unwrap();
        message(
            &mut agent,
            json!({"id":"latte-5","result":{"turn":{"id":"next"}}}),
        );
        message(
            &mut agent,
            json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"next"}}}),
        );
        message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"next","item":{"id":"wait","type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["child"],"agentsStates":{"child":{"status":"completed"}},"status":"completed"}}}),
        );
        assert!(!agent.has_background_work());
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"next","status":"completed"}}}),
        );
        assert!(agent.can_reconfigure());
        assert!(agent.can_start_turn());
    }
    fn command_item(id: &str, status: &str, process: Value, exit: Value) -> Value {
        json!({"id":id,"type":"commandExecution","command":"python -m unittest discover","cwd":"/tmp","status":status,"processId":process,"exitCode":exit,"aggregatedOutput":"regression output"})
    }
    fn command_message(turn: &str, item: Value) -> Value {
        json!({"method":"item/completed","params":{"threadId":"t","turnId":turn,"item":item}})
    }
    #[test]
    fn backgrounded_commands_preserve_identity_without_success_and_survive_turns() {
        for legacy in [false, true] {
            let mut agent = running();
            let mut item = command_item("command", "backgrounded", json!("47462"), Value::Null);
            if legacy {
                item["processId"] = Value::Null;
                item["rawOutput"] = json!({"process_id":47462,"stdout":"partial output"});
            }
            let actions = message(&mut agent, command_message("turn", item));
            assert!(matches!(actions[0], Action::Event(EventKind::Tool { .. })));
            assert!(actions.iter().any(|a| matches!(
                a,
                Action::BackgroundTask(update)
                    if update.id == "command"
                        && update.status == Some(continue_protocol::SubagentStatus::Running)
                        && update.command.as_deref() == Some("python -m unittest discover")
            )));
            assert!(actions.iter().any(|a| matches!(a, Action::Event(EventKind::Notice {text}) if text.contains("47462") && text.contains("regression output") && text.contains("结果待确认"))));
            assert!(!actions.iter().any(|a| matches!(
                a,
                Action::Event(EventKind::ToolResult { .. }) | Action::Finished { .. }
            )));
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
            );
            assert!(agent.has_background_work());
            assert!(!agent.can_reconfigure());
            assert!(agent.can_start_turn());
            agent
                .advance(Input::Start {
                    prompt: "poll the process",
                })
                .unwrap();
            message(
                &mut agent,
                json!({"id":"latte-5","result":{"turn":{"id":"next"}}}),
            );
            assert!(
                message(
                    &mut agent,
                    command_message(
                        "next",
                        command_item("command", "completed", json!("47462"), json!(0))
                    )
                )
                .is_empty(),
                "a known background item cannot be reassigned to the current turn"
            );
            // A declined poll or unrelated process exit is not evidence of exit.
            message(
                &mut agent,
                command_message(
                    "next",
                    command_item("declined-poll", "declined", json!("47462"), Value::Null),
                ),
            );
            message(
                &mut agent,
                command_message(
                    "next",
                    command_item("failed-poll", "failed", json!("47462"), Value::Null),
                ),
            );
            message(
                &mut agent,
                command_message(
                    "next",
                    command_item("other", "completed", json!("other-process"), json!(0)),
                ),
            );
            assert!(agent.has_background_work());
            message(
                &mut agent,
                command_message(
                    "next",
                    command_item("poll", "backgrounded", json!("47462"), Value::Null),
                ),
            );
            let actions = message(
                &mut agent,
                command_message(
                    "next",
                    command_item("poll", "completed", json!("47462"), json!(1)),
                ),
            );
            assert!(actions.iter().any(|a| matches!(
                a,
                Action::BackgroundTask(update)
                    if update.id == "command"
                        && update.status == Some(continue_protocol::SubagentStatus::Failed)
            )));
            assert!(actions.iter().any(|a| matches!(
                a,
                Action::Event(EventKind::ToolResult { is_error: true, content, .. })
                    if content == "regression output"
            )));
            assert!(!agent.has_background_work());
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"next","status":"completed"}}}),
            );
            assert!(agent.can_reconfigure());
        }
    }
    #[test]
    fn commands_started_before_the_turn_ends_fence_idle_and_release_on_identity() {
        let mut agent = running();
        // A resumable command starts inside the turn and outlives it.
        agent
            .item(
                &json!({"id":"bg","type":"commandExecution","status":"inProgress","processId":"42"}),
                false,
            )
            .unwrap();
        let actions = message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Event(EventKind::Notice { text, .. }) if text.contains("转入后台")
        )));
        assert!(agent.has_background_work());
        assert!(!agent.can_reconfigure());
        // The native exit arrives while the session is idle, tied to the
        // original turn; the guarded idle channel must release it.
        let late = message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"bg","type":"commandExecution","status":"completed","exitCode":0,"processId":"42","aggregatedOutput":"done"}}}),
        );
        assert!(late.iter().any(|action| matches!(
            action,
            Action::Event(EventKind::ToolResult {
                is_error: false,
                ..
            })
        )));
        assert!(!agent.has_background_work());
        assert!(agent.can_reconfigure());
    }
    #[test]
    fn commands_finishing_within_the_turn_stay_unregistered() {
        let mut agent = running();
        agent
            .item(
                &json!({"id":"fg","type":"commandExecution","status":"inProgress","processId":"7"}),
                false,
            )
            .unwrap();
        agent
            .item(
                &json!({"id":"fg","type":"commandExecution","status":"completed","exitCode":0,"processId":"7"}),
                true,
            )
            .unwrap();
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(!agent.has_background_work());
        assert!(agent.can_reconfigure());
    }
    #[test]
    fn late_background_results_are_fenced_by_thread_turn_and_item_even_while_idle() {
        for exit in [0, 1] {
            let mut agent = running();
            message(
                &mut agent,
                command_message(
                    "turn",
                    command_item("command", "backgrounded", Value::Null, Value::Null),
                ),
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
            );
            let item = command_item("command", "completed", Value::Null, json!(exit));
            for (thread, turn, id) in [
                ("other", "turn", "command"),
                ("t", "stale", "command"),
                ("t", "turn", "other"),
            ] {
                let mut stale = command_message(turn, item.clone());
                stale["params"]["threadId"] = json!(thread);
                stale["params"]["item"]["id"] = json!(id);
                assert!(message(&mut agent, stale).is_empty());
                assert!(agent.has_background_work());
            }
            let actions = message(&mut agent, command_message("turn", item));
            let expected_status = if exit == 0 {
                continue_protocol::SubagentStatus::Completed
            } else {
                continue_protocol::SubagentStatus::Failed
            };
            assert!(actions.iter().any(|a| matches!(
                a,
                Action::BackgroundTask(update)
                    if update.id == "command" && update.status == Some(expected_status)
            )));
            assert!(actions.iter().any(|a| matches!(
                a,
                Action::Event(EventKind::ToolResult { is_error, .. }) if *is_error == (exit != 0)
            )));
            assert!(!agent.has_background_work());
            assert!(agent.can_reconfigure());
        }
    }
    #[test]
    fn background_tracking_is_bounded_and_does_not_relax_other_tool_statuses() {
        let mut agent = running();
        for index in 0..512 {
            agent
                .item(
                    &command_item(
                        &format!("command-{index}"),
                        "backgrounded",
                        Value::Null,
                        Value::Null,
                    ),
                    true,
                )
                .unwrap();
        }
        agent
            .item(
                &command_item("command-0", "backgrounded", Value::Null, Value::Null),
                true,
            )
            .unwrap();
        assert!(
            agent
                .item(
                    &command_item("overflow", "backgrounded", Value::Null, Value::Null),
                    true
                )
                .is_err()
        );
        assert!(
            agent
                .item(
                    &json!({"id":"file","type":"fileChange","status":"backgrounded"}),
                    true
                )
                .is_err()
        );
        assert!(
            agent
                .item(
                    &command_item("bad", "unknown", Value::Null, Value::Null),
                    true
                )
                .is_err()
        );
    }
    #[test]
    fn interrupted_codex_collab_tool_is_a_terminal_error_result_without_leaking_the_child() {
        let mut agent = running();
        agent.codex = true;
        // A completed activity snapshot releases the child from both maps.
        message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"activity-start","type":"subAgentActivity","agentThreadId":"child","kind":"started"}}}),
        );
        message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"activity-done","type":"subAgentActivity","agentThreadId":"child","kind":"completed"}}}),
        );
        assert!(!agent.has_background_work());
        // The interrupted collab snapshot must not resurrect what it released.
        let actions = message(
            &mut agent,
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"turn","item":{"id":"agent-tool","type":"collabAgentToolCall","tool":"spawnAgent","receiverThreadIds":["child"],"agentsStates":{"child":{"status":"interrupted"}},"status":"interrupted"}}}),
        );
        assert!(
            actions.iter().any(|action| matches!(
                action,
                Action::Event(EventKind::ToolResult { id, is_error: true, .. }) if id == "agent-tool"
            )),
            "interrupted collab tool must settle as an error result"
        );
        assert!(
            !agent.has_background_work(),
            "interrupted child must not stay busy"
        );
    }
    #[test]
    fn steer_is_turn_bound_and_only_completion_retires_the_input() {
        let mut agent = running();
        let writes = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "补充信息",
                })
                .unwrap(),
        );
        assert_eq!(writes[0]["method"], "turn/steer");
        assert_eq!(
            writes[0]["params"],
            json!({"threadId":"t","expectedTurnId":"turn","input":[{"type":"text","text":"补充信息"}]})
        );
        assert!(
            message(
                &mut agent,
                json!({"id":writes[0]["id"],"result":{"turnId":"turn"}})
            )
            .is_empty()
        );
        let done = message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(
            matches!(&done[..],[Action::InputsConsumed(ids),Action::TitleRequested,Action::MetadataWrite(_),Action::Finished{failed:false,..}] if ids==&["q"])
        );
    }
    #[test]
    fn steer_rejection_preserves_the_turn_and_late_ack_needs_matching_completion() {
        let mut agent = running();
        let write = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "extra",
                })
                .unwrap(),
        )
        .remove(0);
        let rejection = message(
            &mut agent,
            json!({"id":write["id"],"error":{"code":-32601,"message":"unsupported steer"}}),
        );
        assert!(matches!(&rejection[..],[Action::InputRejected{request_id,..}] if request_id=="q"));
        assert!(agent.phase == Phase::Running);
        let write = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q2",
                    prompt: "extra",
                })
                .unwrap(),
        )
        .remove(0);
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"completed"}}}),
        );
        assert!(
            matches!(&message(&mut agent,json!({"id":write["id"],"result":{"turnId":"turn"}}))[..],[Action::InputsConsumed(ids)] if ids==&["q2"])
        );
        let mut agent = running();
        let write = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "extra",
                })
                .unwrap(),
        )
        .remove(0);
        assert!(
            agent
                .advance(Input::Message(
                    &json!({"id":write["id"],"result":{"turnId":"wrong"}}).to_string()
                ))
                .is_err()
        );
    }
    #[test]
    fn interrupted_steers_are_not_reported_as_processed_and_startup_is_explicit() {
        let mut agent = running();
        let write = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "extra",
                })
                .unwrap(),
        )
        .remove(0);
        message(
            &mut agent,
            json!({"id":write["id"],"result":{"turnId":"turn"}}),
        );
        let done = message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"turn","status":"interrupted"}}}),
        );
        assert!(!done.iter().any(|a| matches!(a, Action::InputsConsumed(_))));
        let mut agent = opened();
        assert!(
            agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "extra"
                })
                .is_err()
        );
    }
    #[test]
    fn malformed_frames_fail_and_unsupported_actions_never_become_prompts() {
        let mut agent = opened();
        assert!(
            agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "text"
                })
                .is_err()
        );
        assert!(agent.advance(Input::Message("not json")).is_err());
        let mut agent = opened();
        assert!(
            agent
                .advance(Input::Start {
                    prompt: "/compact extra"
                })
                .is_err()
        );
        let probe = encoded(&agent.advance(Input::Start { prompt: "/unknown" }).unwrap());
        assert_eq!(probe.len(), 1);
        assert_eq!(probe[0]["method"], "skills/list");
        let rejected = message(
            &mut agent,
            json!({"id":probe[0]["id"],"result":{"data":[{"cwd":"/tmp","skills":[],"errors":[]}]}}),
        );
        assert!(matches!(
            &rejected[..],
            [Action::Finished { failed: true, message: Some(text) }]
                if text.contains("不支持命令 /unknown")
        ));
        assert!(agent.can_start_turn());
        let mut agent = AppServer::default();
        agent.command("traex", "/tmp", None, &config()).unwrap();
        agent.advance(Input::Open).unwrap();
        assert!(
            agent
                .advance(Input::Message(
                    r#"{"id":"latte-1","error":{"message":"auth failed"}}"#
                ))
                .is_err()
        );
    }
    #[test]
    fn discover_commands_and_skill_execution_cover_codex_and_traex() {
        for (codex, binary) in [(true, "codex"), (false, "traex")] {
            let mut discover = AppServer {
                codex,
                ..Default::default()
            };
            discover.command(binary, "/tmp", None, &config()).unwrap();
            let init = encoded(&discover.advance(Input::DiscoverCommands).unwrap());
            assert_eq!(init[0]["method"], "initialize");
            let list = encoded(&message(&mut discover, json!({"id":"latte-1","result":{}})));
            assert_eq!(list[0]["method"], "initialized");
            assert_eq!(list[1]["method"], "skills/list");
            assert_eq!(list[1]["params"]["cwds"], json!(["/tmp"]));
            let commands = message(
                &mut discover,
                json!({"id":list[1]["id"],"result":{"data":[{"cwd":"/tmp","skills":[
                    {"name":"fix-ci","description":"Full body","shortDescription":"诊断流水线","interface":{"displayName":"修复 CI"},"path":"/skills/fix-ci/SKILL.md","enabled":true},
                    {"name":"disabled","description":"Hidden","path":"/skills/disabled/SKILL.md","enabled":false}
                ]}]}}),
            );
            let [Action::Commands(catalog)] = &commands[..] else {
                panic!("expected commands action");
            };
            assert_eq!(catalog.len(), 3);
            assert_eq!(catalog[0].name, "compact");
            assert_eq!(catalog[0].kind, Some(AgentCommandKind::Command));
            assert_eq!(catalog[1].name, "review");
            assert_eq!(catalog[1].kind, Some(AgentCommandKind::Command));
            assert_eq!(catalog[2].name, "fix-ci");
            assert_eq!(catalog[2].display_name.as_deref(), Some("修复 CI"));
            assert_eq!(catalog[2].description, "诊断流水线");
            assert_eq!(catalog[2].kind, Some(AgentCommandKind::Skill));

            let mut agent = opened();
            agent.codex = codex;
            // /compact runs native thread/compact/start and emits compaction notice once.
            let compact = encoded(&agent.advance(Input::Start { prompt: "/compact" }).unwrap());
            assert_eq!(compact[0]["method"], "thread/compact/start");
            assert_eq!(compact[0]["params"]["threadId"], "t");
            message(&mut agent, json!({"id":compact[0]["id"],"result":{}}));
            message(
                &mut agent,
                json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"c1"}}}),
            );
            let compacted = message(
                &mut agent,
                json!({"method":"item/completed","params":{"threadId":"t","turnId":"c1","item":{"id":"ci","type":"contextCompaction"}}}),
            );
            assert!(compacted.iter().any(|a| matches!(
                a,
                Action::Event(EventKind::Notice { text }) if text == "已压缩会话上下文。"
            )));
            assert!(
                message(
                    &mut agent,
                    json!({"method":"thread/compacted","params":{"threadId":"t","turnId":"c1"}})
                )
                .is_empty()
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"c1","status":"completed"}}}),
            );

            // /review supports uncommittedChanges and custom instructions.
            let review = encoded(&agent.advance(Input::Start { prompt: "/review" }).unwrap());
            assert_eq!(review[0]["method"], "review/start");
            assert_eq!(
                review[0]["params"]["target"],
                json!({"type":"uncommittedChanges"})
            );
            message(
                &mut agent,
                json!({"id":review[0]["id"],"result":{"turn":{"id":"r1"}}}),
            );
            let exited = message(
                &mut agent,
                json!({"method":"item/completed","params":{"threadId":"t","turnId":"r1","item":{"id":"rev","type":"exitedReviewMode","review":"LGTM"}}}),
            );
            assert!(
                exited.iter().any(
                    |a| matches!(a, Action::Event(EventKind::Text { text }) if text == "LGTM")
                )
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"r1","status":"completed"}}}),
            );

            let custom_review = encoded(
                &agent
                    .advance(Input::Start {
                        prompt: "/review 检查 @src/lib.rs",
                    })
                    .unwrap(),
            );
            assert_eq!(custom_review[0]["method"], "review/start");
            assert_eq!(
                custom_review[0]["params"]["target"],
                json!({"type":"custom","instructions":"检查 @src/lib.rs"})
            );
            message(
                &mut agent,
                json!({"id":custom_review[0]["id"],"result":{"turn":{"id":"r2"}}}),
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"r2","status":"completed"}}}),
            );

            // /fix-ci lazily loads skills/list, attaches native skill input, and caches for steer/next turn.
            let lookup = encoded(
                &agent
                    .advance(Input::Start {
                        prompt: "/fix-ci 检查 @src/lib.rs",
                    })
                    .unwrap(),
            );
            assert_eq!(lookup[0]["method"], "skills/list");
            let start_skill = encoded(&message(
                &mut agent,
                json!({"id":lookup[0]["id"],"result":{"data":[{"cwd":"/tmp","skills":[
                    {"name":"fix-ci","description":"诊断流水线","path":"/skills/fix-ci/SKILL.md","enabled":true}
                ]}]}}),
            ));
            assert_eq!(start_skill[0]["method"], "turn/start");
            assert_eq!(
                start_skill[0]["params"]["input"],
                json!([
                    {"type":"skill","name":"fix-ci","path":"/skills/fix-ci/SKILL.md"},
                    {"type":"text","text":"$fix-ci 检查 @src/lib.rs"}
                ])
            );
            message(
                &mut agent,
                json!({"id":start_skill[0]["id"],"result":{"turn":{"id":"s1"}}}),
            );
            let loaded = message(
                &mut agent,
                json!({"method":"item/completed","params":{"threadId":"t","turnId":"s1","item":{"id":"u1","type":"userMessage","content":start_skill[0]["params"]["input"]}}}),
            );
            assert!(loaded.iter().any(|a| matches!(
                a,
                Action::Event(EventKind::Notice { text }) if text == "已加载 Skill：fix-ci"
            )));
            // Steer with cached skill uses native skill item as well.
            let steer_skill = encoded(
                &agent
                    .advance(Input::Queue {
                        request_id: "q1",
                        prompt: "/fix-ci 补充断言",
                    })
                    .unwrap(),
            );
            assert_eq!(steer_skill[0]["method"], "turn/steer");
            assert_eq!(steer_skill[0]["params"]["input"][0]["type"], "skill");
            message(
                &mut agent,
                json!({"id":steer_skill[0]["id"],"result":{"turnId":"s1"}}),
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"s1","status":"completed"}}}),
            );

            // Leading filesystem paths are treated as plain text prompts, not slash commands.
            let path_prompt = encoded(
                &agent
                    .advance(Input::Start {
                        prompt: "/tmp/example.rs 请解释这个文件",
                    })
                    .unwrap(),
            );
            assert_eq!(path_prompt[0]["method"], "turn/start");
            assert_eq!(path_prompt[0]["params"]["input"][0]["type"], "text");
            message(
                &mut agent,
                json!({"id":path_prompt[0]["id"],"result":{"turn":{"id":"p1"}}}),
            );
            message(
                &mut agent,
                json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"p1","status":"completed"}}}),
            );

            // skills/changed invalidates the skill cache so the next /skill re-queries skills/list.
            message(&mut agent, json!({"method":"skills/changed","params":{}}));
            let relookup = encoded(&agent.advance(Input::Start { prompt: "/fix-ci" }).unwrap());
            assert_eq!(relookup[0]["method"], "skills/list");

            // Side chats reject control commands (/compact, /review) while permitting skills.
            let mut side = opened();
            side.codex = codex;
            side.side_parent = Some("parent".into());
            for blocked in ["/compact", "/review", "/review main"] {
                let actions = side.advance(Input::Start { prompt: blocked }).expect(
                    "side chat control slash command settles cleanly without tearing down process",
                );
                assert!(matches!(
                    actions.as_slice(),
                    [Action::Finished { failed: true, message: Some(msg) }]
                        if msg.contains("侧边聊天不支持原生控制命令")
                ));
            }
            let lookup = encoded(
                &side
                    .advance(Input::Start {
                        prompt: "/fix-ci 评审侧聊",
                    })
                    .unwrap(),
            );
            assert_eq!(lookup[0]["method"], "skills/list");
            let id = lookup[0]["id"].clone();
            let started = encoded(&message(
                &mut side,
                json!({"id": id, "result": {"data": [{"cwd": "/repo", "skills": [{"name": "fix-ci", "description": "Fix CI", "enabled": true, "path": "/skills/fix-ci/SKILL.md"}]}]}}),
            ));
            assert_eq!(started[0]["method"], "turn/start");
            assert_eq!(
                started[0]["params"]["input"][0],
                json!({"type": "skill", "name": "fix-ci", "path": "/skills/fix-ci/SKILL.md"})
            );
            assert!(
                started[0]["params"]["input"][1]["text"]
                    .as_str()
                    .unwrap()
                    .contains("评审侧聊")
            );
        }
    }
    #[test]
    fn codex_child_activity_keeps_idle_and_undo_fenced_until_identity_bound_completion() {
        let mut agent = running();
        agent.codex = true;
        let thread = agent.thread.clone().unwrap();
        let turn = agent.turn.clone().unwrap();
        let activity = |turn: &str, kind: &str| {
            json!({"method":"item/completed","params":{
                "threadId":thread,"turnId":turn,"item":{"id":"activity","type":"subAgentActivity","agentThreadId":"child","kind":kind}
            }})
        };
        message(&mut agent, activity(&turn, "started"));
        assert!(agent.has_background_work());
        message(
            &mut agent,
            json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"completed"}}}),
        );
        assert!(agent.can_start_turn());
        assert!(!agent.can_reconfigure());
        message(&mut agent, activity("stale-turn", "completed"));
        assert!(agent.has_background_work());
        message(&mut agent, activity(&turn, "completed"));
        assert!(!agent.has_background_work());
        assert!(agent.can_reconfigure());
    }
    #[test]
    fn steer_never_requires_process_reset_on_interrupt() {
        let mut agent = running();
        assert!(!agent.interrupt_requires_process_reset());
        let write = encoded(
            &agent
                .advance(Input::Queue {
                    request_id: "q",
                    prompt: "supplement",
                })
                .unwrap(),
        )
        .remove(0);
        assert!(!agent.interrupt_requires_process_reset());
        assert!(agent.awaits_forwarded_reply("q"));
        assert!(!agent.awaits_forwarded_reply("other"));
        message(
            &mut agent,
            json!({"id":write["id"],"result":{"turnId":"turn"}}),
        );
        assert!(!agent.interrupt_requires_process_reset());
        assert!(!agent.awaits_forwarded_reply("q"));
    }
    #[test]
    fn traex_side_chat_uses_isolated_title_generation_instead_of_fork_rollout_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let config = LaunchConfig {
            environment: continue_protocol::AgentEnvironment::default(),
            provider: None,
            settings_dir: dir.path().to_path_buf(),
            model: None,
            traex_model: None,
            effort: None,
            permission_mode: None,
        };
        let mut side = AppServer::default();
        side.set_side_parent("parent-thread".into()).unwrap();
        let _ = side
            .command("traex", dir.path().to_str().unwrap(), None, &config)
            .unwrap();
        let init = encoded(
            &side
                .advance(Input::Start {
                    prompt: "> 主会话旧消息\n\n核对侧聊分支配置",
                })
                .unwrap(),
        );
        let cfg_req = encoded(&message(
            &mut side,
            json!({"id": init[0]["id"], "result": {"userAgent": "traex"}}),
        ));
        let fork_req = encoded(&message(
            &mut side,
            json!({
                "id": cfg_req[1]["id"],
                "result": {
                    "config": {
                        "model_provider": "traex-cli",
                        "model": "seed-test",
                        "developer_instructions": null
                    }
                }
            }),
        ));
        let turn_req = encoded(&message(
            &mut side,
            json!({
                "id": fork_req[0]["id"],
                "result": {
                    "thread": {
                        "id": "side-thread-1",
                        "forkedFromId": "parent-thread",
                        "name": "Parent Thread Title"
                    },
                    "sandbox": {"type": "readOnly"},
                    "approvalPolicy": "never"
                }
            }),
        ));
        message(
            &mut side,
            json!({"id": turn_req[0]["id"], "result": {"turn": {"id": "t1", "status": "inProgress"}}}),
        );
        message(
            &mut side,
            json!({
                "method": "item/completed",
                "params": {
                    "threadId": "side-thread-1",
                    "turnId": "t1",
                    "item": {"id": "m1", "type": "agentMessage", "text": "配置一致"}
                }
            }),
        );
        let done = message(
            &mut side,
            json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "side-thread-1",
                    "turn": {"id": "t1", "status": "completed"}
                }
            }),
        );
        assert!(
            !done
                .iter()
                .any(|action| matches!(action, Action::MetadataWrite(_))),
            "Traex side chat must not call thread/name/generate over the parent rollout"
        );
        let generated = done.iter().find_map(|action| match action {
            Action::GenerateTitle {
                native_session_id,
                description,
                ..
            } => Some((native_session_id.as_str(), description.as_str())),
            _ => None,
        });
        assert_eq!(
            generated,
            Some((
                "side-thread-1",
                "核对侧聊分支配置\n\nAssistant reply:\n配置一致"
            ))
        );
    }

    #[test]
    fn managed_traex_provider_forces_standard_backend_variant() {
        let provider = crate::providers::ResolvedProvider {
            metadata: serde_json::from_value(json!({
                "id": "p", "name": "Fixture", "protocol": "openai_chat",
                "base_url": "http://127.0.0.1/v1", "model": "custom-model",
                "auth": "none", "has_credential": false
            }))
            .unwrap(),
            credential: String::new(),
        };
        for (codex, managed, native_variant, expected) in [
            (false, true, None, Some("standard")),
            (false, true, Some("max"), Some("standard")),
            (false, false, None, None),
            (false, false, Some("max"), Some("max")),
            (true, true, None, None),
        ] {
            let mut config = config();
            config.provider = managed.then(|| provider.clone());
            config.traex_model = native_variant.map(|variant| ModelSelection {
                model: "native-model".into(),
                backend_variant: variant.into(),
            });
            let agent = AppServer {
                codex,
                config: Some(config),
                thread: Some("thread-1".into()),
                ..Default::default()
            };
            let params = agent.turn_params(json!([])).unwrap();
            assert_eq!(params["modelBackendVariant"].as_str(), expected);
        }

        let mut config = config();
        config.provider = Some(provider);
        let mut agent = AppServer {
            config: Some(config),
            model_provider: Some("continue-fixture".into()),
            ..Default::default()
        };
        let frames = encoded(&agent.open_thread().unwrap());
        assert_eq!(
            frames[0]["params"]["config"]["model_backend_variant"],
            json!("standard")
        );
    }
}
