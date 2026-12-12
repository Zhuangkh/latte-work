//! Claude adapter E2E tests.
#![cfg(unix)]
mod common;
use common::*;

#[tokio::test]
async fn provider_catalog_local_binding_and_remote_sync_use_host_protocol() {
    use continue_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol, ProviderTarget};
    use std::os::unix::fs::PermissionsExt;
    let remote = Host::start().await;
    let ssh_dir = tempfile::tempdir().unwrap();
    let ssh = ssh_dir.path().join("ssh");
    let bin = serde_json::to_string(env!("CARGO_BIN_EXE_latte-continue-server")).unwrap();
    let state = serde_json::to_string(&remote.directory.path().to_string_lossy()).unwrap();
    std::fs::write(&ssh,format!("#!/usr/bin/env python3\nimport os,sys\nif 'offline-fixture' in sys.argv: sys.exit(1)\nos.execv({bin},[{bin},'connect','--state-dir',{state}])\n")).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("ct-")
        .tempdir_in("/tmp")
        .unwrap();
    let process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .args(["serve", "--state-dir"])
        .arg(directory.path())
        .env(
            "CONTINUE_CLAUDE",
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py"),
        )
        .env(
            "PATH",
            format!(
                "{}:{}",
                ssh_dir.path().display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let local = Host { directory, process };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !local.directory.path().join("control.sock").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut c = local.client().await;
    let draft = ProviderDraft {
        models_1m: Default::default(),
        id: None,
        name: "Central".into(),
        protocol: ProviderProtocol::AnthropicMessages,
        base_url: "https://example.test".into(),
        model: "first".into(),
        models: vec!["alternate".into()],
        model_labels: Default::default(),
        auth: ProviderAuth::ApiKey,
        credential: Some("fixture-private-key".into()),
    };
    let saved = ask(
        &mut c,
        Request::SaveProvider {
            provider: draft.clone(),
        },
    )
    .await;
    let id = match &saved {
        Response::Providers {
            providers,
            bindings,
        } => {
            assert!(bindings.is_empty());
            providers[0].id.clone()
        }
        r => panic!("{r:?}"),
    };
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("fixture-private-key")
    );
    let target = Some(ProviderTarget {
        ssh: "fixture-host".into(),
        server_path: env!("CARGO_BIN_EXE_latte-continue-server").into(),
    });
    let result = ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(id.clone()),
            target: target.clone(),
        },
    )
    .await;
    assert!(matches!(result,Response::Providers{bindings,..} if bindings[0].provider_id==id));
    assert!(
        matches!(ask(&mut c,Request::Providers).await,Response::Providers{bindings,..} if bindings.is_empty())
    );
    let mut r = remote.client().await;
    assert!(
        matches!(ask(&mut r, Request::Models { project_id: None, agent: "claude".into(), model: None, provider_selection: None }).await, Response::Models { models, .. } if models == ["first", "alternate"])
    );

    let project = tempfile::tempdir().unwrap();
    let session = session(&mut r, project.path()).await;
    send(&mut r, &session, "first", "provider").await;
    assert!(
        wait(&mut r, &session, Status::Completed)
            .await
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text=="fresh:first:api_key"))
    );
    let mut updated = draft;
    updated.id = Some(id.clone());
    updated.credential = None;
    updated.model = "second".into();
    ask(&mut c, Request::SaveProvider { provider: updated }).await;
    let offline = Some(ProviderTarget {
        ssh: "offline-fixture".into(),
        server_path: "/server".into(),
    });
    assert!(matches!(
        ask(
            &mut c,
            Request::BindAgentProvider {
                agent: "claude".into(),
                provider_id: Some(id.clone()),
                target: offline
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut r,Request::Providers).await,Response::Providers{providers,..} if providers[0].model=="first")
    );
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(id.clone()),
            target: target.clone(),
        },
    )
    .await;
    send(&mut r, &session, "second", "provider").await;
    assert!(
        wait(&mut r, &session, Status::Completed)
            .await
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text=="resumed:second:api_key"))
    );
    for protocol in [
        ProviderProtocol::OpenaiChat,
        ProviderProtocol::OpenaiResponses,
    ] {
        let provider = ProviderDraft {
            models_1m: Default::default(),
            id: None,
            name: "Other".into(),
            protocol,
            base_url: "https://example.test/v1".into(),
            model: "model".into(),
            models: vec![],
            model_labels: Default::default(),
            auth: ProviderAuth::Bearer,
            credential: Some("other-key".into()),
        };
        let pid = match ask(&mut c, Request::SaveProvider { provider }).await {
            Response::Providers { providers, .. } => providers.last().unwrap().id.clone(),
            _ => unreachable!(),
        };
        assert!(matches!(
            ask(
                &mut c,
                Request::BindAgentProvider {
                    agent: "claude".into(),
                    provider_id: Some(pid),
                    target: target.clone()
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: None,
            target,
        },
    )
    .await;
    assert!(
        matches!(ask(&mut r,Request::Providers).await,Response::Providers{providers,bindings} if providers.is_empty()&&bindings.is_empty())
    );
    assert!(
        matches!(ask(&mut c,Request::BindAgentProvider{agent:"claude".into(),provider_id:Some(id),target:None}).await,Response::Providers{bindings,..} if bindings.len()==1)
    );
}

#[tokio::test]
async fn models_select_per_turn_validate_and_persist_without_changing_provider() {
    use continue_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
    let host = Host::start().await;
    let mut c = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let sid = session(&mut c, project.path()).await;
    let aliases = ask(
        &mut c,
        Request::Models {
            project_id: None,
            agent: "claude".into(),
            model: None,
            provider_selection: None,
        },
    )
    .await;
    assert!(
        matches!(aliases, Response::Models { models, provider: None, .. } if models.contains(&"sonnet".into()))
    );
    let send_model = |request: &str, model: Option<&str>, text: &str| Request::Send {
        permission_mode: None,
        provider: None,
        session_id: sid.clone(),
        request_id: request.into(),
        text: text.into(),
        model: model.map(str::to_owned),
        effort: None,
    };
    assert!(matches!(
        ask(&mut c, send_model("cli", Some("sonnet"), "model")).await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut c, &sid, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "fresh:sonnet"))
    );
    assert!(matches!(
        ask(&mut c, send_model("reset", None, "model")).await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut c, &sid, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "resumed:default"))
    );
    let saved = ask(
        &mut c,
        Request::SaveProvider {
            provider: ProviderDraft {
                models_1m: Default::default(),
                id: None,
                name: "Model catalog".into(),
                protocol: ProviderProtocol::AnthropicMessages,
                base_url: "https://example.test".into(),
                model: "first".into(),
                models: vec!["second".into(), "third".into()],
                model_labels: Default::default(),
                auth: ProviderAuth::ApiKey,
                credential: Some("fixture-private-key".into()),
            },
        },
    )
    .await;
    let Response::Providers { providers, .. } = saved else {
        panic!("save failed")
    };
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(providers[0].id.clone()),
            target: None,
        },
    )
    .await;
    assert!(matches!(
        ask(&mut c, send_model("invalid", Some("sonnet"), "provider")).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut c, send_model("selected", Some("second"), "provider")).await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut c, &sid, Status::Completed).await;
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:second:api_key")
        )
    );
    assert!(matches!(
        ask(&mut c, send_model("selected", Some("second"), "provider")).await,
        Response::Accepted { duplicate: true }
    ));
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: None,
            target: None,
        },
    )
    .await;
    assert!(matches!(
        ask(&mut c, send_model("selected", Some("second"), "provider")).await,
        Response::Accepted { duplicate: true }
    ));
    assert!(matches!(
        ask(&mut c, send_model("selected", Some("third"), "provider")).await,
        Response::Error { message, .. } if message.contains("请求 ID 已被其他任务使用")
    ));
    assert!(matches!(
        ask(&mut c, send_model("new", Some("second"), "provider")).await,
        Response::Error { .. }
    ));
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(providers[0].id.clone()),
            target: None,
        },
    )
    .await;
    assert!(matches!(
        ask(&mut c, send_model("selected", Some("third"), "provider")).await,
        Response::Error { .. }
    ));
    let mut reconnect = host.client().await;
    assert!(
        matches!(ask(&mut reconnect, Request::Poll { session_id: sid.clone(), after: 0.0 }).await, Response::Events { session, .. } if session.model.as_deref() == Some("second"))
    );
    assert!(
        matches!(ask(&mut c, Request::Models { project_id: None, agent: "claude".into(), model: None, provider_selection: None }).await, Response::Models { default_model: Some(model), models, .. } if model == "first" && models == ["first", "second", "third"])
    );
    assert!(matches!(
        ask(&mut c, send_model("default", None, "provider")).await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut c, &sid, Status::Completed).await;
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:first:api_key")
        )
    );
}

#[tokio::test]
async fn effort_is_applied_on_launch_resume_and_reset() {
    use continue_protocol::Effort;
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(
        matches!(ask(&mut client, Request::Models { project_id: None, agent: "claude".into(), model: Some("haiku".into()), provider_selection: None }).await,
        Response::Models { effort_levels, .. } if effort_levels.is_empty())
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                permission_mode: None,
                provider: None,
                session_id: id.clone(),
                request_id: "unsupported".into(),
                text: "effort".into(),
                model: Some("haiku".into()),
                effort: Some(Effort::High)
            }
        )
        .await,
        Response::Error { .. }
    ));
    std::fs::create_dir(project.path().join(".claude")).unwrap();
    std::fs::write(
        project.path().join(".claude/settings.json"),
        r#"{"effortLevel":"medium"}"#,
    )
    .unwrap();
    for (request_id, effort, expected) in [
        ("effort-native", None, "fresh:medium"),
        ("effort-high", Some(Effort::High), "resumed:high"),
        ("effort-low", Some(Effort::Low), "resumed:low"),
        ("effort-inherit", None, "resumed:medium"),
    ] {
        let send = Request::Send {
            permission_mode: None,
            provider: None,
            session_id: id.clone(),
            request_id: request_id.into(),
            text: "effort".into(),
            model: None,
            effort,
        };
        assert!(matches!(
            ask(&mut client, send.clone()).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.event, EventKind::Text { text } if text == expected))
        );
        assert!(matches!(
            ask(&mut client, send).await,
            Response::Accepted { duplicate: true }
        ));
        let mut reconnect = host.client().await;
        assert!(
            matches!(ask(&mut reconnect, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
            Response::Events { session, .. } if session.effort == effort)
        );
    }
}

#[tokio::test]
async fn native_model_names_are_host_project_scoped_and_do_not_override_provider_models() {
    use continue_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
    let host = Host::start().await;
    let config = host.directory.path().join("claude-config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({"env": {
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "native-id",
            "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": "Native name",
            "ANTHROPIC_API_KEY": "do-not-return-this"
        }})
        .to_string(),
    )
    .unwrap();
    let mut c = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let Response::Project {
        project: registered,
    } = ask(
        &mut c,
        Request::AddProject {
            path: project.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project registration failed")
    };
    let models = |id| Request::Models {
        agent: "claude".into(),
        model: None,
        project_id: id,
        provider_selection: None,
    };
    let response = ask(&mut c, models(None)).await;
    assert!(
        matches!(&response, Response::Models { models, model_labels, .. }
        if models.contains(&"sonnet".into()) && model_labels.get("sonnet").map(String::as_str) == Some("Native name"))
    );
    assert!(
        !serde_json::to_string(&response)
            .unwrap()
            .contains("do-not-return-this")
    );
    std::fs::create_dir(project.path().join(".claude")).unwrap();
    std::fs::write(
        project.path().join(".claude/settings.local.json"),
        serde_json::json!({"env": {
            "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": "Project name"
        }})
        .to_string(),
    )
    .unwrap();
    assert!(
        matches!(ask(&mut c, models(Some(registered.id.clone()))).await,
        Response::Models { model_labels, .. } if model_labels.get("sonnet").map(String::as_str) == Some("Project name"))
    );
    assert!(matches!(
        ask(&mut c, models(Some("unknown-project".into()))).await,
        Response::Error { .. }
    ));
    let Response::Providers { providers, .. } = ask(
        &mut c,
        Request::SaveProvider {
            provider: ProviderDraft {
                models_1m: Default::default(),
                id: None,
                name: "Bound".into(),
                protocol: ProviderProtocol::AnthropicMessages,
                base_url: "https://example.test".into(),
                model: "sonnet".into(),
                models: vec![],
                model_labels: Default::default(),
                auth: ProviderAuth::ApiKey,
                credential: Some("fixture-only".into()),
            },
        },
    )
    .await
    else {
        panic!("save failed")
    };
    ask(
        &mut c,
        Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(providers[0].id.clone()),
            target: None,
        },
    )
    .await;
    assert!(matches!(ask(&mut c, models(Some(registered.id))).await,
        Response::Models { model_labels, provider: Some(_), .. } if model_labels.is_empty()));
}

#[tokio::test]
async fn provider_1m_selection_survives_reopen_and_rejects_removed_capabilities_on_each_host() {
    use continue_protocol::{ProviderSnapshot, TurnProvider};
    let snapshot: ProviderSnapshot = serde_json::from_value(serde_json::json!({
        "provider":{
            "id":"context-provider","name":"Context modes","protocol":"anthropic_messages",
            "base_url":"https://example.test","model":"gateway/model","models":["small"],
            "models_1m":["gateway/model"],"auth":"api_key","has_credential":true,"revision":"r1"
        },
        "credential":"fixture-private-key"
    }))
    .unwrap();
    let inherited = [
        ("CLAUDE_CODE_DISABLE_1M_CONTEXT", std::ffi::OsStr::new("1")),
        (
            "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
            std::ffi::OsStr::new("250000"),
        ),
    ];
    let hosts = [
        Host::start_with_environment(&inherited).await,
        Host::start_with_environment(&inherited).await,
    ];
    for host in &hosts {
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = session(&mut client, root.path()).await;
        let Response::Events { session: saved, .. } = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!()
        };
        let Response::Models {
            models,
            model_variants: Some(variants),
            ..
        } = ask(
            &mut client,
            Request::ModelsForProvider {
                environment: Default::default(),
                agent: "claude".into(),
                model: Some("gateway/model[1m]".into()),
                project_id: Some(saved.project_id),
                provider: Some(snapshot.provider.clone()),
            },
        )
        .await
        else {
            panic!()
        };
        assert!(models.contains(&"gateway/model[1m]".into()));
        assert_eq!(variants["gateway/model"][0].label, "默认");
        assert_eq!(variants["gateway/model"][0].context_window, Some(200_000.0));
        let send =
            |request_id: &str, model: &str, snapshot: ProviderSnapshot| Request::SendQueued {
                session_id: id.clone(),
                request_id: request_id.into(),
                text: "context-mode".into(),
                model: Some(model.into()),
                effort: None,
                permission_mode: None,
                provider: Some(TurnProvider::Snapshot(Box::new(snapshot))),
            };
        assert!(matches!(
            ask(
                &mut client,
                send("standard", "gateway/model", snapshot.clone())
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "fresh:gateway/model:200000:1")
        ));
        assert!(matches!(
            ask(
                &mut client,
                send("extended", "gateway/model[1m]", snapshot.clone())
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:gateway/model[1m]:1000000:0")
        ));
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: id.clone(),
                    only_if_idle: Some(true)
                }
            )
            .await,
            Response::Ok
        ));
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenAgentSession {
                    session_id: id.clone(),
                    provider: Some(TurnProvider::Snapshot(Box::new(snapshot.clone()))),
                }
            )
            .await,
            Response::Ok
        ));
        let Response::Events {
            session: saved,
            events: before,
            ..
        } = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!()
        };
        assert_eq!(saved.model.as_deref(), Some("gateway/model[1m]"));
        let mut removed = snapshot.clone();
        removed.provider.models_1m.clear();
        removed.provider.revision = "r2".into();
        assert!(matches!(
            ask(
                &mut client,
                send("unsupported", "gateway/model[1m]", removed.clone())
            )
            .await,
            Response::Error { .. }
        ));
        let Response::Events { events: after, .. } = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!()
        };
        assert_eq!(
            after.len(),
            before.len(),
            "rejected mode must not replay or admit a prompt"
        );
        assert!(
            matches!(ask(&mut client, Request::MessageQueue { session_id: id.clone() }).await,
            Response::MessageQueue { entries, .. } if entries.is_empty())
        );
        assert!(matches!(
            ask(&mut client, send("default", "gateway/model", removed)).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:gateway/model:250000:1")
        ));
        assert!(
            !host.directory.path().join("providers.json").exists(),
            "execution snapshots are not saved on a host"
        );
    }
}

#[tokio::test]
async fn remote_turns_use_latest_local_provider_without_persisting_snapshots() {
    use continue_client::request_with_provider;
    use continue_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol, TurnProvider};
    use tokio::sync::Mutex;
    let local_host = Host::start().await;
    let remote_host = Host::start().await;
    let local = Mutex::new(local_host.client().await);
    let remote = Mutex::new(remote_host.client().await);
    let mut draft = ProviderDraft {
        models_1m: Default::default(),
        id: None,
        name: "Per turn".into(),
        protocol: ProviderProtocol::AnthropicMessages,
        base_url: "https://example.test".into(),
        model: "first".into(),
        models: vec!["alternate".into()],
        model_labels: Default::default(),
        auth: ProviderAuth::ApiKey,
        credential: Some("fixture-private-key".into()),
    };
    let saved = local
        .lock()
        .await
        .request(Request::SaveProvider {
            provider: draft.clone(),
        })
        .await
        .unwrap();
    let id = match saved {
        Response::Providers { providers, .. } => providers[0].id.clone(),
        other => panic!("{other:?}"),
    };
    let bind = |provider_id| Request::BindHostAgentProvider {
        host_id: "remote-fixture".into(),
        agent: "claude".into(),
        provider_id,
    };
    assert!(
        matches!(local.lock().await.request(bind(Some(id.clone()))).await.unwrap(), Response::Providers { bindings, .. } if bindings[0].provider_id == id)
    );
    // Binding is local: no contact with or configuration file on the remote host.
    assert!(!remote_host.directory.path().join("providers.json").exists());
    let models = || Request::Models {
        agent: "claude".into(),
        model: None,
        project_id: None,
        provider_selection: None,
    };
    let result = request_with_provider(&local, &remote, "remote-fixture".into(), models())
        .await
        .unwrap();
    assert!(matches!(result, Response::Models { models, .. } if models == ["first", "alternate"]));
    let mut observer = remote_host.client().await;
    let project = tempfile::tempdir().unwrap();
    let sid = session(&mut observer, project.path()).await;
    let send = |request_id: &str, text: &str| Request::Send {
        permission_mode: Some("plan".into()),
        provider: None,
        session_id: sid.clone(),
        request_id: request_id.into(),
        text: text.into(),
        model: None,
        effort: None,
    };
    let snapshot = match local
        .lock()
        .await
        .request(Request::ExportHostAgentProvider {
            host_id: "remote-fixture".into(),
            agent: "claude".into(),
        })
        .await
        .unwrap()
    {
        Response::ProviderSnapshot {
            snapshot: Some(snapshot),
            ..
        } => snapshot,
        other => panic!("{other:?}"),
    };
    let result = request_with_provider(
        &local,
        &remote,
        "remote-fixture".into(),
        send("first-turn", "provider"),
    )
    .await
    .unwrap();
    assert!(matches!(result, Response::Accepted { duplicate: false }));
    // Losing the initiating transport does not kill the server-owned turn.
    drop(remote);
    let events = wait(&mut observer, &sid, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "fresh:first:api_key"))
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("fixture-private-key")
    );
    let remote = Mutex::new(remote_host.client().await);
    assert!(matches!(
        request_with_provider(
            &local,
            &remote,
            "remote-fixture".into(),
            send("first-turn", "provider")
        )
        .await
        .unwrap(),
        Response::Accepted { duplicate: true }
    ));

    draft.id = Some(id.clone());
    draft.model = "second".into();
    draft.credential = None;
    local
        .lock()
        .await
        .request(Request::SaveProvider { provider: draft })
        .await
        .unwrap();
    // A reused request ID cannot silently acquire the updated provider snapshot.
    assert!(matches!(
        request_with_provider(
            &local,
            &remote,
            "remote-fixture".into(),
            send("first-turn", "provider")
        )
        .await
        .unwrap(),
        Response::Error { .. }
    ));
    let original = Request::Send {
        permission_mode: Some("plan".into()),
        provider: Some(TurnProvider::Snapshot(Box::new(snapshot.clone()))),
        session_id: sid.clone(),
        request_id: "first-turn".into(),
        text: "provider".into(),
        model: None,
        effort: None,
    };
    assert!(matches!(
        remote.lock().await.request(original).await.unwrap(),
        Response::Accepted { duplicate: true }
    ));
    let mut changed = snapshot;
    changed.credential = "different-secret-same-revision".into();
    assert!(matches!(
        remote
            .lock()
            .await
            .request(Request::Send {
                permission_mode: Some("plan".into()),
                provider: Some(TurnProvider::Snapshot(Box::new(changed))),
                session_id: sid.clone(),
                request_id: "first-turn".into(),
                text: "provider".into(),
                model: None,
                effort: None
            })
            .await
            .unwrap(),
        Response::Error { .. }
    ));
    assert!(
        matches!(request_with_provider(&local, &remote, "remote-fixture".into(), models()).await.unwrap(), Response::Models { default_model: Some(model), .. } if model == "second")
    );
    assert!(matches!(
        request_with_provider(
            &local,
            &remote,
            "remote-fixture".into(),
            send("second-turn", "provider")
        )
        .await
        .unwrap(),
        Response::Accepted { duplicate: false }
    ));
    assert!(
        wait(&mut observer, &sid, Status::Completed)
            .await
            .iter()
            .any(
                |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:second:api_key")
            )
    );

    assert!(
        matches!(local.lock().await.request(bind(None)).await.unwrap(), Response::Providers { bindings, .. } if bindings.is_empty())
    );
    assert!(matches!(
        request_with_provider(&local, &remote, "remote-fixture".into(), models())
            .await
            .unwrap(),
        Response::Models { provider: None, .. }
    ));
    assert!(matches!(
        request_with_provider(
            &local,
            &remote,
            "remote-fixture".into(),
            send("cli-turn", "model")
        )
        .await
        .unwrap(),
        Response::Accepted { duplicate: false }
    ));
    assert!(
        wait(&mut observer, &sid, Status::Completed)
            .await
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "resumed:default"))
    );
    assert!(
        matches!(remote.lock().await.request(Request::Providers).await.unwrap(), Response::Providers { providers, bindings } if providers.is_empty() && bindings.is_empty())
    );
    assert!(!remote_host.directory.path().join("providers.json").exists());
    for entry in std::fs::read_dir(remote_host.directory.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(path).unwrap();
            assert!(
                !bytes
                    .windows(b"fixture-private-key".len())
                    .any(|w| w == b"fixture-private-key")
            );
        }
    }
    // An old remote binding must not silently become CLI defaults on upgrade.
    let legacy = remote
        .lock()
        .await
        .request(Request::SaveProvider {
            provider: ProviderDraft {
                models_1m: Default::default(),
                id: None,
                name: "Legacy remote".into(),
                protocol: ProviderProtocol::AnthropicMessages,
                base_url: "https://example.test".into(),
                model: "legacy".into(),
                models: vec![],
                model_labels: Default::default(),
                auth: ProviderAuth::ApiKey,
                credential: Some("legacy-secret".into()),
            },
        })
        .await
        .unwrap();
    let legacy_id = match legacy {
        Response::Providers { providers, .. } => providers[0].id.clone(),
        other => panic!("{other:?}"),
    };
    remote
        .lock()
        .await
        .request(Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(legacy_id),
            target: None,
        })
        .await
        .unwrap();
    local
        .lock()
        .await
        .request(Request::ForgetHostProviders {
            host_id: "remote-fixture".into(),
        })
        .await
        .unwrap();
    let error = request_with_provider(&local, &remote, "remote-fixture".into(), models())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("旧 Provider 关联"));
    assert!(
        request_with_provider(
            &local,
            &remote,
            "remote-fixture".into(),
            send("blocked-upgrade", "model")
        )
        .await
        .is_err()
    );
    local.lock().await.request(bind(None)).await.unwrap();
    assert!(matches!(
        request_with_provider(&local, &remote, "remote-fixture".into(), models())
            .await
            .unwrap(),
        Response::Models { provider: None, .. }
    ));
}

#[tokio::test]
async fn claude_crash_reaps_owned_group_preserves_failure_and_allows_direct_continuation() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;
    send(
        &mut client,
        &id,
        "crash-with-detached-shell",
        "background-detached-crash",
    )
    .await;
    wait(&mut client, &id, Status::Failed).await;
    let pid = Pid::from_raw(
        std::fs::read_to_string(project.path().join("crashed-background-pid"))
            .unwrap()
            .parse()
            .unwrap(),
    );
    assert!(
        process_is_running(pid),
        "detached fixture must survive the native crash"
    );

    let Response::Session { session: crashed } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session");
    };
    let close_id = crashed
        .agent_close_pending
        .expect("detached child without native drain must retain unconfirmed background evidence");

    let resource = continue_protocol::lifecycle::Resource::AgentSession(id.clone());
    let server_id = client.server_id().to_owned();
    client
        .claim_resources("app".into(), vec![resource.clone()])
        .await
        .unwrap();

    // Continuing the conversation works directly without manual close confirmation,
    // while keeping background-write uncertainty fenced on the resumed turn, Undo,
    // Archive, and Quit.
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: id.clone(),
                request_id: "crash-with-detached-shell".into(),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None,
            }
        )
        .await,
        Response::Ok
    ));
    send(&mut client, &id, "resume-after-crash", "hello").await;
    wait(&mut client, &id, Status::Completed).await;

    let Response::LastTurnChanges {
        changes: Some(resumed_changes),
    } = ask(
        &mut client,
        Request::LastTurnChanges {
            session_id: id.clone(),
            offset: None,
            path: None,
        },
    )
    .await
    else {
        panic!("last turn changes");
    };
    assert_eq!(resumed_changes.request_id, "resume-after-crash");
    assert!(
        resumed_changes.background_pending,
        "turn executed while detached writer was unconfirmed must record background_pending"
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: id.clone(),
                request_id: "resume-after-crash".into(),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::ArchiveSession {
                session_id: id.clone(),
                archived: true,
            }
        )
        .await,
        Response::Error { .. }
    ));
    let mut quit_client = host.client().await;
    assert!(
        quit_client
            .close_owned_resources(server_id.clone(), "app".into(), vec![resource.clone()])
            .await
            .is_err(),
        "Quit must stay fenced while detached background writer is unconfirmed"
    );

    kill(pid, Signal::SIGTERM).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_is_running(pid) {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: id.clone(),
                close_id,
            }
        )
        .await,
        Response::Session { session } if session.agent_close_pending.is_none()
    ));
    // Even after confirming closure, the turn that ran concurrently with the
    // unconfirmed detached process keeps its background_pending fence.
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: id.clone(),
                request_id: "resume-after-crash".into(),
            }
        )
        .await,
        Response::Error { .. }
    ));
    quit_client
        .close_owned_resources(server_id, "app".into(), vec![resource])
        .await
        .unwrap();
}

#[tokio::test]
async fn agent_commands_discovery_dispatch_resume_and_unsupported_are_native() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, folder.path()).await;
    let response = ask(
        &mut client,
        Request::AgentCommands {
            agent: "claude".into(),
            project_id: project_id.clone(),
            provider: None,
            provider_selection: None,
        },
    )
    .await;
    match response {
        Response::AgentCommands { commands } => {
            assert_eq!(commands.len(), 3);
            assert_eq!(commands[0].name, "compact");
            assert_eq!(commands[0].argument_hint, "[instructions]");
            assert_eq!(
                commands[1].description,
                folder.path().file_name().unwrap().to_str().unwrap()
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(ask(&mut client, Request::Sessions { project_id: project_id.clone() }).await, Response::Sessions { sessions } if sessions.is_empty())
    );
    for (agent, project) in [("unknown", project_id.as_str()), ("claude", "missing")] {
        assert!(matches!(
            ask(
                &mut client,
                Request::AgentCommands {
                    agent: agent.into(),
                    project_id: project.into(),
                    provider: None,
                    provider_selection: None,
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    let id = session(&mut client, folder.path()).await;
    assert!(matches!(
        send(
            &mut client,
            &id,
            "first-command",
            "/project:check 中文 参数"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|event| matches!(&event.event, EventKind::Text { text } if text == "fresh:/project:check 中文 参数")));
    assert!(matches!(
        send(
            &mut client,
            &id,
            "first-command",
            "/project:check 中文 参数"
        )
        .await,
        Response::Accepted { duplicate: true }
    ));
    send(&mut client, &id, "second-command", "/compact 保留关键内容").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|event| matches!(&event.event, EventKind::Text { text } if text == "resumed:/compact 保留关键内容")));
    send(&mut client, &id, "unknown-command", "/not-supported").await;
    let events = wait(&mut client, &id, Status::Failed).await;
    assert!(events.iter().any(|event| matches!(&event.event, EventKind::State { message: Some(message), .. } if message.contains("不支持命令"))));
    assert!(!events.iter().any(
        |event| matches!(&event.event, EventKind::Text { text } if text.contains("not-supported"))
    ));
}

#[tokio::test]
async fn native_child_transcript_is_cached_without_reopening_an_agent_or_replaying_a_prompt() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_CHILD_NATIVE_FILE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let native_directory = tempfile::tempdir().unwrap();
    let provider = continue_protocol::TurnProvider::Configured {
        provider: None,
        environment: continue_protocol::AgentEnvironment(std::collections::BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".into(),
            native_directory.path().to_string_lossy().into(),
        )])),
    };
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                session_id: id.clone(),
                request_id: "native-child-process".into(),
                text: "subagent-process".into(),
                model: None,
                effort: None,
                permission_mode: None,
                provider: Some(provider.clone()),
            }
        )
        .await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Completed).await;
    let Response::Subagents { tasks, .. } = ask(
        &mut client,
        Request::Subagents {
            session_id: id.clone(),
            offset: None,
        },
    )
    .await
    else {
        panic!("tasks")
    };
    let task = &tasks[0];
    let read = Request::SubagentTranscript {
        session_id: id.clone(),
        task_id: task.id.clone(),
    };
    // Parent completion precedes the child's notification and the native idle
    // frame. Wait for the actor's idle guard rather than assuming 300ms is enough
    // on a loaded CI runner. Never close an active fixture by overriding it.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true),
            },
        )
        .await
        {
            Response::Ok => break,
            Response::Error { message, .. } if message.contains("请确认后关闭") => {
                assert!(
                    Instant::now() < deadline,
                    "fixture did not become idle: {message}"
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            response => panic!("unexpected idle-close response: {response:?}"),
        }
    }
    let Response::SubagentTranscript { events, truncated } = ask(&mut client, read.clone()).await
    else {
        panic!("native child")
    };
    assert!(!truncated);
    assert!(events.iter().any(
        |e| matches!(&e.event, EventKind::Text { text } if text == "text only in native file")
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "native file final"))
    );
    let mut reconnected = host.client().await;
    let Response::SubagentTranscript {
        events: restored, ..
    } = ask(&mut reconnected, read).await
    else {
        panic!("cached child")
    };
    assert_eq!(events.len(), restored.len());
    // Discard only the test's history index to exercise fallback after the
    // process has closed. Its original launch fingerprint still owns the read.
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    database
        .execute("DELETE FROM subagent_history WHERE session_id=?1", [&id])
        .unwrap();
    database
        .execute(
            "DELETE FROM subagent_history_sources WHERE session_id=?1",
            [&id],
        )
        .unwrap();
    drop(database);
    let Response::SubagentHistory {
        events: history,
        source,
        incomplete,
        ..
    } = ask(
        &mut reconnected,
        Request::SubagentHistory {
            session_id: id.clone(),
            task_id: task.id.clone(),
            after: None,
            source: None,
            provider: Some(provider),
        },
    )
    .await
    else {
        panic!("native fallback")
    };
    assert_eq!(source, "native");
    assert!(!incomplete);
    assert!(history.iter().any(
        |e| matches!(&e.event, EventKind::Text { text } if text == "text only in native file")
    ));
    assert!(
        history
            .iter()
            .any(|e| matches!(&e.event, EventKind::Tool { id, .. } if id == "child-read"))
    );
    assert!(
        history
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "native file final"))
    );
    assert!(
        matches!(ask(&mut reconnected, Request::Poll { session_id: id, after: 0.0 }).await, Response::Events { session, events, .. } if session.agent_session_open == Some(false) && events.iter().filter(|e| matches!(e.event, EventKind::User { .. })).count() == 1)
    );
}

#[tokio::test]
async fn excess_child_streams_keep_parent_alive_and_preserve_complete_child_text() {
    async fn completed_history(client: &mut Client, id: &str) -> Vec<continue_protocol::Event> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let Response::History {
                session, events, ..
            } = ask(
                client,
                Request::History {
                    session_id: id.into(),
                    before: None,
                },
            )
            .await
            else {
                panic!("history response");
            };
            assert_ne!(
                session.status,
                Status::Failed,
                "fixture failed: {:?}",
                events
                    .iter()
                    .filter_map(|e| match &e.event {
                        EventKind::Notice { text } => Some(text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            );
            if session.status == Status::Completed {
                return events;
            }
            assert!(Instant::now() < deadline, "fixture did not complete");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "child-overflow", "child-stream-overflow").await;
    let events = completed_history(&mut client, &id).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "OVERFLOW_PARENT_OK"))
    );
    let Response::SubagentHistory { events, .. } = ask(
        &mut client,
        Request::SubagentHistory {
            session_id: id.clone(),
            task_id: "overflow-512".into(),
            after: None,
            source: None,
            provider: None,
        },
    )
    .await
    else {
        panic!("child history");
    };
    let text: String = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "prefixtail");
    // The same persistent native actor can accept a subsequent turn.
    send(&mut client, &id, "after-overflow", "identity").await;
    let events = completed_history(&mut client, &id).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text.contains("\"turns\": 2")))
    );
}

#[tokio::test]
async fn subagent_process_history_survives_reconnect_without_entering_parent_transcript() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "child-process", "subagent-process").await;
    let parent = wait(&mut client, &id, Status::Completed).await;
    assert!(
        !parent.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text.contains("child progress"))
        )
    );
    assert!(
        !parent
            .iter()
            .any(|e| matches!(&e.event, EventKind::Tool { name, .. } if name == "Read"))
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let task = loop {
        let Response::Subagents { tasks, .. } = ask(
            &mut client,
            Request::Subagents {
                session_id: id.clone(),
                offset: None,
            },
        )
        .await
        else {
            panic!("tasks")
        };
        if let Some(task) = tasks
            .into_iter()
            .find(|t| t.status == continue_protocol::SubagentStatus::Completed)
        {
            break task;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(task.native_id, "process-native");
    let mut reconnected = host.client().await;
    let Response::SubagentTranscript { events, truncated } = ask(
        &mut reconnected,
        Request::SubagentTranscript {
            session_id: id.clone(),
            task_id: task.id,
        },
    )
    .await
    else {
        panic!("child transcript")
    };
    assert!(!truncated);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(&e.event, EventKind::Text { text } if text == "child progress"))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(&e.event, EventKind::Tool { name, input, .. } if name == "Read" && input["file_path"] == "child.txt")));
    assert!(events.iter().any(|e| matches!(&e.event, EventKind::ToolResult { content, .. } if content == "child read output")));
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "child final"))
    );
    assert!(matches!(
        ask(
            &mut reconnected,
            Request::SubagentTranscript {
                session_id: id.clone(),
                task_id: "unrelated".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut reconnected, Request::Poll { session_id: id, after: 0.0 }).await, Response::Events { session, .. } if session.status == Status::Completed)
    );
}

#[tokio::test]
async fn permission_hidden_help_still_accepts_first_and_followup_sends() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_PERMISSION_HELP",
        std::ffi::OsStr::new("hidden"),
    )])
    .await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(&mut client, Request::AgentPermissions { agent: "claude".into() }).await,
        Response::AgentPermissions { modes } if modes.len() == 6 && modes.iter().any(|m| m.id == "manual") && modes.iter().any(|m| m.id == "bypassPermissions" && m.elevated)
    ));
    for request_id in ["first", "followup"] {
        let request = Request::Send {
            provider: None,
            session_id: id.clone(),
            request_id: request_id.into(),
            text: "permission".into(),
            model: None,
            effort: None,
            permission_mode: Some("bypassPermissions".into()),
        };
        assert!(matches!(
            ask(&mut client, request.clone()).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text.ends_with(":bypassPermissions"))
        ));
        assert!(matches!(
            ask(&mut client, request).await,
            Response::Accepted { duplicate: true }
        ));
        assert_eq!(events.iter().filter(|e| matches!(&e.event, EventKind::User { request_id: recorded, .. } if recorded == request_id)).count(), 1);
    }
}

#[tokio::test]
async fn permission_hidden_help_without_native_choices_remains_unsupported() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_PERMISSION_HELP",
        std::ffi::OsStr::new("unsupported"),
    )])
    .await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::AgentPermissions {
                agent: "claude".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                provider: None,
                session_id: id.clone(),
                request_id: "unsupported".into(),
                text: "must not send".into(),
                model: None,
                effort: None,
                permission_mode: Some("bypassPermissions".into()),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::Poll { session_id: id, after: 0.0 }).await,
        Response::Events { events, .. } if !events.iter().any(|e| matches!(e.event, EventKind::User { .. })))
    );
}

#[tokio::test]
async fn permission_discovery_launch_resume_reset_and_approval_stay_native() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    std::fs::create_dir(project.path().join(".claude")).unwrap();
    std::fs::write(
        project.path().join(".claude/settings.json"),
        r#"{"permissions":{"defaultMode":"dontAsk"}}"#,
    )
    .unwrap();
    assert!(matches!(
        ask(&mut client, Request::AgentPermissions { agent: "claude".into() }).await,
        Response::AgentPermissions { modes } if modes.len() == 5 && !modes.iter().any(|m| m.id == "auto")
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::AgentPermissions {
                agent: "unknown".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    let turn = |request_id: &str, mode: Option<&str>, text: &str| Request::Send {
        provider: None,
        session_id: id.clone(),
        request_id: request_id.into(),
        text: text.into(),
        model: None,
        effort: None,
        permission_mode: mode.map(str::to_owned),
    };
    assert!(matches!(
        ask(&mut client, turn("bad-mode", Some("auto"), "permission")).await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
        Response::Events { events, session, .. } if events.is_empty() && session.permission_mode.is_none())
    );
    for (request_id, mode, expected) in [
        ("native", None, "fresh:dontAsk"),
        ("edits", Some("acceptEdits"), "resumed:acceptEdits"),
        ("plan", Some("plan"), "resumed:plan"),
        (
            "bypass",
            Some("bypassPermissions"),
            "resumed:bypassPermissions",
        ),
        ("reset", None, "resumed:dontAsk"),
    ] {
        let request = turn(request_id, mode, "permission");
        assert!(matches!(
            ask(&mut client, request.clone()).await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &id, Status::Completed).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.event, EventKind::Text { text } if text == expected))
        );
        assert!(matches!(
            ask(&mut client, request).await,
            Response::Accepted { duplicate: true }
        ));
        assert!(matches!(
            ask(&mut client, turn(request_id, Some("default"), "permission")).await,
            Response::Error { .. }
        ));
        let mut reconnect = host.client().await;
        assert!(
            matches!(ask(&mut reconnect, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
            Response::Events { session, .. } if session.permission_mode.as_deref() == mode)
        );
    }
    // Even if an Agent asks while bypass is selected, the host never fabricates approval.
    assert!(matches!(
        ask(
            &mut client,
            turn("approval", Some("bypassPermissions"), "approve")
        )
        .await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Waiting).await;
    assert!(!project.path().join("approved.txt").exists());
    ask(
        &mut client,
        Request::Approve {
            session_id: id.clone(),
            request_id: permission(&events),
            allow: false,
        },
    )
    .await;
    wait(&mut client, &id, Status::Completed).await;
    assert!(!project.path().join("approved.txt").exists());
}

/// The App owns the catalog. No local Server/client is constructed in this flow.
#[tokio::test]
async fn app_providers_and_native_defaults_only_contact_the_selected_host() {
    use continue_client::request_with_app_provider;
    use continue_config::ProviderStore;
    use continue_protocol::{ProviderAuth, ProviderDraft, ProviderProtocol};
    use tokio::sync::Mutex;
    let app = tempfile::tempdir().unwrap();
    let first = Host::start().await;
    let second = Host::start().await;
    let draft = ProviderDraft {
        models_1m: Default::default(),
        id: None,
        name: "App-only".into(),
        protocol: ProviderProtocol::AnthropicMessages,
        base_url: "https://example.test".into(),
        model: "first".into(),
        models: vec![],
        model_labels: Default::default(),
        auth: ProviderAuth::ApiKey,
        credential: Some("fixture-private-key".into()),
    };
    let id = {
        let mut store = ProviderStore::open(app.path(), None).unwrap();
        let Response::Providers { providers, .. } = store.save(draft.clone()).unwrap() else {
            panic!()
        };
        let id = providers[0].id.clone();
        // A broken/offline local host's explicit Provider must not affect either remote default.
        store.bind("local", "claude", Some(id.clone())).unwrap();
        id
    };
    let app_path = app.path();
    let models = || Request::Models {
        agent: "claude".into(),
        model: None,
        project_id: None,
        provider_selection: None,
    };
    for (host, host_id, name) in [
        (&first, "first-host", "First native"),
        (&second, "second-host", "Second native"),
    ] {
        let config = host.directory.path().join("claude-config");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(
            config.join("settings.json"),
            serde_json::json!({"env": {"ANTHROPIC_DEFAULT_SONNET_MODEL": "native-id", "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": name}}).to_string(),
        )
        .unwrap();
        let target = Mutex::new(host.client().await);
        let response = request_with_app_provider(&target, models(), |agent| async move {
            ProviderStore::open(app_path, None)?.snapshot_for_host(host_id, &agent)
        })
        .await
        .unwrap();
        assert!(
            matches!(response, Response::Models { provider: None, model_labels, .. } if model_labels.get("sonnet").map(String::as_str) == Some(name))
        );
    }
    // Kill one environment entirely; the other still supports native and custom turns.
    drop(first);
    let target = Mutex::new(second.client().await);
    let resolve = |agent: String| async move {
        ProviderStore::open(app_path, None)?.snapshot_for_host("second-host", &agent)
    };
    let mut observer = second.client().await;
    let project = tempfile::tempdir().unwrap();
    let sid = session(&mut observer, project.path()).await;
    let send = |request_id: &str, text: &str| Request::Send {
        session_id: sid.clone(),
        request_id: request_id.into(),
        text: text.into(),
        model: None,
        effort: None,
        permission_mode: None,
        provider: None,
    };
    assert!(matches!(
        request_with_app_provider(&target, send("native", "model"), resolve)
            .await
            .unwrap(),
        Response::Accepted { .. }
    ));
    assert!(
        wait(&mut observer, &sid, Status::Completed)
            .await
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "fresh:cli-config"))
    );
    ProviderStore::open(app.path(), None)
        .unwrap()
        .bind("second-host", "claude", Some(id.clone()))
        .unwrap();
    assert!(
        matches!(request_with_app_provider(&target, models(), resolve).await.unwrap(), Response::Models { default_model: Some(model), .. } if model == "first")
    );
    assert!(matches!(
        request_with_app_provider(&target, send("custom", "provider"), resolve)
            .await
            .unwrap(),
        Response::Accepted { .. }
    ));
    let events = wait(&mut observer, &sid, Status::Completed).await;
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:first:api_key")
        )
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("fixture-private-key")
    );
    // An App edit is used for the next turn, including after reconnect.
    let mut edit = draft.clone();
    edit.id = Some(id);
    edit.model = "second".into();
    edit.credential = None;
    ProviderStore::open(app.path(), None)
        .unwrap()
        .save(edit)
        .unwrap();
    let target = Mutex::new(second.client().await);
    assert!(matches!(
        request_with_app_provider(&target, send("updated", "provider"), resolve)
            .await
            .unwrap(),
        Response::Accepted { .. }
    ));
    assert!(
        wait(&mut observer, &sid, Status::Completed)
            .await
            .iter()
            .any(
                |e| matches!(&e.event, EventKind::Text { text } if text == "resumed:second:api_key")
            )
    );
    assert!(!second.directory.path().join("providers.json").exists());
    // A failed config read must not silently fall back or submit the request.
    assert!(
        request_with_app_provider(&target, send("not-sent", "model"), |_| async {
            anyhow::bail!("App config invalid")
        })
        .await
        .is_err()
    );
    let Response::Session { session: before } = observer
        .request(Request::Session {
            session_id: sid.clone(),
        })
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(before.status, Status::Completed);
    // Explicit CLI defaults also bypass a stale legacy binding on the target.
    let Response::Providers { providers, .. } = observer
        .request(Request::SaveProvider { provider: draft })
        .await
        .unwrap()
    else {
        panic!()
    };
    observer
        .request(Request::BindAgentProvider {
            agent: "claude".into(),
            provider_id: Some(providers[0].id.clone()),
            target: None,
        })
        .await
        .unwrap();
    ProviderStore::open(app.path(), None)
        .unwrap()
        .bind("second-host", "claude", None)
        .unwrap();
    assert!(
        matches!(request_with_app_provider(&target, models(), resolve).await.unwrap(), Response::Models { provider: None, model_labels, .. } if model_labels.get("sonnet").map(String::as_str) == Some("Second native"))
    );
    assert!(matches!(
        request_with_app_provider(&target, send("native-again", "model"), resolve)
            .await
            .unwrap(),
        Response::Accepted { .. }
    ));
    assert!(
        wait(&mut observer, &sid, Status::Completed)
            .await
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "resumed:default"))
    );
}

#[tokio::test]
async fn usage_snapshot_survives_bridge_reconnect_without_billing_inflation() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        send(&mut client, &id, "usage-request", "usage").await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(events.iter().any(|e| matches!(
        e.event,
        EventKind::Progress {
            phase: continue_protocol::ExecutionPhase::Thinking
        }
    )));
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private fixture reasoning")
    );
    let latest = events
        .iter()
        .rev()
        .find(|e| matches!(e.event, EventKind::Usage { .. }))
        .unwrap();
    assert!(
        matches!(&latest.event,EventKind::Usage {context:Some(c),totals:Some(t)} if c.used_tokens == 1000.0 && c.window_tokens == Some(200000.0) && t.input_tokens == Some(200.0) && t.cache_read_tokens == Some(1200.0))
    );
    drop(client);
    assert_usage_replayed_after_title_notice(&host, project.path(), &id, &events).await;
}

#[tokio::test]
async fn usage_alias_capacity_is_persisted_and_replayed() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                session_id: id.clone(),
                request_id: "usage-alias-request".into(),
                text: "usage-alias".into(),
                model: Some("relay/seed-0812".into()),
                provider: Some(continue_protocol::TurnProvider::Snapshot(
                    serde_json::from_value(serde_json::json!({
                        "provider": {
                            "id": "usage-provider", "name": "Usage fixture",
                            "protocol": "anthropic_messages", "base_url": "https://example.test",
                            "model": "relay/seed-0812", "models": [], "model_labels": {},
                            "auth": "bearer", "has_credential": true, "revision": "fixture"
                        },
                        "credential": "fixture-only-key"
                    }))
                    .unwrap()
                )),
                effort: None,
                permission_mode: None,
            }
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    let latest = events
        .iter()
        .rev()
        .find(|e| matches!(e.event, EventKind::Usage { .. }))
        .unwrap();
    assert!(
        matches!(&latest.event, EventKind::Usage {context:Some(c),..} if c.model == "model_api/experimental_0812" && c.used_tokens == 69692.0 && c.window_tokens == Some(200000.0))
    );
    drop(client);
    assert_usage_replayed_after_title_notice(&host, project.path(), &id, &events).await;
}

#[tokio::test]
async fn persistent_sessions_survive_turns_transport_and_interrupt_until_explicit_close() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let other_project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let other = session(&mut client, other_project.path()).await;
    for id in [&id, &other] {
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenAgentSession {
                    session_id: id.clone(),
                    provider: None
                }
            )
            .await,
            Response::Ok
        ));
        assert!(
            matches!(ask(&mut client, Request::Poll { session_id: id.clone(), after: 0.0 }).await, Response::Events { session, events, .. } if session.status == Status::Ready && events.is_empty() && session.agent_session_open == Some(true))
        );
    }
    let pid = agent_pid(project.path());
    let other_pid = agent_pid(other_project.path());
    send(&mut client, &id, "background", "background").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    let background = events
        .iter()
        .find_map(|e| {
            if let EventKind::Text { text } = &e.event {
                text.strip_prefix("background:")
                    .and_then(|s| s.parse::<i32>().ok())
            } else {
                None
            }
        })
        .unwrap();
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(
        matches!(ask(&mut client, Request::Poll { session_id: id.clone(), after: 0.0 }).await, Response::Events { session, .. } if session.agent_session_open == Some(true) && session.agent_session_busy == Some(true))
    );
    assert!(
        matches!(ask(&mut client, Request::CloseAgentSession { session_id: id.clone(), only_if_idle: Some(true) }).await, Response::Error { message, .. } if message.contains("确认后关闭"))
    );
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    drop(client);
    let mut client = host.client().await;
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Ok
    ));
    send(&mut client, &id, "identity", "identity").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    let identity: serde_json::Value = events
        .iter()
        .rev()
        .find_map(|e| {
            if let EventKind::Text { text } = &e.event {
                serde_json::from_str(text).ok()
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(identity["pid"], pid);
    assert_eq!(identity["turns"], 2);
    assert_eq!(identity["background_pid"], background);
    assert!(matches!(
        send(&mut client, &id, "identity", "identity").await,
        Response::Accepted { duplicate: true }
    ));
    let result = ask(
        &mut client,
        Request::Send {
            session_id: id.clone(),
            request_id: "changed".into(),
            text: "identity".into(),
            model: Some("opus".into()),
            effort: None,
            permission_mode: None,
            provider: None,
        },
    )
    .await;
    assert!(matches!(result, Response::Error { message, .. } if message.contains("后台")));
    assert_eq!(agent_pid(project.path()), pid);
    assert!(kill(Pid::from_raw(background), None).is_ok());
    send(&mut client, &id, "hang", "hang").await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Cancel {
                session_id: id.clone()
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &id, Status::Stopped).await;
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    assert!(kill(Pid::from_raw(background), None).is_ok());
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: id.clone() }).await, Response::Session { session } if session.agent_session_open == Some(true))
    );
    send(&mut client, &id, "after-stop", "identity").await;
    wait(&mut client, &id, Status::Completed).await;
    assert_eq!(agent_pid(project.path()), pid);
    send(&mut client, &id, "pending-approval", "approve").await;
    let events = wait(&mut client, &id, Status::Waiting).await;
    let approval = events
        .iter()
        .rev()
        .find_map(|event| match &event.event {
            EventKind::Approval { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::Cancel {
                session_id: id.clone()
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &id, Status::Stopped).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: id.clone(),
                request_id: approval,
                allow: true
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(!project.path().join("approved.txt").exists());
    assert_eq!(agent_pid(project.path()), pid);
    for _ in 0..2 {
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: id.clone(),
                    only_if_idle: None
                }
            )
            .await,
            Response::Ok
        ));
    }
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: id.clone() }).await, Response::Session { session } if session.agent_session_open == Some(false))
    );
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: other.clone() }).await, Response::Session { session } if session.agent_session_open == Some(true))
    );
    assert_gone(pid).await;
    assert_gone(background).await;
    assert!(kill(Pid::from_raw(other_pid), None).is_ok());
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Ok
    ));
    assert_ne!(agent_pid(project.path()), pid);
    assert!(
        matches!(ask(&mut client, Request::Poll { session_id: id, after: 0.0 }).await, Response::Events { events, session, .. } if session.agent_session_open == Some(true) && session.native_id.is_some() && events.iter().filter(|e| matches!(e.event, EventKind::User { .. })).count() == 5)
    );
}

#[tokio::test]
async fn persistent_background_completion_delivers_autonomous_followup_without_new_prompt() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "background-report", "background-report").await;
    wait(&mut client, &id, Status::Completed).await;
    let pid = agent_pid(project.path());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = wait(&mut client, &id, Status::Completed).await;
        if events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "BACKGROUND_REPORT_OK"))
        {
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e.event, EventKind::User { .. }))
                    .count(),
                1
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "background report lost after result"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(agent_pid(project.path()), pid);
}

#[tokio::test]
async fn agent_session_projection_waits_for_initialization_and_never_persists() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("claude");
    std::fs::write(&fixture, r#"#!/usr/bin/env python3
import json,sys,time,os
if '--version' in sys.argv:
    print('fixture 1.0');sys.exit(0)
for line in sys.stdin:
    value=json.loads(line)
    open('initializing','w').close()
    if os.path.exists('fail-init'): sys.exit(1)
    time.sleep(0.4)
    print(json.dumps({'type':'control_response','response':{'subtype':'success','request_id':value['request_id'],'response':{}}}),flush=True)
    if value['request']['subtype']=='end_session': break
"#).unwrap();
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).unwrap();
    let host = Host::start_with_environment(&[("CONTINUE_CLAUDE", fixture.as_os_str())]).await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let mut opener = host.client().await;
    let target = id.clone();
    let opening = tokio::spawn(async move {
        ask(
            &mut opener,
            Request::OpenAgentSession {
                session_id: target,
                provider: None,
            },
        )
        .await
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while !project.path().join("initializing").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: id.clone() }).await, Response::Session { session } if session.agent_session_open == Some(false))
    );
    let history = tokio::time::timeout(
        Duration::from_millis(200),
        ask(
            &mut client,
            Request::History {
                session_id: id.clone(),
                before: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(
        matches!(history, Response::History { session, .. } if session.agent_session_open == Some(false))
    );
    assert!(matches!(opening.await.unwrap(), Response::Ok));
    let Response::Session { session } = ask(
        &mut client,
        Request::PinSession {
            session_id: id.clone(),
            pinned: true,
        },
    )
    .await
    else {
        panic!("missing session")
    };
    assert_eq!(session.agent_session_open, Some(true));
    assert!(
        matches!(ask(&mut client, Request::Sessions { project_id: session.project_id }).await, Response::Sessions { sessions } if sessions[0].agent_session_open == Some(true))
    );
    assert!(
        matches!(ask(&mut client, Request::PinnedSessions).await, Response::Sessions { sessions } if sessions[0].agent_session_open == Some(true))
    );
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let stored: String = database
        .query_row("SELECT data FROM sessions WHERE id=?1", [&id], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        serde_json::from_str::<serde_json::Value>(&stored)
            .unwrap()
            .get("agent_session_open")
            .is_none()
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: None
            }
        )
        .await,
        Response::Ok
    ));
    assert!(
        matches!(ask(&mut client, Request::PinnedSessions).await, Response::Sessions { sessions } if sessions[0].agent_session_open == Some(false))
    );
    std::fs::write(project.path().join("fail-init"), "").unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: None
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: id }).await, Response::Session { session } if session.agent_session_open == Some(false))
    );
}

#[tokio::test]
async fn opening_old_provider_history_resolves_model_without_replaying_prompt() {
    use continue_protocol::{Provider, ProviderSnapshot, TurnProvider};
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                provider: Some(continue_protocol::TurnProvider::Cli),
                session_id: id.clone(),
                request_id: "old-alias".into(),
                text: "identity".into(),
                model: Some("opus".into()),
                effort: None,
                permission_mode: None,
            }
        )
        .await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Completed).await;
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: Some(true),
        },
    )
    .await;
    let provider: Provider = serde_json::from_value(serde_json::json!({
        "id":"dev", "name":"Dev", "protocol":"anthropic_messages", "base_url":"http://localhost:8000", "model":"real-id", "models":["other-id"], "model_labels":{}, "auth":"none", "has_credential":false,
    })).unwrap();
    let snapshot = ProviderSnapshot {
        provider,
        credential: String::new(),
    };
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: id.clone(),
                provider: Some(TurnProvider::Snapshot(Box::new(snapshot)))
            }
        )
        .await,
        Response::Ok
    ));
    let Response::Events {
        session, events, ..
    } = ask(
        &mut client,
        Request::Poll {
            session_id: id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(session.agent_session_open, Some(true));
    assert_eq!(session.agent_session_busy, Some(false));
    assert_eq!(session.model.as_deref(), Some("opus"));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        1
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
}

#[tokio::test]
async fn persisted_handback_report_is_read_without_reopening_or_replaying_agent() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let id = session(&mut client, folder.path()).await;
    send(&mut client, &id, "child-request", "subagents").await;
    wait(&mut client, &id, Status::Completed).await;
    let Response::Subagents { tasks, .. } = ask(
        &mut client,
        Request::Subagents {
            session_id: id.clone(),
            offset: None,
        },
    )
    .await
    else {
        panic!()
    };
    let child = &tasks[0];
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: Some(false),
        },
    )
    .await;
    let report = "完整历史报告".repeat(1000);
    let events = vec![
        continue_protocol::Event {
            seq: 1.0,
            session_id: id.clone(),
            at: 0.0,
            event: EventKind::Tool {
                id: "handback".into(),
                name: "SubagentHandback".into(),
                input: serde_json::json!({"message":report}),
            },
            content_size: None,
        },
        continue_protocol::Event {
            seq: 2.0,
            session_id: id.clone(),
            at: 0.0,
            event: EventKind::ToolResult {
                id: "handback".into(),
                content: serde_json::json!([{"type":"text","text":"{\"success\":true}"}]),
                is_error: false,
            },
            content_size: None,
        },
    ];
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute(
        "INSERT INTO subagent_native_transcripts(session_id,task_id,data) VALUES (?1,?2,?3)",
        rusqlite::params![
            id,
            child.id,
            serde_json::to_string(&(events, true)).unwrap()
        ],
    )
    .unwrap();
    let requests: i64 = db
        .query_row("SELECT count(*) FROM requests", [], |row| row.get(0))
        .unwrap();
    drop(client);
    let mut client = host.client().await;
    let Response::SubagentTranscript { events, truncated } = ask(
        &mut client,
        Request::SubagentTranscript {
            session_id: id.clone(),
            task_id: child.id.clone(),
        },
    )
    .await
    else {
        panic!()
    };
    let output: String = events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(output, report);
    assert!(truncated && events.iter().all(|e| e.session_id == id));
    assert_eq!(
        db.query_row("SELECT count(*) FROM requests", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        requests
    );
    assert!(
        matches!(ask(&mut client,Request::Session { session_id:id }).await,Response::Session { session } if session.agent_session_open==Some(false))
    );
}

#[tokio::test]
async fn subagents_native_commands_snapshot_reconnect_and_close_share_one_protocol() {
    use continue_protocol::SubagentStatus;
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let id = session(&mut client, folder.path()).await;
    send(&mut client, &id, "child-request", "subagents").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event.event, EventKind::Subagent { .. }))
    );
    let snapshot = ask(
        &mut client,
        Request::Subagents {
            session_id: id.clone(),
            offset: None,
        },
    )
    .await;
    assert!(
        matches!(snapshot, Response::Subagents {tasks, truncated:false, next_offset: None, ..} if tasks.len()==1 && tasks[0].status == SubagentStatus::Running && tasks[0].native_id == "native-child" && tasks[0].last_tool.as_deref()==Some("Read") && tasks[0].agent_type.as_deref()==Some("Explore"))
    );
    drop(client);
    let mut client = host.client().await;
    send(&mut client, &id, "agents-command", "/agents").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.event, EventKind::User {text,..} if text=="/agents"))
    );
    assert!(
        matches!(ask(&mut client, Request::Subagents {session_id:id.clone(), offset: None}).await, Response::Subagents {tasks,..} if tasks.len()==1 && tasks[0].status==SubagentStatus::Stopped && tasks[0].summary.as_deref()==Some("Stopped by native command") && tasks[0].agent_type.as_deref()==Some("Explore"))
    );
    let another = session(&mut client, folder.path()).await;
    assert!(
        matches!(ask(&mut client, Request::Subagents {session_id:another, offset: None}).await, Response::Subagents {tasks,..} if tasks.is_empty())
    );
    send(&mut client, &id, "background-child", "background").await;
    wait(&mut client, &id, Status::Completed).await;
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: Some(false),
        },
    )
    .await;
    assert!(
        matches!(ask(&mut client, Request::Subagents {session_id:id, offset: None}).await, Response::Subagents {tasks,..} if tasks.iter().all(|task| !task.status.active()) && tasks.iter().any(|task| task.native_id=="bg-task" && task.status==SubagentStatus::Stopped))
    );

    let bg_session = session(&mut client, folder.path()).await;
    send(&mut client, &bg_session, "bg-bash", "background-detached").await;
    wait(&mut client, &bg_session, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Subagents {
                session_id: bg_session.clone(),
                offset: None,
            },
        )
        .await,
        Response::Subagents {
            tasks,
            background_tasks: Some(bg_tasks),
            ..
        } if tasks.is_empty()
            && bg_tasks.len() == 1
            && bg_tasks[0].native_id == "bg-task"
            && bg_tasks[0].status == SubagentStatus::Running
    ));
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: bg_session.clone(),
            only_if_idle: Some(false),
        },
    )
    .await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Subagents {
                session_id: bg_session,
                offset: None,
            },
        )
        .await,
        Response::Subagents {
            background_tasks: Some(bg_tasks),
            ..
        } if bg_tasks.is_empty()
    ));
}

#[tokio::test]
async fn native_stdout_large_claude_messages_preserve_outputs_reconnect_and_followups() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, root.path()).await;
    send(&mut client, &id, "large-native", "large-native-frame").await;
    wait(&mut client, &id, Status::Completed).await;
    let bytes: usize = std::fs::read_to_string(root.path().join("native-large-frame-bytes"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(bytes > 16 * 1024 * 1024);

    // Native frames and public pages are independent: reconnect, then consume
    // every normalized result across bounded pages without clipping content.
    client = host.client().await;
    let mut after = 0.0;
    let mut results = std::collections::HashMap::new();
    let mut replied = false;
    loop {
        let response = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after,
            },
        )
        .await;
        assert!(serde_json::to_vec(&response).unwrap().len() < continue_protocol::MAX_FRAME);
        let Response::Events {
            events, has_more, ..
        } = response
        else {
            panic!("{response:?}")
        };
        assert!(!has_more || !events.is_empty(), "poll cursor must advance");
        for event in events {
            assert!(event.seq > after);
            after = event.seq;
            match event.event {
                EventKind::ToolResult { id, content, .. } => {
                    assert!(results.insert(id, content).is_none());
                }
                EventKind::Text { text } if text == "LARGE_NATIVE_FRAME_OK" => replied = true,
                EventKind::Notice { text } => assert!(!text.contains("过大"), "{text}"),
                _ => {}
            }
        }
        if !has_more {
            break;
        }
    }
    assert!(replied);
    assert_eq!(results.len(), 72);
    for n in 0..72 {
        assert_eq!(
            results[&format!("large-{n}")],
            format!("payload-{n}:{}终", "x".repeat(256 * 1024))
        );
    }
    let pid = std::fs::read_to_string(root.path().join("fixture-agent-pid")).unwrap();
    send(&mut client, &id, "after-large", "identity").await;
    wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        std::fs::read_to_string(root.path().join("fixture-agent-pid")).unwrap(),
        pid
    );
    send(&mut client, &id, "cancel-after-large", "hang").await;
    wait(&mut client, &id, Status::Running).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::Cancel {
                session_id: id.clone()
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &id, Status::Stopped).await;
}

#[tokio::test]
async fn complete_child_history_recovers_every_native_page_and_long_report_without_agent_replay() {
    let host = Host::start_with_environment(&[
        ("LATTE_FIXTURE_CHILD_NATIVE_FILE", std::ffi::OsStr::new("1")),
        (
            "LATTE_FIXTURE_CHILD_HISTORY_LONG",
            std::ffi::OsStr::new("1"),
        ),
    ])
    .await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    ask(
        &mut client,
        Request::Send {
            provider: Some(continue_protocol::TurnProvider::Cli),
            session_id: id.clone(),
            request_id: "full-history".into(),
            text: "subagent-process".into(),
            model: None,
            effort: None,
            permission_mode: None,
        },
    )
    .await;
    wait(&mut client, &id, Status::Completed).await;
    // Main completion precedes the background child and its native file flush.
    // Wait for live idle evidence; a fixed sleep races large records on Linux.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let Response::Events { session, .. } = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("session status");
        };
        if session.agent_session_busy == Some(false) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "background child never became idle"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
    // Simulate a pre-upgrade daemon: only the legacy clipped snapshot exists.
    // Recovery must read the owned native file without opening an Agent.
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    database
        .execute("DELETE FROM subagent_history WHERE session_id=?1", [&id])
        .unwrap();
    database
        .execute(
            "DELETE FROM subagent_history_sources WHERE session_id=?1",
            [&id],
        )
        .unwrap();
    drop(database);
    let read = |after, source| Request::SubagentHistory {
        provider: Some(continue_protocol::TurnProvider::Cli),
        session_id: id.clone(),
        task_id: "tool:process-agent".into(),
        after,
        source,
    };
    let changed_context = Request::SubagentHistory {
        provider: None,
        session_id: id.clone(),
        task_id: "tool:process-agent".into(),
        after: None,
        source: None,
    };
    assert!(
        matches!(ask(&mut client,changed_context).await,Response::SubagentHistory{incomplete:true,source,..} if source=="legacy")
    );
    let (mut after, mut source, mut found) = (None, None, Vec::new());
    for _ in 0..30 {
        let response = ask(&mut client, read(after, source.clone())).await;
        assert!(serde_json::to_vec(&response).unwrap().len() < continue_protocol::MAX_FRAME);
        let Response::SubagentHistory {
            events,
            has_more,
            after: next,
            source_has_more,
            incomplete,
            source: new_source,
            prompt,
        } = response
        else {
            panic!("history");
        };
        assert!(!incomplete);
        assert_eq!(
            prompt.as_deref(),
            Some("Inspect the exact project changes with evidence.")
        );
        found.extend(events);
        after = next;
        source = Some(new_source);
        if !has_more && !source_has_more {
            break;
        }
    }
    assert_eq!(
        found
            .iter()
            .filter(|e| matches!(&e.event,EventKind::Tool{id,..} if id.starts_with("long-read-")))
            .count(),
        700
    );
    let expected = format!(
        "COMPLETE_NATIVE_REPORT\n{}COMPLETE_REPORT_END",
        "full-report-segment\n".repeat(70000)
    );
    assert!(
        found
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text==&expected))
    );
    assert!(found.windows(2).all(|p| p[0].seq < p[1].seq));
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
    let target = tokio::sync::Mutex::new(host.client().await);
    assert!(
        matches!(continue_client::request_with_app_provider(&target,read(Some(found[found.len()-2].seq),Some("native".into())),|_|async {Ok(None)}).await.unwrap(),Response::SubagentHistory{events,..} if events.iter().any(|e|matches!(&e.event,EventKind::Text{text} if text==&expected)))
    );
    let mut reconnected = host.client().await;
    let Response::SubagentHistory {
        events,
        has_more: false,
        incomplete: false,
        ..
    } = ask(
        &mut reconnected,
        read(Some(found[found.len() - 2].seq), Some("native".into())),
    )
    .await
    else {
        panic!("persisted report");
    };
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text==&expected))
    );
    assert!(
        matches!(ask(&mut reconnected,Request::Poll{session_id:id,after:0.0}).await,Response::Events{session,events,..} if session.agent_session_open==Some(false) && events.iter().filter(|e|matches!(e.event,EventKind::User{..})).count()==1)
    );
}

#[tokio::test]
async fn claude_stop_after_replayed_followup_interrupts_turn_without_closing_session() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_REALISTIC_EXIT_CODE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    let initial_pid = agent_pid(root.path());
    queue_send(&mut c, &id, "replayed", "native-message-replay-1").await;
    assert!(matches!(
        dispatch_queue(&mut c, &id, "replayed", false).await,
        Response::MessageQueue { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Response::Events { events, .. } = ask(
            &mut c,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("poll")
        };
        if events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "NATIVE_REPLAYED:native-message-replay-1"),
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "replayed follow-up not observed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone(),
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut c, &id, Status::Stopped).await;
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Notice { text } if text.contains("不会自动重发"))
        ),
        "interrupted turn with a forwarded follow-up must record uncertainty"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e.event,
            EventKind::State {
                status: Status::Failed | Status::Unknown,
                ..
            }
        )),
        "stopping a turn must not emit Failed or Unknown: {events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("native-interrupts")).unwrap(),
        "interrupt\n"
    );
    let Response::Session { session: current } = ask(
        &mut c,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session")
    };
    assert_eq!(current.agent_session_open, Some(true));
    assert_eq!(current.agent_close_pending, None);
    // The next turn must continue on the exact same native process.
    send(&mut c, &id, "after-stop", "identity").await;
    let events = wait(&mut c, &id, Status::Completed).await;
    let identity: serde_json::Value = events
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            EventKind::Text { text } => serde_json::from_str(text).ok(),
            _ => None,
        })
        .expect("identity response");
    assert_eq!(identity["pid"].as_i64(), Some(i64::from(initial_pid)));
}

#[tokio::test]
async fn claude_stop_with_unconsumed_followup_and_realistic_exit_one_does_not_mark_close_pending() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_REALISTIC_EXIT_CODE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "buffered", "native-message-buffered").await;
    assert!(matches!(
        dispatch_queue(&mut c, &id, "buffered", false).await,
        Response::MessageQueue { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(root.path().join("native-inputs"))
        .unwrap_or_default()
        .contains("native-message-buffered")
    {
        assert!(Instant::now() < deadline, "buffered input not read");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone(),
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut c, &id, Status::Stopped).await;
    assert!(
        events.iter().any(
            |e| matches!(&e.event, EventKind::Notice { text } if text.contains("不会自动重发"))
        )
    );
    assert!(
        !events.iter().any(|e| matches!(
            e.event,
            EventKind::State {
                status: Status::Failed | Status::Unknown,
                ..
            }
        )),
        "exit code 1 after end_session error result must confirm cleanly: {events:?}"
    );
    let Response::Session { session: current } = ask(
        &mut c,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session")
    };
    assert_eq!(current.agent_close_pending, None);
    // Subsequent turns remain usable without manual close confirmation.
    send(&mut c, &id, "next", "hello").await;
    wait(&mut c, &id, Status::Completed).await;
}

#[tokio::test]
async fn claude_close_accepts_exit_one_only_after_interrupted_turn_not_healthy_turn() {
    // 1. After an interrupted turn (is_error: true), Claude exits with status 1 on end_session.
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_REALISTIC_EXIT_CODE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone(),
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut c, &id, Status::Stopped).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true),
            }
        )
        .await,
        Response::Ok
    ));
    assert!(matches!(
        ask(&mut c, Request::Session { session_id: id }).await,
        Response::Session { session }
            if session.agent_session_open == Some(false) && session.agent_close_pending.is_none()
    ));

    // 2. After a healthy turn (is_error: false), an unexpected exit code 1 must still stay unconfirmed.
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_CLOSE_EXIT_CODE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    send(&mut c, &id, "ok", "hello").await;
    wait(&mut c, &id, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(true),
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::Session { session: closed } = ask(
        &mut c,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session");
    };
    assert_eq!(closed.agent_session_open, Some(false));
    let pending_close_id = closed
        .agent_close_pending
        .expect("unconfirmed close evidence retained");
    // Sending a new user message directly reactivates the session without manual close confirmation,
    // while retaining durable background-write evidence until confirmed.
    send(&mut c, &id, "resume-after-unconfirmed-close", "hello").await;
    wait(&mut c, &id, Status::Completed).await;
    assert!(matches!(
        ask(&mut c, Request::Session { session_id: id }).await,
        Response::Session { session }
            if session.agent_session_open == Some(true)
                && session.agent_close_pending.as_deref() == Some(pending_close_id.as_str())
    ));
    // Stopping a turn whose reset exits non-zero without a result frame never sets close_pending.
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "head", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    queue_send(&mut c, &id, "buffered", "native-message-buffered").await;
    assert!(matches!(
        dispatch_queue(&mut c, &id, "buffered", false).await,
        Response::MessageQueue { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(root.path().join("native-inputs"))
        .unwrap_or_default()
        .contains("native-message-buffered")
    {
        assert!(Instant::now() < deadline, "buffered input not read");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone(),
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut c, &id, Status::Stopped).await;
    assert!(matches!(
        ask(&mut c, Request::Session { session_id: id.clone() }).await,
        Response::Session { session } if session.agent_close_pending.is_none()
    ));
    send(&mut c, &id, "after-stop-exit-one", "hello").await;
    wait(&mut c, &id, Status::Completed).await;

    // 3. Turn 1 interrupted with error result, then Turn 2 starts on the same
    // process and closes with exit 1 without emitting a Turn 2 error result:
    // Turn 1's stale error must NEVER confirm Turn 2's abnormal exit.
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_REALISTIC_EXIT_CODE",
        std::ffi::OsStr::new("1"),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;
    let id = session(&mut c, root.path()).await;
    queue_send(&mut c, &id, "turn-1", "native-queue-head").await;
    native_queue_ready(&mut c, &id).await;
    let initial_pid = agent_pid(root.path());
    assert!(matches!(
        ask(
            &mut c,
            Request::Cancel {
                session_id: id.clone(),
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut c, &id, Status::Stopped).await;
    send(&mut c, &id, "turn-2", "hang-exit-one-without-result").await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Response::Events { events, .. } = ask(
            &mut c,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("poll")
        };
        if events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text == "HANG_NO_RESULT_STARTED"),
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "turn 2 did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(agent_pid(root.path()), initial_pid);
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: id.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::Session { session: closed } = ask(
        &mut c,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("session");
    };
    assert_eq!(closed.agent_session_open, Some(false));
    let pending_close_id = closed
        .agent_close_pending
        .expect("unconfirmed close evidence retained");
    send(&mut c, &id, "resume-turn-3", "hello").await;
    wait(&mut c, &id, Status::Completed).await;
    assert!(matches!(
        ask(&mut c, Request::Session { session_id: id }).await,
        Response::Session { session }
            if session.agent_session_open == Some(true)
                && session.agent_close_pending.as_deref() == Some(pending_close_id.as_str())
    ));
}

#[tokio::test]
async fn receipt_tracked_claude_background_tasks_gate_session_close_confirmation() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut c = host.client().await;

    // 1. Receipt-only background task with no terminal notification on end_session
    //    must keep agent_close_pending set even when end_session acks and exits 0.
    let unconfirmed_sid = session(&mut c, root.path()).await;
    send(
        &mut c,
        &unconfirmed_sid,
        "bg-1",
        "receipt-background-unconfirmed",
    )
    .await;
    wait(&mut c, &unconfirmed_sid, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::Subagents {
                session_id: unconfirmed_sid.clone(),
                offset: None,
            }
        )
        .await,
        Response::Subagents {
            background_tasks: Some(ref bg),
            ..
        } if bg.len() == 1 && bg[0].native_id == "bg-receipt"
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: unconfirmed_sid.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Session {
                session_id: unconfirmed_sid.clone(),
            }
        )
        .await,
        Response::Session { session }
            if session.agent_session_open == Some(false) && session.agent_close_pending.is_some()
    ));

    // 2. Receipt-only background task settled via <task-notification> user XML during
    //    end_session close drain confirms session close cleanly.
    let confirmed_sid = session(&mut c, root.path()).await;
    send(
        &mut c,
        &confirmed_sid,
        "bg-2",
        "receipt-background-xml-close",
    )
    .await;
    wait(&mut c, &confirmed_sid, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: confirmed_sid.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::Ok
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Session {
                session_id: confirmed_sid.clone(),
            }
        )
        .await,
        Response::Session { session }
            if session.agent_session_open == Some(false) && session.agent_close_pending.is_none()
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Subagents {
                session_id: confirmed_sid,
                offset: None,
            }
        )
        .await,
        Response::Subagents {
            background_tasks: Some(ref bg),
            ..
        } if bg.is_empty()
    ));

    // 3. Background launch arriving ONLY after end_session starts must still be
    //    registered during close drain and preserve agent_close_pending.
    let late_close_sid = session(&mut c, root.path()).await;
    send(
        &mut c,
        &late_close_sid,
        "bg-3",
        "receipt-background-late-during-close",
    )
    .await;
    wait(&mut c, &late_close_sid, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: late_close_sid.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Session {
                session_id: late_close_sid,
            }
        )
        .await,
        Response::Session { session }
            if session.agent_session_open == Some(false) && session.agent_close_pending.is_some()
    ));

    // 4. Ordinary tool_result output containing <task-notification> text during close
    //    must not spoof terminal task settlement.
    let spoof_sid = session(&mut c, root.path()).await;
    send(
        &mut c,
        &spoof_sid,
        "bg-4",
        "receipt-background-tool-log-spoof",
    )
    .await;
    wait(&mut c, &spoof_sid, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut c,
            Request::CloseAgentSession {
                session_id: spoof_sid.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut c,
            Request::Session {
                session_id: spoof_sid,
            }
        )
        .await,
        Response::Session { session }
            if session.agent_session_open == Some(false) && session.agent_close_pending.is_some()
    ));
}

#[tokio::test]
async fn idle_agent_session_releases_process_after_ttl_and_resumes_on_next_turn() {
    let host = Host::start_with_environment(&[(
        "CONTINUE_IDLE_SESSION_TTL_MS",
        std::ffi::OsStr::new("15000"),
    )])
    .await;
    let mut client = host.client().await;
    let idle_project = tempfile::tempdir().unwrap();
    let busy_project = tempfile::tempdir().unwrap();

    // A waiting session must never be evicted while awaiting approval.
    let busy_sid = session(&mut client, busy_project.path()).await;
    send(&mut client, &busy_sid, "hold-open", "approve").await;
    let _approval_id = permission(&wait(&mut client, &busy_sid, Status::Waiting).await);
    let busy_pid = agent_pid(busy_project.path());

    // An idle completed session releases its resident native process after TTL.
    let idle_sid = session(&mut client, idle_project.path()).await;
    send(&mut client, &idle_sid, "turn-1", "hello").await;
    wait(&mut client, &idle_sid, Status::Completed).await;
    let first_pid = agent_pid(idle_project.path());
    let Response::Session {
        session: after_first,
    } = ask(
        &mut client,
        Request::Session {
            session_id: idle_sid.clone(),
        },
    )
    .await
    else {
        panic!("expected session response");
    };
    assert_eq!(after_first.agent_session_open, Some(true));
    let native_id = after_first.native_id.expect("native_id must be recorded");
    let Response::ProjectAgentSessions {
        sessions: open_rows,
        ..
    } = ask(
        &mut client,
        Request::ProjectAgentSessions {
            project_id: after_first.project_id.clone(),
            after: None,
        },
    )
    .await
    else {
        panic!("expected project_agent_sessions response");
    };
    assert_eq!(open_rows.len(), 1);
    assert!(
        open_rows[0]
            .idle_ms
            .is_some_and(|idle| idle.is_finite() && (0.0..60_000.0).contains(&idle)),
        "project_agent_sessions must project server-computed idle_ms"
    );

    // Foreground conversations actively polled by the UI (including at the 10s hidden-window
    // interval) must stay open past the 15s minimum TTL floor.
    for delay_secs in [7, 9] {
        tokio::time::sleep(Duration::from_secs(delay_secs)).await;
        let Response::Events {
            session: polled, ..
        } = ask(
            &mut client,
            Request::Poll {
                session_id: idle_sid.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("expected poll response");
        };
        assert_eq!(polled.agent_session_open, Some(true));
    }
    assert!(
        kill(Pid::from_raw(first_pid), None).is_ok(),
        "actively polled foreground session must not be evicted"
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while kill(Pid::from_raw(first_pid), None).is_ok() {
        assert!(
            Instant::now() < deadline,
            "owned process {first_pid} survived idle TTL"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let session_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Session { session: current } = ask(
            &mut client,
            Request::Session {
                session_id: idle_sid.clone(),
            },
        )
        .await
        else {
            panic!("expected session response");
        };
        if current.agent_session_open == Some(false) {
            assert_eq!(current.status, Status::Completed);
            assert_eq!(current.native_id.as_deref(), Some(native_id.as_str()));
            assert!(current.agent_close_pending.is_none());
            break;
        }
        assert!(
            Instant::now() < session_deadline,
            "session remained open past idle TTL"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let Response::Sessions { sessions } = ask(
        &mut client,
        Request::Sessions {
            project_id: after_first.project_id.clone(),
        },
    )
    .await
    else {
        panic!("expected project sessions");
    };
    assert!(
        sessions
            .iter()
            .all(|s| s.agent_session_open == Some(false) && s.agent_session_busy == Some(false))
    );
    assert!(
        kill(Pid::from_raw(busy_pid), None).is_ok(),
        "waiting session process must stay alive across idle TTL"
    );

    // Subsequent input transparently resumes the same native session ID.
    assert!(matches!(
        send(&mut client, &idle_sid, "turn-2", "model").await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &idle_sid, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text == "resumed:default"))
    );
    let Response::Session {
        session: after_second,
    } = ask(
        &mut client,
        Request::Session {
            session_id: idle_sid,
        },
    )
    .await
    else {
        panic!("expected session response");
    };
    assert_eq!(after_second.native_id.as_deref(), Some(native_id.as_str()));
}
