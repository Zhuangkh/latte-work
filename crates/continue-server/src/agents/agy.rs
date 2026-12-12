//! Antigravity's ACP stdio transport. The runtime owns process lifetime and durable state.
mod metadata;
mod operation;
#[cfg(test)]
mod tests;
pub(crate) use metadata::commands;
pub(super) use metadata::{discover, models, permission_modes};

use super::adapter::{Action, AgentAdapter, AgentCommand, Input};
use crate::providers::LaunchConfig;
use anyhow::{Context, Result, bail, ensure};
use continue_protocol::{AgentCommandKind, AgentSlashCommand, EventKind, ExecutionPhase};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const FRAME_LIMIT: usize = 4 * 1024 * 1024;

fn frame(value: Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&value)?;
    ensure!(bytes.len() < FRAME_LIMIT, "Antigravity ACP 消息超出限制");
    bytes.push(b'\n');
    Ok(bytes)
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
}

fn initialize() -> Value {
    json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"Continue","version":env!("CARGO_PKG_VERSION")}})
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .with_context(|| format!("Antigravity ACP 缺少 {key}"))
}

fn verify_init(result: &Value) -> Result<()> {
    ensure!(
        result["protocolVersion"] == 1,
        "Antigravity CLI 不支持 ACP v1，请升级 agy"
    );
    Ok(())
}

fn response(message: &Value) -> Result<&Value> {
    if let Some(error) = message.get("error") {
        let message = error["message"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if error["code"] == -32000
            || [
                "auth",
                "log in",
                "login",
                "logged in",
                "sign in",
                "signed in",
                "credential",
            ]
            .iter()
            .any(|s| message.contains(s))
        {
            bail!("Antigravity 需要认证，请在执行主机运行 agy acp --login 后重试");
        }
        // ACP error data may contain credentials or private prompt content.
        bail!(
            "Antigravity ACP 请求失败（{}）",
            error["code"].as_i64().unwrap_or_default()
        );
    }
    message
        .get("result")
        .context("Antigravity ACP 缺少响应结果")
}

fn option<'a>(result: &'a Value, key: &str) -> Option<&'a Value> {
    result["configOptions"]
        .as_array()?
        .iter()
        .find(|v| v["id"] == key && v["type"] == "select")
}

fn choices<'a>(result: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    option(result, key)
        .and_then(|v| v["options"].as_array())
        .into_iter()
        .flatten()
}

fn set_option(session: &str, result: &Value, key: &str, value: &str) -> Result<Value> {
    ensure!(
        choices(result, key).any(|v| v["value"] == value),
        "Antigravity 当前会话不支持所选 {key}"
    );
    Ok(json!({"sessionId":session,"configId":key,"value":value}))
}

fn slash_commands(update: &Value) -> Result<Vec<AgentSlashCommand>> {
    let entries = update["availableCommands"]
        .as_array()
        .context("Antigravity ACP 命令目录无效")?;
    ensure!(entries.len() <= 1000, "Antigravity 命令过多");
    entries
        .iter()
        .map(|v| {
            Ok(AgentSlashCommand {
                name: field(v, "name")?.to_owned(),
                display_name: None,
                description: v["description"].as_str().unwrap_or_default().into(),
                argument_hint: v["input"]["hint"].as_str().unwrap_or_default().into(),
                kind: Some(AgentCommandKind::Command),
                ui_action: None,
            })
        })
        .collect()
}

fn permission_reply(id: &Value, selected: Option<&str>) -> Result<Action> {
    let outcome = selected.map_or_else(
        || json!({"outcome":"cancelled"}),
        |id| json!({"outcome":"selected","optionId":id}),
    );
    Ok(Action::Write(frame(
        json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}}),
    )?))
}

#[derive(Default)]
struct ToolState {
    operation: operation::Operation,
    announced: bool,
    permission_closed: bool,
    output: Vec<u8>,
    finished: bool,
}

fn tool_input(tool: &Value) -> Value {
    tool.get("rawInput")
        .or_else(|| tool.get("locations"))
        .or_else(|| tool.get("content"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn terminal(tool: &Value) -> bool {
    matches!(tool["status"].as_str(), Some("completed" | "failed"))
}

struct Permission {
    tool_id: String,
    wire_id: Value,
    allow: String,
    reject: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Initialize,
    Attach,
    Model,
    Effort,
    Mode,
    Prompt,
}

#[derive(Default)]
pub(super) struct Agy {
    cwd: String,
    resume: Option<String>,
    session: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    config: Value,
    modes: Value,
    next_id: u64,
    pending: Option<(u64, Request)>,
    ready: bool,
    can_close: bool,
    prompt: Option<String>,
    cancelling: bool,
    permissions: HashMap<String, Permission>,
    seen_permissions: HashSet<(String, String)>,
    tools: HashMap<String, ToolState>,
    // One adapter per native session. ACP tool IDs identify operations across its prompts.
    retired_tools: HashSet<[u8; 32]>,
    tool_output_bytes: usize,
}

impl Agy {
    fn request(&mut self, kind: Request, method: &str, params: Value) -> Result<Action> {
        ensure!(self.pending.is_none(), "Antigravity ACP 请求尚未完成");
        self.next_id += 1;
        self.pending = Some((self.next_id, kind));
        Ok(Action::Write(frame(rpc(self.next_id, method, params))?))
    }

    fn begin(&mut self) -> Result<Vec<Action>> {
        if self.next_id == 0 {
            return Ok(vec![self.request(
                Request::Initialize,
                "initialize",
                initialize(),
            )?]);
        }
        Ok(vec![])
    }

    fn send_prompt(&mut self, text: &str) -> Result<Vec<Action>> {
        let sid = self.session.clone().context("Antigravity 会话尚未建立")?;
        let write = self.request(
            Request::Prompt,
            "session/prompt",
            json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]}),
        )?;
        // Empty native sessions disappear on close. Bind an ID only for an admitted prompt.
        Ok(vec![Action::NativeSession(sid), write])
    }

    fn configure(&mut self) -> Result<Vec<Action>> {
        let sid = self
            .session
            .as_deref()
            .context("Antigravity 会话尚未建立")?;
        if let Some(model) = self.model.as_deref() {
            let params = set_option(sid, &self.config, "model", model)?;
            return Ok(vec![self.request(
                Request::Model,
                "session/set_config_option",
                params,
            )?]);
        }
        if let Some(level) = self.effort.as_deref() {
            let params = set_option(sid, &self.config, "thought_level", level)?;
            return Ok(vec![self.request(
                Request::Effort,
                "session/set_config_option",
                params,
            )?]);
        }
        if let Some(mode) = self.mode.take() {
            ensure!(
                self.modes["availableModes"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|v| v["id"] == mode)),
                "Antigravity 当前会话不支持所选权限模式"
            );
            return Ok(vec![self.request(
                Request::Mode,
                "session/set_mode",
                json!({"sessionId":sid,"modeId":mode}),
            )?]);
        }
        self.ready = true;
        let mut actions = vec![Action::Ready];
        if let Some(text) = self.prompt.take() {
            actions.extend(self.send_prompt(&text)?);
        }
        Ok(actions)
    }

    fn message(&mut self, line: &str) -> Result<Vec<Action>> {
        let msg: Value = serde_json::from_str(line).context("Antigravity ACP 消息无效")?;
        ensure!(msg["jsonrpc"] == "2.0", "Antigravity ACP 版本无效");
        if let Some(method) = msg["method"].as_str() {
            if let Some(id) = msg.get("id") {
                ensure!(
                    id.is_string() || id.is_number(),
                    "Antigravity ACP 请求 ID 无效"
                );
                return if method == "session/request_permission" {
                    self.permission(id, &msg["params"])
                } else {
                    Ok(vec![Action::Write(frame(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}}),
                    )?)])
                };
            }
            if method == "session/update" && self.belongs(&msg["params"]) {
                return self.update(&msg["params"]["update"]);
            }
            return Ok(vec![]);
        }
        let Some((id, kind)) = self.pending else {
            return Ok(vec![]);
        };
        if msg["id"].as_u64() != Some(id) {
            return Ok(vec![]);
        }
        self.pending = None;
        if kind == Request::Prompt {
            let mut actions = self.withdraw_permissions(None)?;
            self.seen_permissions.clear();
            self.retired_tools.extend(
                self.tools
                    .drain()
                    .map(|(id, _)| <[u8; 32]>::from(Sha256::digest(id.as_bytes()))),
            );
            self.tool_output_bytes = 0;
            let result = response(&msg);
            let cancelled = std::mem::take(&mut self.cancelling);
            let reason = result.as_ref().ok().and_then(|r| r["stopReason"].as_str());
            if reason == Some("cancelled") {
                actions.extend([
                    Action::Interrupted,
                    Action::Finished {
                        failed: true,
                        message: Some("Antigravity 已取消本轮".into()),
                    },
                ]);
                return Ok(actions);
            }
            let success = reason == Some("end_turn");
            let message = if success {
                None
            } else {
                Some(
                    result
                        .err()
                        .map_or_else(|| "Antigravity 未正常结束本轮".into(), |e| e.to_string()),
                )
            };
            if cancelled {
                actions.push(Action::InterruptUnconfirmed(
                    message
                        .clone()
                        .unwrap_or_else(|| "Antigravity 已完成本轮，取消请求未生效".into()),
                ));
            }
            actions.push(Action::Finished {
                failed: !success,
                message,
            });
            return Ok(actions);
        }
        let result = response(&msg)?;
        match kind {
            Request::Initialize => {
                verify_init(result)?;
                self.can_close =
                    result["agentCapabilities"]["sessionCapabilities"]["close"].is_object();
                let mut params = json!({"cwd":self.cwd,"mcpServers":[]});
                let method = if let Some(sid) = &self.resume {
                    params["sessionId"] = json!(sid);
                    let caps = &result["agentCapabilities"];
                    if caps["sessionCapabilities"]["resume"].is_object() {
                        "session/resume"
                    } else if caps["loadSession"] == true {
                        "session/load"
                    } else {
                        bail!("此版本 Antigravity 不支持续聊，请升级 agy");
                    }
                } else {
                    "session/new"
                };
                Ok(vec![self.request(Request::Attach, method, params)?])
            }
            Request::Attach => {
                ensure!(result.is_object(), "Antigravity 会话响应必须为对象");
                let sid = match (&self.resume, result.get("sessionId")) {
                    (Some(id), None) => id.clone(),
                    (Some(id), Some(actual)) if actual == id.as_str() => id.clone(),
                    (Some(_), _) => bail!("Antigravity 返回了不同的原生会话"),
                    (None, _) => field(result, "sessionId")?.to_owned(),
                };
                self.session = Some(sid);
                self.config = result.clone();
                self.modes = result["modes"].clone();
                self.configure()
            }
            Request::Model | Request::Effort => {
                let (key, selected) = if kind == Request::Model {
                    ("model", self.model.take())
                } else {
                    ("thought_level", self.effort.take())
                };
                ensure!(
                    option(result, key)
                        .and_then(|v| v["currentValue"].as_str())
                        .is_some_and(|v| Some(v) == selected.as_deref()),
                    "Antigravity 未确认所选 {key}"
                );
                self.config = result.clone();
                self.configure()
            }
            Request::Mode => self.configure(),
            Request::Prompt => unreachable!(),
        }
    }

    fn running(&self) -> bool {
        self.pending
            .is_some_and(|(_, kind)| kind == Request::Prompt)
    }
    fn belongs(&self, params: &Value) -> bool {
        self.session
            .as_deref()
            .is_some_and(|id| params["sessionId"] == id)
    }

    fn update(&mut self, u: &Value) -> Result<Vec<Action>> {
        // session/load can stream old tools and text. Only an outstanding prompt owns output.
        if !self.running() || self.cancelling {
            return Ok(vec![]);
        }
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if u["content"]["type"] == "text" => {
                let text = u["content"]["text"]
                    .as_str()
                    .context("Antigravity ACP 文本块无效")?;
                Ok(vec![Action::Event(EventKind::Text { text: text.into() })])
            }
            Some("agent_thought_chunk") => Ok(vec![Action::Event(EventKind::Progress {
                phase: ExecutionPhase::Thinking,
            })]),
            Some("tool_call" | "tool_call_update") => self.tool_update(u),
            _ => Ok(vec![]),
        }
    }

    fn retired(&self, id: &str) -> bool {
        self.retired_tools
            .contains(&<[u8; 32]>::from(Sha256::digest(id.as_bytes())))
    }

    fn tool(&mut self, id: &str) -> Result<&mut ToolState> {
        let count = self.tools.len();
        ensure!(
            self.tools.contains_key(id)
                || (count < 2048 && count + self.retired_tools.len() < 65536),
            "Antigravity 工具调用记录已满，请重新连接会话"
        );
        Ok(self.tools.entry(id.to_owned()).or_default())
    }

    fn tool_update(&mut self, update: &Value) -> Result<Vec<Action>> {
        let id = field(update, "toolCallId")?;
        if self.retired(id) {
            return Ok(vec![]);
        }
        let mut actions = Vec::new();
        let buffered = self.tool_output_bytes;
        let tool = self.tool(id)?;
        if tool.finished {
            return Ok(actions);
        }
        if !tool.announced {
            tool.announced = true;
            actions.push(Action::Event(EventKind::Tool {
                id: id.into(),
                name: update["title"]
                    .as_str()
                    .or(update["kind"].as_str())
                    .or(tool.operation.title())
                    .unwrap_or("Tool")
                    .into(),
                input: tool_input(update),
            }));
        }
        let previous = tool.operation.clone();
        tool.operation.merge(update);
        let changed = previous != tool.operation;
        let old_size = tool.output.len();
        let output = update
            .get("rawOutput")
            .filter(|v| !v.is_null())
            .or_else(|| update.get("content"));
        if terminal(update) {
            let previous = std::mem::take(&mut tool.output);
            let content = match output {
                Some(value) => value.clone(),
                None if previous.is_empty() => Value::Null,
                None => serde_json::from_slice(&previous)?,
            };
            tool.finished = true;
            actions.push(Action::Event(EventKind::ToolResult {
                id: id.into(),
                content,
                is_error: update["status"] == "failed",
            }));
            self.tool_output_bytes -= old_size;
        } else if let Some(output) = output {
            // ACP content replaces earlier content. A later status-only frame can finish the call.
            let encoded = serde_json::to_vec(output)?;
            let total = buffered - old_size + encoded.len();
            ensure!(
                total <= 2 * FRAME_LIMIT,
                "Antigravity 待完成工具输出超出限制"
            );
            tool.output = encoded;
            self.tool_output_bytes = total;
        }
        if terminal(update) || changed {
            actions.extend(self.withdraw_permissions(Some(id))?);
        }
        Ok(actions)
    }

    fn withdraw_permissions(&mut self, tool_id: Option<&str>) -> Result<Vec<Action>> {
        let ids: Vec<_> = self
            .permissions
            .iter()
            .filter(|(_, p)| tool_id.is_none_or(|id| id == p.tool_id))
            .map(|(id, _)| id.clone())
            .collect();
        let mut actions = Vec::new();
        for key in ids {
            let p = self
                .permissions
                .remove(&key)
                .expect("collected pending request");
            actions.push(Action::WithdrawApproval(key));
            actions.push(permission_reply(&p.wire_id, None)?);
        }
        Ok(actions)
    }

    fn permission(&mut self, id: &Value, params: &Value) -> Result<Vec<Action>> {
        let key = serde_json::to_string(id)?;
        if !self.belongs(params) || !self.running() || self.cancelling || key.len() > 1024 {
            return Ok(vec![permission_reply(id, None)?]);
        }
        let mut actions = Vec::new();
        // A second request using an outstanding wire ID makes both decisions ambiguous.
        let conflict = self.permissions.remove(&key).is_some();
        if conflict {
            actions.push(Action::WithdrawApproval(key.clone()));
        }
        let tool = &params["toolCall"];
        let Some(tool_id) = field(tool, "toolCallId")
            .ok()
            .filter(|id| !self.retired(id))
        else {
            actions.push(permission_reply(id, None)?);
            return Ok(actions);
        };
        let state = self.tool(tool_id)?;
        state.permission_closed |= terminal(tool);
        if state.permission_closed || state.finished {
            actions.extend(self.withdraw_permissions(Some(tool_id))?);
            actions.push(permission_reply(id, None)?);
            return Ok(actions);
        }
        let identity = (tool_id.to_owned(), key.clone());
        ensure!(
            self.seen_permissions.len() < 2048 || self.seen_permissions.contains(&identity),
            "Antigravity 本轮审批请求过多"
        );
        let replay = !self.seen_permissions.insert(identity) || conflict;
        let state = self.tool(tool_id)?;
        let previous = state.operation.clone();
        state.operation.merge(tool);
        let changed = previous != state.operation;
        if replay && changed {
            // A conflicting replay cannot establish which arguments a later sparse frame means.
            state.operation = Default::default();
        }
        let title = state.operation.title().map(str::to_owned);
        let input = state.operation.approval_input();
        if changed {
            actions.extend(self.withdraw_permissions(Some(tool_id))?);
        }
        if replay {
            actions.push(permission_reply(id, None)?);
            return Ok(actions);
        }
        let options = params["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut ids = HashSet::new();
        let unique = options
            .iter()
            .all(|v| field(v, "optionId").is_ok_and(|id| ids.insert(id)));
        let once = |kind| {
            options
                .iter()
                .find(|v| v["kind"] == kind)
                .and_then(|v| v["optionId"].as_str())
                .map(str::to_owned)
        };
        let (Some(allow), Some(title), Some(input)) =
            (once("allow_once").filter(|_| unique), title, input)
        else {
            actions.push(permission_reply(id, None)?);
            return Ok(actions);
        };
        ensure!(self.permissions.len() < 32, "Antigravity 待审批请求过多");
        self.permissions.insert(
            key.clone(),
            Permission {
                tool_id: tool_id.into(),
                wire_id: id.clone(),
                allow,
                reject: once("reject_once"),
            },
        );
        actions.push(Action::Approval {
            id: key,
            tool_use_id: Some(tool_id.into()),
            tool: title,
            input,
        });
        Ok(actions)
    }
}

impl AgentAdapter for Agy {
    fn has_background_work(&self) -> bool {
        false
    }
    fn knows_subagent(&self, _: &str) -> bool {
        false
    }
    fn set_session_title(&mut self, _: Option<String>, _: bool, _: bool) {}
    fn close_request(&self) -> Result<Option<Vec<u8>>> {
        if !self.can_close {
            return Ok(None);
        }
        self.session
            .as_ref()
            .map(|sid| {
                frame(rpc(
                    self.next_id + 1,
                    "session/close",
                    json!({"sessionId":sid}),
                ))
            })
            .transpose()
    }
    fn close_ack(&self, line: &str) -> bool {
        serde_json::from_str::<Value>(line).is_ok_and(|v| {
            v["jsonrpc"] == "2.0"
                && v.get("method").is_none()
                && v["id"] == self.next_id + 1
                && v.get("result").is_some()
        })
    }
    fn can_reconfigure(&self) -> bool {
        self.ready && self.pending.is_none()
    }
    fn frame_limit(&self) -> Option<usize> {
        Some(FRAME_LIMIT)
    }
    fn can_interrupt_startup(&self) -> bool {
        true
    }
    fn command(
        &mut self,
        binary: &str,
        cwd: &str,
        resume: Option<&str>,
        config: &LaunchConfig,
    ) -> Result<AgentCommand> {
        ensure!(config.provider.is_none(), "Antigravity 仅支持 CLI 原生配置");
        self.cwd = cwd.into();
        self.resume = resume.map(str::to_owned);
        self.model = config.model.clone();
        self.effort = config.effort.map(|v| v.as_str().into());
        self.mode = config.permission_mode.clone();
        let mut command = crate::agent_environment::command(binary);
        command
            .args(["acp", "--stdio"])
            .envs(&config.environment.0)
            .current_dir(cwd);
        Ok(AgentCommand {
            command,
            _settings: None,
            sideband: None,
        })
    }
    fn advance(&mut self, input: Input<'_>) -> Result<Vec<Action>> {
        match input {
            Input::Open => self.begin(),
            Input::Start { prompt } if self.can_reconfigure() => self.send_prompt(prompt),
            Input::Start { prompt } => {
                ensure!(
                    !self.ready && self.prompt.is_none(),
                    "Antigravity 正在处理上一轮"
                );
                self.prompt = Some(prompt.into());
                self.begin()
            }
            Input::Message(line) => self.message(line),
            Input::Approval { id, allow, .. } => {
                let p = self
                    .permissions
                    .remove(id)
                    .context("Antigravity 审批已过期")?;
                Ok(vec![permission_reply(
                    &p.wire_id,
                    if allow {
                        Some(&p.allow)
                    } else {
                        p.reject.as_deref()
                    },
                )?])
            }
            Input::Interrupt if self.running() => {
                self.cancelling = true;
                let mut actions = self.withdraw_permissions(None)?;
                actions.push(Action::Write(frame(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}}))?));
                Ok(actions)
            }
            Input::Interrupt => {
                let mut actions = vec![Action::Interrupted];
                if self.prompt.take().is_some() {
                    actions.push(Action::Finished {
                        failed: true,
                        message: None,
                    });
                }
                Ok(actions)
            }
            Input::Queue { .. } => bail!("Antigravity 不支持运行中投递消息"),
            _ => bail!("Antigravity 不支持此操作"),
        }
    }
}
