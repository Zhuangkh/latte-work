//! Metadata probes never prompt. Close only the empty session created by this probe.
use super::*;
use continue_protocol::{AgentEnvironment, AgentInfo, AgentPermissionMode, Effort, Response};
use futures_util::StreamExt;
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, ChildStdout},
};
use tokio_util::codec::{FramedRead, LinesCodec};

fn executable() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let override_path = crate::agent_environment::variable("CONTINUE_AGY");
    let name = override_path
        .as_deref()
        .unwrap_or_else(|| std::ffi::OsStr::new("agy"));
    let candidate = std::path::Path::new(name);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return std::path::absolute(candidate).unwrap_or_else(|_| candidate.to_owned());
    }
    let path = crate::agent_environment::variable("PATH").unwrap_or_default();
    let home_bin = crate::agent_environment::variable("HOME")
        .filter(|_| override_path.is_none())
        .map(|home| PathBuf::from(home).join(".local/bin"));
    std::env::split_paths(&path)
        .chain(home_bin)
        .map(|dir| dir.join(name))
        .filter_map(|p| std::path::absolute(p).ok())
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .unwrap_or_else(|| candidate.to_owned())
}

pub(in crate::agents) async fn discover() -> (String, AgentInfo) {
    let binary = executable().to_string_lossy().into_owned();
    let version = super::super::traex::output(&binary, &["--version"]).await;
    let available = version.is_ok();
    let detail = version.ok().and_then(|s| {
        s.split_whitespace()
            .find(|part| {
                part.starts_with(|c: char| c.is_ascii_digit())
                    && part.len() <= 64
                    && part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
            })
            .map(str::to_owned)
    });
    (
        binary,
        AgentInfo {
            id: "agy".into(),
            name: "Antigravity CLI".into(),
            available,
            provider_protocols: vec![],
            detail: if available {
                format!("Antigravity CLI {}", detail.unwrap_or_default())
            } else {
                "未找到可执行的 agy，请在执行主机安装 Antigravity CLI 并检查 PATH 或 CONTINUE_AGY"
                    .into()
            },
        },
    )
}

struct Probe {
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
    next_id: u64,
    frames_left: usize,
    commands: Option<(String, Vec<AgentSlashCommand>)>,
    redactor: crate::redaction::Redactor,
}

impl Probe {
    async fn read(&mut self) -> Result<Value> {
        ensure!(self.frames_left > 0, "Antigravity ACP 探针消息过多");
        self.frames_left -= 1;
        let line = self
            .output
            .next()
            .await
            .context("Antigravity ACP 探针提前退出")??;
        let msg: Value = serde_json::from_str(&line)?;
        ensure!(msg["jsonrpc"] == "2.0", "Antigravity ACP 探针响应无效");
        if let Some(method) = msg["method"].as_str() {
            if let Some(id) = msg.get("id") {
                let reply = if method == "session/request_permission" {
                    json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Metadata probe"}})
                };
                self.input.write_all(&frame(reply)?).await?;
            } else if method == "session/update"
                && msg["params"]["update"]["sessionUpdate"] == "available_commands_update"
            {
                self.commands = Some((
                    field(&msg["params"], "sessionId")?.into(),
                    slash_commands(&msg["params"]["update"])?,
                ));
            }
        }
        Ok(msg)
    }
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        self.input
            .write_all(&frame(rpc(self.next_id, method, params))?)
            .await?;
        loop {
            let msg = self.read().await?;
            if msg.get("method").is_none() && msg["id"].as_u64() == Some(self.next_id) {
                return response(&msg).cloned();
            }
        }
    }
    async fn query(&mut self, cwd: &str, query: Query<'_>) -> Result<Response> {
        let init = self.request("initialize", initialize()).await?;
        verify_init(&init)?;
        ensure!(
            init["agentCapabilities"]["sessionCapabilities"]["close"].is_object(),
            "Antigravity CLI 不支持关闭探测会话，请升级 agy"
        );
        let result = self
            .request("session/new", json!({"cwd":cwd,"mcpServers":[]}))
            .await?;
        let sid = field(&result, "sessionId")?.to_owned();
        let answer = match query {
            Query::Commands => tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    if let Some((id, mut commands)) = self.commands.take()
                        && id == sid
                    {
                        commands.retain_mut(|command| {
                            command.description = self.redactor.text(&command.description);
                            command.argument_hint = self.redactor.text(&command.argument_hint);
                            command.name == self.redactor.text(&command.name)
                        });
                        break Ok(Response::AgentCommands { commands });
                    }
                    self.read().await?;
                }
            })
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Antigravity CLI 未返回斜杠命令"))),
            Query::Modes => modes(&result).map(|mut modes| {
                modes.retain_mut(|mode| {
                    mode.label = self.redactor.text(&mode.label);
                    mode.description = self.redactor.text(&mode.description);
                    mode.id == self.redactor.text(&mode.id)
                });
                Response::AgentPermissions { modes }
            }),
            Query::Models(selected) => self.catalog(&sid, &result, selected).await,
        };
        self.request("session/close", json!({"sessionId":sid}))
            .await?;
        answer
    }
    async fn catalog(
        &mut self,
        sid: &str,
        result: &Value,
        selected: Option<&str>,
    ) -> Result<Response> {
        let model = option(result, "model").context("Antigravity 未返回基础模型目录")?;
        let mut models = Vec::new();
        let mut model_labels = BTreeMap::new();
        for (index, entry) in choices(result, "model").enumerate() {
            ensure!(index < 1000, "Antigravity 模型过多");
            let id = field(entry, "value")?;
            if self.redactor.text(id) != id {
                continue;
            }
            models.push(id.into());
            model_labels.insert(
                id.into(),
                self.redactor.text(entry["name"].as_str().unwrap_or(id)),
            );
        }
        let default_model = model["currentValue"]
            .as_str()
            .filter(|id| model_labels.contains_key(*id))
            .map(str::to_owned);
        let changed;
        let config = match selected {
            Some(id) if !model_labels.contains_key(id) => &Value::Null,
            Some(id) if Some(id) != default_model.as_deref() => {
                changed = self
                    .request(
                        "session/set_config_option",
                        set_option(sid, result, "model", id)?,
                    )
                    .await?;
                ensure!(
                    option(&changed, "model").and_then(|v| v["currentValue"].as_str()) == Some(id),
                    "Antigravity 未确认所选 model"
                );
                &changed
            }
            None if default_model.is_none() => &Value::Null,
            _ => result,
        };
        let effort_levels = [
            Effort::Low,
            Effort::Medium,
            Effort::High,
            Effort::Xhigh,
            Effort::Max,
        ]
        .into_iter()
        .filter(|level| choices(config, "thought_level").any(|v| v["value"] == level.as_str()))
        .collect();
        Ok(Response::Models {
            models,
            model_labels,
            default_model,
            effort_levels,
            model_variants: None,
            provider: None,
        })
    }
}

fn modes(result: &Value) -> Result<Vec<AgentPermissionMode>> {
    let entries = result["modes"]["availableModes"]
        .as_array()
        .context("Antigravity 未返回权限模式")?;
    ensure!(entries.len() <= 128, "Antigravity 权限模式过多");
    entries
        .iter()
        .map(|v| {
            let id = field(v, "id")?;
            Ok(AgentPermissionMode {
                id: id.into(),
                label: v["name"].as_str().unwrap_or(id).into(),
                description: v["description"].as_str().unwrap_or_default().into(),
                elevated: !matches!(id, "default" | "plan"),
            })
        })
        .collect()
}

enum Query<'a> {
    Commands,
    Modes,
    Models(Option<&'a str>),
}

async fn probe(
    binary: &str,
    path: Option<&str>,
    environment: &AgentEnvironment,
    additional_secrets: Vec<String>,
    query: Query<'_>,
) -> Result<Response> {
    let temp = path.is_none().then(tempfile::tempdir).transpose()?;
    let cwd = path
        .or_else(|| temp.as_ref()?.path().to_str())
        .context("Antigravity 探测路径无效")?;
    let mut command = crate::agent_environment::command(binary);
    command.args(["acp", "--stdio"]).envs(&environment.0);
    let redactor = crate::redaction::for_command(&command, std::env::vars_os(), additional_secrets);
    let child = command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .process_group(0)
        .spawn()
        .context("无法启动 agy acp --stdio")?;
    let pid = child.id().context("Antigravity 探针缺少 PID")? as i32;
    let mut group = crate::runtime::Group { child, pid };
    let input = group
        .child
        .stdin
        .take()
        .context("Antigravity stdin missing")?;
    let output = FramedRead::new(
        group
            .child
            .stdout
            .take()
            .context("Antigravity stdout missing")?,
        LinesCodec::new_with_max_length(FRAME_LIMIT),
    );
    let mut probe = Probe {
        input,
        output,
        next_id: 0,
        frames_left: 128,
        commands: None,
        redactor,
    };
    let result = tokio::time::timeout(Duration::from_secs(15), probe.query(cwd, query)).await;
    drop(probe);
    super::super::process_io::reap_child(pid, &mut group, super::super::process_io::REAP_TIMEOUT)
        .await?;
    result.context("Antigravity ACP 探测超时")?
}

pub(in crate::agents) async fn models(
    binary: &str,
    path: Option<&str>,
    selected: Option<&str>,
    environment: &AgentEnvironment,
) -> Result<Response> {
    probe(binary, path, environment, vec![], Query::Models(selected)).await
}
pub(crate) async fn commands(
    binary: &str,
    path: &str,
    config: &LaunchConfig,
) -> Result<Vec<AgentSlashCommand>> {
    let Response::AgentCommands { commands } = probe(
        binary,
        Some(path),
        &config.environment,
        config.secret_values(),
        Query::Commands,
    )
    .await?
    else {
        unreachable!()
    };
    Ok(commands)
}
pub(in crate::agents) async fn permission_modes(
    binary: &str,
    path: &str,
    config: &LaunchConfig,
) -> Result<Vec<AgentPermissionMode>> {
    let Response::AgentPermissions { modes } = probe(
        binary,
        Some(path),
        &config.environment,
        config.secret_values(),
        Query::Modes,
    )
    .await?
    else {
        unreachable!()
    };
    Ok(modes)
}
