//! Bounded metadata-only probes of the installed App-server executable. No prompt or thread.
use anyhow::{Context, Result, bail};
use continue_protocol::{AgentInfo, AgentPermissionMode, Effort, ModelVariant, Response};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::codec::{FramedRead, LinesCodec};

pub(in crate::agents) async fn output(binary: &str, args: &[&str]) -> Result<String> {
    let mut command = crate::agent_environment::command(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = crate::runtime::Group::spawn(&mut command)?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = group
            .child
            .stdout
            .take()
            .context("App-server stdout missing")?
            .take(131073);
        let mut stderr = group
            .child
            .stderr
            .take()
            .context("App-server stderr missing")?
            .take(131073);
        tokio::try_join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err))?;
        if out.len() + err.len() > 131072 {
            bail!("App-server 元数据超出限制");
        }
        #[cfg(unix)]
        crate::agents::process_io::wait_for_exit_without_reaping(group.pid).await?;
        // Waiting for the root leaves its descendants owned by the Windows Job.
        #[cfg(windows)]
        group.child.wait().await?;
        Ok(String::from_utf8(out)?)
    })
    .await;
    let status =
        crate::agents::process_io::reap_child(&mut group, crate::agents::process_io::REAP_TIMEOUT)
            .await?;
    let output = outcome.context("App-server 元数据读取超时")??;
    if !status.success() {
        bail!("App-server 元数据读取失败，请检查 CLI 安装和登录状态");
    }
    Ok(output)
}

pub(crate) async fn discover() -> (String, AgentInfo) {
    let binary = std::env::var("CONTINUE_TRAEX")
        .or_else(|_| std::env::var("LATTE_WORK_TRAEX"))
        .unwrap_or_else(|_| {
            #[cfg(windows)]
            if let Some(local) = crate::agent_environment::variable("LOCALAPPDATA") {
                for location in [
                    "Programs/TraeX/bin/traex.exe",
                    "Programs/TraeCLI/bin/traex.exe",
                ] {
                    let path = PathBuf::from(&local).join(location);
                    if path.is_file() {
                        return path.to_string_lossy().into_owned();
                    }
                }
            }
            let path = PathBuf::from(
                crate::agent_environment::variable("HOME")
                    .or_else(|| {
                        latte_work_platform::dirs::home_dir()
                            .ok()
                            .map(|p| p.into_os_string())
                    })
                    .unwrap_or_default(),
            )
            .join(".local/bin")
            .join(if cfg!(windows) { "traex.exe" } else { "traex" });
            if path.is_file() {
                path.to_string_lossy().into_owned()
            } else {
                "traex".into()
            }
        });
    let probe = output(&binary, &["--version"]).await;
    let available = probe.is_ok();
    let detail = probe
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "未找到 Traex；在此 Host 安装并登录后重启 Server。".into());
    (
        binary,
        AgentInfo {
            id: "traex".into(),
            name: "Traex".into(),
            available,
            provider_protocols: super::super::provider_protocols("traex").unwrap().to_vec(),
            detail,
        },
    )
}

pub(crate) async fn permission_modes(binary: &str) -> Result<Vec<AgentPermissionMode>> {
    let help = output(binary, &["--help"]).await?;
    let section = help
        .split("--permission-mode")
        .nth(1)
        .context("此 App-server 未公布权限模式")?
        .split("\n  -")
        .next()
        .unwrap_or_default();
    let known = [
        (
            "default",
            "请求批准",
            "在工作区内读写和执行；网络和工作区外访问请求批准。",
            false,
        ),
        (
            "bypass_permissions",
            "完全访问权限",
            "按 Traex 原生模式跳过权限确认及沙箱限制。",
            true,
        ),
    ];
    let modes: Vec<_> = known
        .into_iter()
        .filter(|(id, ..)| {
            section
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("- {id}:")))
        })
        .map(|(id, label, description, elevated)| AgentPermissionMode {
            id: id.into(),
            label: label.into(),
            description: description.into(),
            elevated,
        })
        .collect();
    if modes.is_empty() {
        bail!("此 App-server 没有已适配的权限模式");
    }
    Ok(modes)
}

async fn rpc(
    input: &mut tokio::process::ChildStdin,
    id: u32,
    method: &str,
    params: Value,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(&json!({"id":id,"method":method,"params":params}))?;
    bytes.push(b'\n');
    input.write_all(&bytes).await?;
    input.flush().await?;
    Ok(())
}

/// Return native model IDs, labels and only the efforts reported for the selected model.
pub(crate) async fn models(
    binary: &str,
    path: Option<&str>,
    selected: Option<&str>,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Response> {
    models_for_agent(binary, path, selected, false, environment).await
}

pub(in crate::agents) async fn models_for_agent(
    binary: &str,
    path: Option<&str>,
    selected: Option<&str>,
    codex: bool,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Response> {
    let mut command = crate::agent_environment::configured_command(
        binary,
        path.map(std::path::Path::new),
        environment,
    );
    command.envs(&environment.0);
    command.args(["app-server", "--stdio"]);
    if let Some(path) = path {
        command.current_dir(path);
    }
    let redactor =
        crate::redaction::for_command(&command, std::env::vars_os(), std::iter::empty::<String>());
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = crate::runtime::Group::spawn(&mut command)?;
    let mut input = group
        .child
        .stdin
        .take()
        .context("App-server stdin missing")?;
    let mut output = FramedRead::new(
        group
            .child
            .stdout
            .take()
            .context("App-server stdout missing")?,
        LinesCodec::new_with_max_length(1024 * 1024),
    );
    let mut stderr = group
        .child
        .stderr
        .take()
        .context("App-server stderr missing")?;
    let stderr_task =
        tokio::spawn(
            async move { crate::agents::process_io::drain_bounded(&mut stderr, 131072).await },
        );
    let outcome = tokio::time::timeout(Duration::from_secs(12), async {
        rpc(
            &mut input,
            1,
            "initialize",
            json!({"clientInfo":{"name":"continue","version":"0.1.0"}}),
        )
        .await?;
        let mut expected = 1u32;
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        for _ in 0..128 {
            let line = output
                .next()
                .await
                .context("App-server 在返回模型列表前退出")??;
            bytes += line.len();
            if bytes > 1024 * 1024 {
                bail!("App-server 模型列表超出限制");
            }
            let message: Value = serde_json::from_str(&line)?;
            if message.get("method").is_some() && message.get("id").is_some() {
                bail!("App-server 元数据读取期间请求执行操作");
            }
            if message["id"].as_u64() != Some(u64::from(expected)) {
                continue;
            }
            if message.get("error").is_some() {
                bail!("App-server 模型读取失败，请检查 CLI 版本和登录状态");
            }
            if expected == 1 {
                input.write_all(b"{\"method\":\"initialized\"}\n").await?;
                rpc(&mut input, 2, "model/list", json!({"limit":100})).await?;
                expected = 2;
                continue;
            }
            let result = &message["result"];
            entries.extend(
                result["data"]
                    .as_array()
                    .context("App-server 未返回有效模型列表")?
                    .iter()
                    .cloned(),
            );
            if entries.len() > 256 {
                bail!("App-server 模型数量超出限制");
            }
            if result["nextCursor"].is_null() {
                return if codex {
                    codex_catalog(entries, selected)
                } else {
                    catalog(&entries, selected)
                };
            }
            if expected >= 6 {
                bail!("App-server 模型分页超出限制");
            }
            expected += 1;
            rpc(
                &mut input,
                expected,
                "model/list",
                json!({"limit":100,"cursor":result["nextCursor"]}),
            )
            .await?;
        }
        bail!("App-server 元数据消息超出限制")
    })
    .await;
    let stderr_bytes = crate::agents::process_io::reap_probe(
        &mut group,
        stderr_task,
        crate::agents::process_io::REAP_TIMEOUT,
    )
    .await?;
    let result = outcome.context("读取 App-server 模型超时")?;
    let stderr = redactor.text(&String::from_utf8_lossy(&stderr_bytes));
    diagnose_empty_catalog_auth(result, &stderr, codex)
}

fn diagnose_empty_catalog_auth(
    result: Result<Response>,
    stderr: &str,
    codex: bool,
) -> Result<Response> {
    let empty_catalog = matches!(
        &result,
        Ok(Response::Models { models, .. }) if models.is_empty()
    );
    let auth_failure = [
        "401 unauthorized",
        "credential has expired",
        "credentials have expired",
        "token has expired",
    ]
    .iter()
    .any(|marker| stderr.to_ascii_lowercase().contains(marker));
    if !codex && empty_catalog && auth_failure {
        bail!("Traex 登录凭证已过期或无效，请重新登录 Traex CLI 后刷新模型列表");
    }
    result
}

fn codex_catalog(mut entries: Vec<Value>, selected: Option<&str>) -> Result<Response> {
    // Catalog row IDs may differ from the model slug accepted by turn/start.
    // Hidden rows never reach the picker; an incomplete hidden row must not
    // take the whole visible catalog down with it.
    for entry in &mut entries {
        if entry["hidden"] == true {
            continue;
        }
        let model = entry.get("model").cloned().context("Codex 模型 ID 缺失")?;
        let fields = entry.as_object_mut().context("Codex 模型条目无效")?;
        fields.insert("id".into(), model);
        fields.remove("businessMetadata");
    }
    catalog(&entries, selected)
}

fn native_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
}
fn variants(entry: &Value) -> Vec<ModelVariant> {
    let metadata = &entry["businessMetadata"]["variants"];
    let Some(max) = native_id(&metadata["max_key"]) else {
        return vec![];
    };
    let Some(id) = native_id(&entry["id"]) else {
        return vec![];
    };
    if native_id(&metadata["standard_key"]).is_none() || max == id {
        return vec![];
    }
    [
        (id, "Standard", "standard_context_window"),
        (max, "Max", "max_context_window"),
    ]
    .into_iter()
    .map(|(model, label, window)| ModelVariant {
        model: model.into(),
        label: label.into(),
        context_window: metadata[window].as_f64().filter(|n| *n > 0.0),
    })
    .collect()
}
fn catalog(entries: &[Value], selected: Option<&str>) -> Result<Response> {
    let mut models = Vec::new();
    let mut labels = BTreeMap::new();
    let mut model_variants = BTreeMap::new();
    let mut default_model = None;
    let mut effort_levels = Vec::new();
    for entry in entries.iter().filter(|v| v["hidden"] != true) {
        let id = native_id(&entry["id"]).context("App-server 模型 ID 无效")?;
        if models.iter().any(|v| v == id) {
            bail!("App-server 模型 ID 重复");
        }
        models.push(id.to_owned());
        let label = entry["displayName"]
            .as_str()
            .filter(|s| s.len() <= 256)
            .unwrap_or(id);
        labels.insert(id.into(), label.into());
        if entry["isDefault"] == true {
            default_model = Some(id.to_owned());
        }
        let options = variants(entry);
        if let Some(max) = options.get(1) {
            if models.contains(&max.model)
                || entries.iter().any(|v| v["id"].as_str() == Some(&max.model))
            {
                bail!("App-server 模式 ID 与模型重复");
            }
            models.push(max.model.clone());
            labels.insert(max.model.clone(), format!("{label} / Max"));
            model_variants.insert(id.into(), options.clone());
        }
        let selected = selected.or_else(|| (entry["isDefault"] == true).then_some(id));
        let max = options
            .get(1)
            .is_some_and(|v| Some(v.model.as_str()) == selected);
        if selected == Some(id) || max {
            let key = if max {
                "max_supported_reasoning_levels"
            } else {
                "standard_supported_reasoning_levels"
            };
            let native = entry["businessMetadata"]["variants"][key].as_array();
            let efforts = native.or_else(|| entry["supportedReasoningEfforts"].as_array());
            for effort in efforts.into_iter().flatten() {
                let value = if native.is_some() {
                    &effort["effort"]
                } else {
                    &effort["reasoningEffort"]
                };
                if let Ok(level) = serde_json::from_value::<Effort>(value.clone())
                    && !effort_levels.contains(&level)
                {
                    effort_levels.push(level);
                }
            }
        }
    }
    Ok(Response::Models {
        models,
        provider: None,
        default_model,
        effort_levels,
        model_labels: labels,
        model_variants: (!model_variants.is_empty()).then_some(model_variants),
    })
}

/// Resolved only from the current native catalog, never inferred from a name suffix.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelSelection {
    pub model: String,
    pub backend_variant: String,
}
pub(crate) async fn validate_selection(
    binary: &str,
    path: Option<&str>,
    selected: Option<&str>,
    effort: Option<Effort>,
    environment: &continue_protocol::AgentEnvironment,
) -> Result<Option<ModelSelection>> {
    let Response::Models {
        models,
        effort_levels,
        model_variants,
        ..
    } = models(binary, path, selected, environment).await?
    else {
        unreachable!()
    };
    if selected.is_some_and(|id| !models.iter().any(|m| m == id)) {
        bail!("模型不在当前 App-server 可选列表中，请刷新模型列表");
    }
    if effort.is_some_and(|level| !effort_levels.contains(&level)) {
        bail!("此 App-server 模型不支持所选思考强度");
    }
    Ok(model_variants
        .into_iter()
        .flatten()
        .find_map(|(model, variants)| {
            variants
                .into_iter()
                .find(|v| Some(v.model.as_str()) == selected)
                .map(|v| ModelSelection {
                    model,
                    backend_variant: if v.label == "Max" { "max" } else { "standard" }.into(),
                })
        })
        .or_else(|| {
            selected.map(|model| ModelSelection {
                model: model.into(),
                backend_variant: "standard".into(),
            })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_catalog_uses_model_slugs_and_rejects_malformed_entries() {
        let entries = vec![
            json!({"id":"opaque-row", "model":"native-model", "isDefault":true,
            "supportedReasoningEfforts":[{"reasoningEffort":"high"}],
            "businessMetadata":{"variants":{"max_key":"not-a-codex-mode","standard_key":"standard"}}}),
        ];
        let Response::Models {
            models,
            default_model,
            effort_levels,
            model_variants,
            ..
        } = codex_catalog(entries, Some("native-model")).unwrap()
        else {
            panic!()
        };
        assert_eq!(models, ["native-model"]);
        assert_eq!(default_model.as_deref(), Some("native-model"));
        assert_eq!(effort_levels, [Effort::High]);
        assert!(model_variants.is_none());
        for malformed in [
            json!("invalid"),
            json!({"id":"no-model"}),
            json!({"model":null}),
        ] {
            assert!(codex_catalog(vec![malformed], None).is_err());
        }
        assert!(codex_catalog(vec![json!({"id":"hidden-row","hidden":true})], None).is_ok());
    }
    #[test]
    fn native_catalog_preserves_ids_and_per_model_efforts_without_claude_fallback() {
        let entries = vec![
            json!({"id":"seed-config","displayName":"Seed","isDefault":true,"supportedReasoningEfforts":[]}),
            json!({"id":"other","displayName":"Other","supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"ultra"}]}),
            json!({"id":"hidden","hidden":true}),
        ];
        let Response::Models {
            models,
            effort_levels,
            default_model,
            model_labels,
            ..
        } = catalog(&entries, None).unwrap()
        else {
            panic!()
        };
        assert_eq!(models, ["seed-config", "other"]);
        assert!(effort_levels.is_empty());
        assert_eq!(default_model.as_deref(), Some("seed-config"));
        assert_eq!(model_labels["seed-config"], "Seed");
        let Response::Models { effort_levels, .. } = catalog(&entries, Some("other")).unwrap()
        else {
            panic!()
        };
        assert_eq!(effort_levels, [Effort::Low]);
    }
    #[test]
    fn variants_keep_native_keys_context_and_independent_efforts() {
        let entries = vec![
            json!({"id":"gpt","displayName":"GPT", "supportedReasoningEfforts":[{"reasoningEffort":"high"}],
            "businessMetadata":{"variants":{"standard_key":"small","max_key":"large",
            "standard_context_window":475000,"max_context_window":800000,
            "standard_supported_reasoning_levels":[{"effort":"high"}],
            "max_supported_reasoning_levels":[{"effort":"low"}]}}}),
        ];
        let Response::Models {
            models,
            model_labels,
            model_variants: Some(variants),
            effort_levels,
            ..
        } = catalog(&entries, Some("large")).unwrap()
        else {
            panic!()
        };
        assert_eq!(models, ["gpt", "large"]);
        assert_eq!(model_labels["large"], "GPT / Max");
        assert_eq!(effort_levels, [Effort::Low]);
        assert_eq!(variants["gpt"][0].model, "gpt");
        assert_eq!(variants["gpt"][1].model, "large");
        assert_eq!(variants["gpt"][1].context_window, Some(800000.0));
        let Response::Models { effort_levels, .. } = catalog(&entries, Some("gpt")).unwrap() else {
            panic!()
        };
        assert_eq!(effort_levels, [Effort::High]);
    }

    #[test]
    fn expired_traex_credentials_are_not_hidden_behind_an_empty_catalog() {
        let empty = || catalog(&[], None);
        let diagnosed = diagnose_empty_catalog_auth(
            empty(),
            "401 Unauthorized: The authentication credential has expired; sign in again.",
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(diagnosed.contains("登录凭证已过期或无效"));
        assert!(!diagnosed.contains("sign in again"));

        assert!(diagnose_empty_catalog_auth(empty(), "rate limit exceeded", false).is_ok());
        assert!(diagnose_empty_catalog_auth(empty(), "HTTP 401 Unauthorized", false).is_err());
        assert!(
            diagnose_empty_catalog_auth(empty(), "401 Unauthorized: credential expired", true,)
                .is_ok()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn escaped_stderr_descendant_cannot_delay_traex_or_codex_cleanup() {
        for codex in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let binary = dir.path().join("app-server-fixture");
            let body = r#"#!/usr/bin/env python3
import json
import os
import pathlib
import subprocess
import sys

sys.stdin.readline()
print(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {}}), flush=True)
for line in sys.stdin:
    message = json.loads(line)
    if message.get("id") != 2:
        continue
    child = subprocess.Popen(["sleep", "30"], start_new_session=True)
    pathlib.Path(os.environ["CONTINUE_TEST_DESCENDANT_PID"]).write_text(str(child.pid), encoding="ascii")
    print(json.dumps({"jsonrpc": "2.0", "id": 2, "result": {
        "data": [{"id": "model", "model": "model", "displayName": "Model", "isDefault": True}],
        "nextCursor": None,
    }}), flush=True)
    break
"#;
            std::fs::write(&binary, body).unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&binary, permissions).unwrap();

            let pid_file = dir.path().join("descendant.pid");
            let environment = continue_protocol::AgentEnvironment(BTreeMap::from([(
                "CONTINUE_TEST_DESCENDANT_PID".to_owned(),
                pid_file.to_string_lossy().into_owned(),
            )]));
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                models_for_agent(
                    binary.to_str().unwrap(),
                    Some(dir.path().to_str().unwrap()),
                    None,
                    codex,
                    &environment,
                ),
            )
            .await;
            let descendant_pid: i32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(descendant_pid),
                nix::sys::signal::Signal::SIGKILL,
            );
            let result = result.unwrap_or_else(|_| panic!("cleanup hung for codex={codex}"));
            let error = result.unwrap_err().to_string();
            assert!(error.contains("stderr 读取回收超时"), "{error}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn successful_version_probe_waits_for_shutdown_and_kills_group() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("version-fixture");
        let descendant_file = dir.path().join("descendant.pid");
        let body = r#"#!/bin/sh
printf 'fixture-version\n'
sleep 30 >/dev/null 2>&1 &
printf '%s\n' "$!" > "${0%/*}/descendant.pid"
exec >/dev/null 2>&1
sleep 0.2
exit 0
"#;
        std::fs::write(&binary, body).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&binary, permissions).unwrap();

        let result = output(binary.to_str().unwrap(), &["--version"]).await;
        let descendant_pid: i32 = std::fs::read_to_string(&descendant_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid_alive = || {
            !matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(descendant_pid), None,),
                Err(nix::errno::Errno::ESRCH)
            )
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while pid_alive() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let alive = pid_alive();
        if alive {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(descendant_pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let output = result.expect("probe should allow normal delayed shutdown");
        assert_eq!(output, "fixture-version\n");
        assert!(!alive, "version probe left a same-group descendant alive");
    }
}
