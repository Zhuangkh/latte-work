use super::*;

async fn create(client: &mut Client, root: &Path, agent: &str) -> String {
    let Response::Project { project } = ask(
        client,
        Request::AddProject {
            path: root.to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };
    let Response::Session { session } = ask(
        client,
        Request::CreateSession {
            project_id: project.id,
            agent: agent.into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("session")
    };
    session.id
}

async fn title(client: &mut Client, id: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let current = ask(
            client,
            Request::Session {
                session_id: id.into(),
            },
        )
        .await;
        if matches!(&current, Response::Session { session } if session.title == expected && session.status == Status::Completed)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "title did not arrive: {current:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn codex_generated_title_process_uses_the_owning_environment() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = create(&mut client, root.path(), "codex").await;
    let environment = std::collections::BTreeMap::from([(
        "HTTP_PROXY".into(),
        "http://title-proxy.test:7890".into(),
    )]);
    std::fs::write(
        root.path().join("title-environment.json"),
        serde_json::to_vec(&environment).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                session_id: id.clone(),
                request_id: "title-environment".into(),
                text: "native-auto-title".into(),
                model: None,
                effort: None,
                permission_mode: None,
                provider: Some(continue_protocol::TurnProvider::Configured {
                    provider: None,
                    environment: continue_protocol::AgentEnvironment(environment)
                }),
            }
        )
        .await,
        Response::Accepted { .. }
    ));
    title(&mut client, &id, "修复附件拖入失败").await;
}

#[tokio::test]
async fn automatic_titles_all_agents_persist_without_extra_turns_or_resume_generation() {
    for agent in ["claude", "traex", "codex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = create(&mut client, root.path(), agent).await;
        assert!(matches!(
            send(&mut client, &id, "first", "native-auto-title").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &id, Status::Completed).await;
        let expected = if agent == "claude" {
            "Friendly generated title"
        } else {
            "修复附件拖入失败"
        };
        title(&mut client, &id, expected).await;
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
            panic!("poll")
        };
        assert!(!session.custom_title);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.event, EventKind::User { .. }))
                .count(),
            1
        );
        assert!(!events.iter().any(
            |e| matches!(&e.event, EventKind::Text { text } if text.contains("修复附件拖入失败"))
        ));
        let path = root.path().join(match agent {
            "claude" => "fixture-title-requests",
            "codex" => "codex-title-inputs",
            _ => "traex-title-inputs",
        });
        let requests = std::fs::read_to_string(&path).unwrap();
        assert_eq!(requests.lines().count(), 1);
        if agent == "codex" {
            let value: serde_json::Value = serde_json::from_str(&requests).unwrap();
            let context = value["description"].as_str().unwrap();
            assert!(context.starts_with("native-auto-title\n\nAssistant reply:\n"));
            assert!(context.len() > "native-auto-title\n\nAssistant reply:\n".len());
        } else if agent == "claude" {
            let context =
                std::fs::read_to_string(root.path().join("fixture-title-context")).unwrap();
            assert!(context.contains("Assistant reply:\n"));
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
        let mut reconnect = host.client().await;
        title(&mut reconnect, &id, expected).await;
        send(&mut reconnect, &id, "followup", "followup").await;
        let events = wait(&mut reconnect, &id, Status::Completed).await;
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.event, EventKind::User { .. }))
                .count(),
            2
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), requests);
        title(&mut reconnect, &id, expected).await;
    }
}

#[tokio::test]
async fn automatic_titles_app_servers_do_not_block_input_or_overwrite_manual_names() {
    for agent in ["codex", "traex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = create(&mut client, root.path(), agent).await;
        send(&mut client, &id, "first", "native-auto-title-held").await;
        wait(&mut client, &id, Status::Completed).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.path().join(format!("{agent}-title-inputs")).exists() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(
            send(&mut client, &id, "second", "followup").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &id, Status::Completed).await;
        assert!(
            matches!(ask(&mut client, Request::RenameSession { provider: None, session_id: id.clone(), title: "My name".into() }).await, Response::Session { session } if session.custom_title)
        );
        if agent == "codex" {
            let input: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(root.path().join("codex-title-inputs")).unwrap(),
            )
            .unwrap();
            gone(input["pid"].as_i64().unwrap() as i32).await;
        } else {
            std::fs::write(root.path().join("title-release"), "release").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !root.path().join("title-response").exists() {
                assert!(
                    Instant::now() < deadline,
                    "{agent}: {:?}",
                    ask(
                        &mut client,
                        Request::Poll {
                            session_id: id.clone(),
                            after: 0.0
                        }
                    )
                    .await
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        title(&mut client, &id, "My name").await;
        let events = wait(&mut client, &id, Status::Completed).await;
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.event, EventKind::User { .. }))
                .count(),
            2
        );
    }
}

async fn gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while nix::sys::signal::kill(Pid::from_raw(pid), None).is_ok() {
        assert!(Instant::now() < deadline, "title worker {pid} still alive");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn manual_names_release_both_title_permits_for_the_next_session() {
    let host = Host::start().await;
    let roots = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let mut client = host.client().await;
    let mut held = Vec::new();
    for root in &roots[..2] {
        let id = create(&mut client, root.path(), "codex").await;
        send(
            &mut client,
            &id,
            &format!("held-{id}"),
            "native-auto-title-held",
        )
        .await;
        wait(&mut client, &id, Status::Completed).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        let record = root.path().join("codex-title-inputs");
        while !record.exists() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let input: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap();
        held.push((id, input["pid"].as_i64().unwrap() as i32));
    }
    for (id, pid) in &held {
        assert!(
            matches!(ask(&mut client, Request::RenameSession { provider: None, session_id: id.clone(), title: "Manual".into() }).await, Response::Session { session } if session.custom_title)
        );
        gone(*pid).await;
    }
    let id = create(&mut client, roots[2].path(), "codex").await;
    send(&mut client, &id, "next", "native-auto-title").await;
    title(&mut client, &id, "修复附件拖入失败").await;
}

#[tokio::test]
async fn codex_titles_pin_native_provider_and_forward_selected_effort() {
    use continue_protocol::{Effort, TurnProvider};
    let host = Host::start().await;
    let mut client = host.client().await;
    for prompt in [
        "native-provider-selection-drift",
        "native-provider-endpoint-drift",
        "native-provider-openai-base-url-drift",
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut config = serde_json::json!({
            "model_provider":"first", "model":"codex-test", "model_reasoning_effort":"high",
            "developer_instructions":"NATIVE_CODEX_INSTRUCTIONS",
            "model_providers":{"first":{"name":"First","base_url":"http://localhost:8000/v1"},"second":{"name":"Second","base_url":"http://localhost:9000/v1"}},
            "notify":["side-effect"], "features":{"stable_environment_tools":true,"sleep_tool":{"enabled":true,"mode":"always_on"}}
        });
        if prompt == "native-provider-openai-base-url-drift" {
            config["model_provider"] = serde_json::json!("openai");
            config["openai_base_url"] = serde_json::json!("http://localhost:8000/v1");
            config.as_object_mut().unwrap().remove("model_providers");
        }
        std::fs::write(
            root.path().join("codex-native-config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let id = create(&mut client, root.path(), "codex").await;
        assert!(matches!(
            ask(
                &mut client,
                Request::SendQueued {
                    session_id: id.clone(),
                    request_id: format!("first-{prompt}"),
                    text: prompt.into(),
                    model: Some("codex-test".into()),
                    effort: Some(Effort::Low),
                    permission_mode: None,
                    provider: Some(TurnProvider::Cli),
                }
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &id, Status::Completed).await;
        let main: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.path().join("codex-inputs")).unwrap(),
        )
        .unwrap();
        assert_eq!(main["params"]["effort"], "low");
        if prompt.ends_with("selection-drift") {
            title(&mut client, &id, "修复附件拖入失败").await;
            let input: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(root.path().join("codex-title-inputs")).unwrap(),
            )
            .unwrap();
            assert_eq!(input["provider"], "first");
            assert_eq!(input["effort"], "low");
        } else {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let events = wait(&mut client, &id, Status::Completed).await;
                if events.iter().any(|e| matches!(&e.event, EventKind::Notice { text } if text.contains("Provider 配置已变化"))) { break; }
                assert!(Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!root.path().join("codex-title-inputs").exists());
            title(&mut client, &id, prompt).await;
        }
    }
}

#[tokio::test]
async fn native_title_refresh_preserves_redaction_before_callback_and_after_reopen() {
    use continue_protocol::{ProviderSnapshot, TurnProvider};
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = create(&mut client, root.path(), "claude").await;
    let snapshot: ProviderSnapshot = serde_json::from_value(serde_json::json!({"provider":{"id":"fixture","name":"Fixture","protocol":"anthropic_messages","base_url":"http://localhost:8000","model":"sonnet","auth":"bearer","has_credential":true},"credential":"fixture-title-private-key"})).unwrap();
    ask(
        &mut client,
        Request::SendQueued {
            session_id: id.clone(),
            request_id: "first".into(),
            text: "native-auto-title-credential".into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: Some(TurnProvider::Snapshot(Box::new(snapshot))),
        },
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.path().join("fixture-title-raw").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!root.path().join("fixture-title-response").exists());
    // Expire the shared refresh debounce while the callback is fenced out.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let response = ask(
            &mut client,
            Request::Poll {
                session_id: id.clone(),
                after: 0.0,
            },
        )
        .await;
        assert!(
            !serde_json::to_string(&response)
                .unwrap()
                .contains("fixture-title-private-key")
        );
        if matches!(response, Response::Events { session, .. } if session.title == "Fix [redacted]" && session.status == Status::Completed)
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(root.path().join("title-callback-release"), "release").unwrap();
    title(&mut client, &id, "Fix [redacted]").await;
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: Some(true),
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let mut reconnect = host.client().await;
    title(&mut reconnect, &id, "Fix [redacted]").await;
    send(&mut reconnect, &id, "resume", "followup").await;
    title(&mut reconnect, &id, "Fix [redacted]").await;
    let connection =
        rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    for table in ["sessions", "events"] {
        let data: String = connection
            .query_row(
                &format!("SELECT group_concat(data) FROM {table}"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!data.contains("fixture-title-private-key"));
    }
}

#[tokio::test]
async fn automatic_titles_app_servers_fail_without_failing_or_replaying_the_turn() {
    for agent in ["codex", "traex"] {
        for prompt in ["native-auto-title-failed", "native-auto-title-empty"] {
            let host = Host::start().await;
            let root = tempfile::tempdir().unwrap();
            let mut client = host.client().await;
            let id = create(&mut client, root.path(), agent).await;
            send(&mut client, &id, "first", prompt).await;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let events = wait(&mut client, &id, Status::Completed).await;
                if events.iter().any(
                    |e| matches!(&e.event, EventKind::Notice { text } if text.contains("自动命名")),
                ) {
                    break;
                }
                assert!(Instant::now() < deadline, "missing title failure notice");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            title(&mut client, &id, prompt).await;
            send(&mut client, &id, "second", "followup").await;
            let events = wait(&mut client, &id, Status::Completed).await;
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e.event, EventKind::User { .. }))
                    .count(),
                2
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join(format!("{agent}-title-inputs")))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
    }
}

#[tokio::test]
async fn codex_title_handles_early_completion_and_close_cancels_pending_generation() {
    for prompt in ["native-auto-title-early", "native-auto-title-held"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = create(&mut client, root.path(), "codex").await;
        send(&mut client, &id, "first", prompt).await;
        wait(&mut client, &id, Status::Completed).await;
        if prompt.ends_with("early") {
            title(&mut client, &id, "修复附件拖入失败").await;
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.path().join("codex-title-inputs").exists() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let value: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.path().join("codex-title-inputs")).unwrap(),
        )
        .unwrap();
        let pid = value["pid"].as_i64().unwrap() as i32;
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
        assert_eq!(
            nix::sys::signal::kill(Pid::from_raw(pid), None),
            Err(nix::errno::Errno::ESRCH),
            "successful close must acknowledge title worker reaping, not just request cancellation"
        );
        title(&mut client, &id, prompt).await;
    }
}

#[path = "title_prediction_records.rs"]
mod prediction_records;

// Start held predictions only on later turns of already named sessions. This
// avoids racing first-turn title generation for the two shared execution slots.
async fn held_predictions(client: &mut Client) -> Vec<(tempfile::TempDir, String, i32)> {
    let mut held = Vec::new();
    for index in 0..2 {
        let root = tempfile::tempdir().unwrap();
        let id = create(client, root.path(), "codex").await;
        let provider: continue_protocol::TurnProvider = serde_json::from_value(serde_json::json!({"kind":"snapshot","snapshot":{"provider":{"id":"title-prediction-provider","revision":"fixed","name":"Fixture","protocol":"openai_responses","base_url":"http://localhost:8000/v1","model":"custom-codex","models":[],"auth":"bearer","has_credential":true},"credential":"fixture-title-prediction-key"}})).unwrap();
        for (request, prompt) in [
            (format!("named-{index}"), "native-auto-title"),
            (format!("held-{index}"), "prediction-held"),
        ] {
            let response = ask(
                client,
                Request::Send {
                    session_id: id.clone(),
                    request_id: request,
                    text: prompt.into(),
                    model: Some("custom-codex".into()),
                    effort: None,
                    permission_mode: None,
                    provider: Some(provider.clone()),
                },
            )
            .await;
            assert!(
                matches!(response, Response::Accepted { duplicate: false }),
                "{response:?}"
            );
            title(client, &id, "修复附件拖入失败").await;
        }
        wait(client, &id, Status::Completed).await;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !root.path().join("prediction-active").exists() {
            assert!(Instant::now() < deadline, "held prediction never started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The fixture closes the held record before writing prediction-active;
        // an optional first-turn prediction may precede it in this NDJSON log.
        let pid = prediction_records::held_prediction_pid(
            &std::fs::read_to_string(root.path().join("prediction-inputs")).unwrap(),
        )
        .unwrap()
        .expect("prediction-held record");
        held.push((root, id, pid));
    }
    held
}

async fn release_predictions(held: &[(tempfile::TempDir, String, i32)]) {
    for (root, _, _) in held {
        std::fs::write(root.path().join("prediction-release"), "release").unwrap();
    }
    for (_, _, pid) in held {
        gone(*pid).await;
    }
}

async fn queued_title(client: &mut Client, root: &Path) -> String {
    let id = create(client, root, "codex").await;
    assert!(matches!(
        send(client, &id, "queued-first", "native-auto-title").await,
        Response::Accepted { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let events = wait(client, &id, Status::Completed).await;
        assert!(
            !events.iter().any(
                |e| matches!(&e.event, EventKind::Notice { text } if text.contains("自动命名"))
            ),
            "busy predictions must not permanently consume the title chance"
        );
        let Response::Session { session } = ask(
            client,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("session")
        };
        if session.title_requested {
            assert_eq!(session.title, "native-auto-title");
            assert!(
                !root.join("codex-title-inputs").exists(),
                "queued title must not send its transcript before obtaining a permit"
            );
            return id;
        }
        assert!(Instant::now() < deadline, "title once marker missing");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn codex_title_waits_for_held_predictions_then_generates_exactly_once() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let held = held_predictions(&mut client).await;
    let root = tempfile::tempdir().unwrap();
    let id = queued_title(&mut client, root.path()).await;
    release_predictions(&held).await;
    title(&mut client, &id, "修复附件拖入失败").await;
    let record = root.path().join("codex-title-inputs");
    let recorded = std::fs::read_to_string(&record).unwrap();
    assert_eq!(recorded.lines().count(), 1);
    for (held_root, held_id, _) in &held {
        title(&mut client, held_id, "修复附件拖入失败").await;
        assert_eq!(
            std::fs::read_to_string(held_root.path().join("codex-title-inputs"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
    send(&mut client, &id, "queued-followup", "followup").await;
    let events = wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        2
    );
    assert!(!events.iter().any(
        |e| matches!(&e.event, EventKind::Text { text } if text.contains("修复附件拖入失败"))
    ));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), recorded);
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
    send(&mut client, &id, "queued-resume", "followup").await;
    title(&mut client, &id, "修复附件拖入失败").await;
    assert_eq!(std::fs::read_to_string(record).unwrap(), recorded);
}

#[tokio::test]
async fn codex_queued_title_manual_rename_and_close_cancel_without_retry() {
    for rename in [true, false] {
        let host = Host::start().await;
        let mut client = host.client().await;
        let held = held_predictions(&mut client).await;
        let root = tempfile::tempdir().unwrap();
        let id = queued_title(&mut client, root.path()).await;
        let expected = if rename {
            "Manual queued title"
        } else {
            "native-auto-title"
        };
        if rename {
            assert!(
                matches!(ask(&mut client, Request::RenameSession { provider: None, session_id: id.clone(), title: expected.into() }).await, Response::Session { session } if session.custom_title)
            );
        } else {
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
        release_predictions(&held).await;
        // A new title round trips through the freed pool before checking that
        // the cancelled waiter did not run when the permits were released.
        let next_root = tempfile::tempdir().unwrap();
        let next = create(&mut client, next_root.path(), "codex").await;
        send(&mut client, &next, "next-title", "native-auto-title").await;
        title(&mut client, &next, "修复附件拖入失败").await;
        title(&mut client, &id, expected).await;
        assert!(!root.path().join("codex-title-inputs").exists());
        send(&mut client, &id, "after-cancel", "followup").await;
        title(&mut client, &id, expected).await;
        assert!(
            !root.path().join("codex-title-inputs").exists(),
            "cancel must not roll back the once marker or retry"
        );
    }
}

/// Stop the host process; the state directory stays intact for inspection.
async fn stop(host: &mut Host) {
    host.process.kill().unwrap();
    host.process.wait().unwrap();
}

/// Relaunch the host against the same state directory; the fixture env mirrors
/// `environment_e2e`'s restart pattern.
async fn relaunch(host: &mut Host) {
    host.process = Command::new(env!("CARGO_BIN_EXE_latte-continue-server"))
        .args(["serve", "--state-dir"])
        .arg(host.directory.path())
        .env("CONTINUE_AGENT_ENV", "inherit")
        .env(
            "CONTINUE_CLAUDE",
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py"),
        )
        .env(
            "CLAUDE_CONFIG_DIR",
            host.directory.path().join("claude-config"),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    // The socket file survives the killed server, so existence proves nothing;
    // probe an actual connection the way the client's connect_socket does.
    let socket = host.directory.path().join("control.sock");
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "server readiness timeout");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn title_requests_persist_across_server_restart_without_regeneration() {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = create(&mut client, root.path(), "claude").await;
    send(&mut client, &id, "first", "native-auto-title").await;
    wait(&mut client, &id, Status::Completed).await;
    title(&mut client, &id, "Friendly generated title").await;
    let requests = root.path().join("fixture-title-requests");
    let recorded = std::fs::read_to_string(&requests).unwrap();
    assert_eq!(recorded.lines().count(), 1);
    stop(&mut host).await;
    relaunch(&mut host).await;
    let mut reconnect = host.client().await;
    title(&mut reconnect, &id, "Friendly generated title").await;
    send(&mut reconnect, &id, "followup", "native-auto-title").await;
    let events = wait(&mut reconnect, &id, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, EventKind::Text { text } if text.starts_with("resumed:"))),
        "the followup must run on a resumed native session"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::User { .. }))
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap(),
        recorded,
        "a recorded request must never re-fire after a restart"
    );
    title(&mut reconnect, &id, "Friendly generated title").await;
}

#[tokio::test]
async fn legacy_sessions_without_the_flag_self_heal_exactly_once() {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = create(&mut client, root.path(), "claude").await;
    send(&mut client, &id, "first", "native-auto-title").await;
    wait(&mut client, &id, Status::Completed).await;
    title(&mut client, &id, "Friendly generated title").await;
    let requests = root.path().join("fixture-title-requests");
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap().lines().count(),
        1
    );
    // Downgrade the row to its pre-marker shape: the field absent entirely,
    // exactly as the old build serialized it, with the prefix title. The
    // prefix cohort also never earned a native ai-title record, so strip it
    // from the transcript — otherwise the refresh import would (correctly)
    // consume the chance before the followup can prove the self-heal.
    stop(&mut host).await;
    let connection =
        rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let data: String = connection
        .query_row("SELECT data FROM sessions WHERE id=?1", [&id], |row| {
            row.get(0)
        })
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&data).unwrap();
    value.as_object_mut().unwrap().remove("title_requested");
    value["title"] = serde_json::json!("native-auto-title");
    let native_store = host.directory.path().join("claude-config/projects");
    let mut transcript = None;
    for entry in std::fs::read_dir(&native_store).unwrap() {
        let candidate = entry
            .unwrap()
            .path()
            .join("11111111-1111-4111-8111-111111111111.jsonl");
        if candidate.exists() {
            transcript = Some(candidate);
        }
    }
    let transcript = transcript.expect("native transcript");
    let kept: String = std::fs::read_to_string(&transcript)
        .unwrap()
        .lines()
        // The fixture writes python-style JSON with spaces after colons, so
        // match the quoted value token rather than a whole `"type":…` pair.
        .filter(|line| !line.contains("\"ai-title\""))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&transcript, kept).unwrap();
    let updated = serde_json::to_string(&value).unwrap();
    connection
        .execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            rusqlite::params![id, updated],
        )
        .unwrap();
    drop(connection);
    relaunch(&mut host).await;
    let mut reconnect = host.client().await;
    let Response::Session { session } = ask(
        &mut reconnect,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("downgraded session")
    };
    assert!(
        !session.title_requested,
        "downgraded row must surface on the wire (title={:?})",
        session.title
    );
    send(&mut reconnect, &id, "followup", "native-auto-title").await;
    wait(&mut reconnect, &id, Status::Completed).await;
    title(&mut reconnect, &id, "Friendly generated title").await;
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap().lines().count(),
        2,
        "the legacy session self-heals with exactly one more request"
    );
    send(&mut reconnect, &id, "third", "native-auto-title").await;
    wait(&mut reconnect, &id, Status::Completed).await;
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap().lines().count(),
        2,
        "after healing, later turns stay inert"
    );
}

#[tokio::test]
async fn legacy_sessions_with_existing_ai_titles_are_never_regenerated() {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = create(&mut client, root.path(), "claude").await;
    send(&mut client, &id, "first", "native-auto-title").await;
    wait(&mut client, &id, Status::Completed).await;
    title(&mut client, &id, "Friendly generated title").await;
    let requests = root.path().join("fixture-title-requests");
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap().lines().count(),
        1
    );
    // Downgrade to the upgrade shape of a session that already earned an AI
    // title under an older build: the marker absent entirely, while the saved
    // title (and the native ai-title record) is no longer the prompt prefix.
    stop(&mut host).await;
    let connection =
        rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let data: String = connection
        .query_row("SELECT data FROM sessions WHERE id=?1", [&id], |row| {
            row.get(0)
        })
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&data).unwrap();
    value.as_object_mut().unwrap().remove("title_requested");
    let updated = serde_json::to_string(&value).unwrap();
    connection
        .execute(
            "UPDATE sessions SET data=?2 WHERE id=?1",
            rusqlite::params![id, updated],
        )
        .unwrap();
    drop(connection);
    relaunch(&mut host).await;
    let mut reconnect = host.client().await;
    title(&mut reconnect, &id, "Friendly generated title").await;
    send(&mut reconnect, &id, "followup", "native-auto-title").await;
    wait(&mut reconnect, &id, Status::Completed).await;
    title(&mut reconnect, &id, "Friendly generated title").await;
    assert_eq!(
        std::fs::read_to_string(&requests).unwrap().lines().count(),
        1,
        "an existing AI title consumes the generation chance; the request must not re-fire"
    );
}

#[tokio::test]
async fn side_chats_generate_first_turn_titles_once_without_renaming_parents() {
    for agent in ["claude", "codex", "traex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let parent_id = create(&mut client, root.path(), agent).await;
        assert!(matches!(
            send(&mut client, &parent_id, "parent-first", "native-auto-title").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &parent_id, Status::Completed).await;
        let parent_expected = if agent == "claude" {
            "Friendly generated title"
        } else {
            "修复附件拖入失败"
        };
        // Keep the parent on an auto-generated title (`!custom_title`, including
        // Claude's native `ai-title` JSONL entry copied on `--fork-session`) so a
        // side-chat title leak or inherited-title suppression would fail this test.
        title(&mut client, &parent_id, parent_expected).await;
        let Response::Session {
            session: parent_before,
        } = ask(
            &mut client,
            Request::Session {
                session_id: parent_id.clone(),
            },
        )
        .await
        else {
            panic!("parent before side chat")
        };
        assert!(!parent_before.custom_title);

        let Response::Session { session: side } = ask(
            &mut client,
            Request::OpenSideChat {
                session_id: parent_id.clone(),
                side_id: None,
            },
        )
        .await
        else {
            panic!("open side chat")
        };
        assert_eq!(side.title, "侧边聊天");
        assert!(!side.title_requested);

        assert!(matches!(
            send(
                &mut client,
                &side.id,
                "side-first",
                "native-auto-title-side"
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &side.id, Status::Completed).await;
        let expected = "Side generated title";
        title(&mut client, &side.id, expected).await;

        let Response::Session {
            session: updated_side,
        } = ask(
            &mut client,
            Request::Session {
                session_id: side.id.clone(),
            },
        )
        .await
        else {
            panic!("side session")
        };
        assert!(updated_side.title_requested);
        assert!(!updated_side.custom_title);

        let Response::SideChatHistory { sessions, .. } = ask(
            &mut client,
            Request::SideChatHistory {
                session_id: parent_id.clone(),
                before: None,
            },
        )
        .await
        else {
            panic!("side chat history")
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, expected);

        let Response::Session {
            session: parent_after,
        } = ask(
            &mut client,
            Request::Session {
                session_id: parent_id.clone(),
            },
        )
        .await
        else {
            panic!("parent session")
        };
        assert_eq!(parent_after.title, parent_expected);
        assert!(!parent_after.custom_title);

        let path = root.path().join(match agent {
            "claude" => "fixture-title-requests",
            "codex" => "codex-title-inputs",
            _ => "traex-title-inputs",
        });
        let requests_after_first = std::fs::read_to_string(&path).unwrap();

        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(true),
                }
            )
            .await,
            Response::Ok
        ));
        assert!(matches!(
            send(
                &mut client,
                &side.id,
                "side-second",
                "native-auto-title-side"
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &side.id, Status::Completed).await;
        // Deterministic barrier: closing the session awaits/drains any auxiliary
        // title jobs on `side` before returning `Response::Ok`.
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(false),
                }
            )
            .await,
            Response::Ok
        ));
        title(&mut client, &side.id, expected).await;
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            requests_after_first
        );
    }
}

#[tokio::test]
async fn side_chats_never_inherit_manual_parent_titles_and_support_manual_rename_open_or_closed() {
    for agent in ["claude", "codex", "traex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let parent_id = create(&mut client, root.path(), agent).await;
        assert!(matches!(
            send(&mut client, &parent_id, "parent-first", "hello").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &parent_id, Status::Completed).await;
        assert!(matches!(
            ask(
                &mut client,
                Request::RenameSession {
                    session_id: parent_id.clone(),
                    title: "Parent manual title".into(),
                    provider: None,
                },
            )
            .await,
            Response::Session { session } if session.title == "Parent manual title" && session.custom_title
        ));

        // Side chat 1: forks from a manually named parent and derives its own first-turn title.
        let Response::Session { session: side_one } = ask(
            &mut client,
            Request::OpenSideChat {
                session_id: parent_id.clone(),
                side_id: None,
            },
        )
        .await
        else {
            panic!("open side chat 1")
        };
        assert_eq!(side_one.title, "侧边聊天");
        assert!(!side_one.custom_title);

        assert!(matches!(
            send(
                &mut client,
                &side_one.id,
                "side-one-first",
                "> 父对话摘录\n\nnative-auto-title-side"
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &side_one.id, Status::Completed).await;
        title(&mut client, &side_one.id, "Side generated title").await;

        // Even after refresh debounce expires, forked parent `.jsonl` metadata never leaks into the side chat.
        if agent == "claude" {
            tokio::time::sleep(Duration::from_millis(2100)).await;
        }
        let Response::Events {
            session: polled_side_one,
            ..
        } = ask(
            &mut client,
            Request::Poll {
                session_id: side_one.id.clone(),
                after: 0.0,
            },
        )
        .await
        else {
            panic!("poll side 1")
        };
        assert_eq!(polled_side_one.title, "Side generated title");
        assert!(!polled_side_one.custom_title);

        // Live manual rename on open side chat 1.
        assert!(matches!(
            ask(
                &mut client,
                Request::RenameSession {
                    session_id: side_one.id.clone(),
                    title: "Open side manual title".into(),
                    provider: None,
                },
            )
            .await,
            Response::Session { session } if session.title == "Open side manual title" && session.custom_title
        ));

        // Close side chat 1 and rename it again while closed.
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side_one.id.clone(),
                    only_if_idle: Some(true),
                },
            )
            .await,
            Response::Ok
        ));
        assert!(matches!(
            ask(
                &mut client,
                Request::RenameSession {
                    session_id: side_one.id.clone(),
                    title: "Closed side manual title".into(),
                    provider: None,
                },
            )
            .await,
            Response::Session { session }
                if session.title == "Closed side manual title"
                    && session.custom_title
                    && session.agent_session_open == Some(false)
        ));

        // Resuming side chat 1 for another turn keeps the manual title.
        assert!(matches!(
            send(&mut client, &side_one.id, "side-one-second", "followup").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &side_one.id, Status::Completed).await;
        title(&mut client, &side_one.id, "Closed side manual title").await;

        // Side chat 2: manual rename before first turn suppresses prompt-prefix and auto-title overwrite.
        let side_two_id = uuid::Uuid::new_v4().to_string();
        let Response::Session { session: side_two } = ask(
            &mut client,
            Request::OpenSideChat {
                session_id: parent_id.clone(),
                side_id: Some(side_two_id),
            },
        )
        .await
        else {
            panic!("open side chat 2")
        };
        assert!(matches!(
            ask(
                &mut client,
                Request::RenameSession {
                    session_id: side_two.id.clone(),
                    title: "Pre-turn side manual title".into(),
                    provider: None,
                },
            )
            .await,
            Response::Session { session } if session.title == "Pre-turn side manual title" && session.custom_title
        ));
        assert!(matches!(
            send(
                &mut client,
                &side_two.id,
                "side-two-first",
                "native-auto-title-side"
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &side_two.id, Status::Completed).await;
        title(&mut client, &side_two.id, "Pre-turn side manual title").await;

        let Response::SideChatHistory { sessions, .. } = ask(
            &mut client,
            Request::SideChatHistory {
                session_id: parent_id.clone(),
                before: None,
            },
        )
        .await
        else {
            panic!("side chat history")
        };
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].title, "Pre-turn side manual title");
        assert!(sessions[0].custom_title);
        assert_eq!(sessions[1].title, "Closed side manual title");
        assert!(sessions[1].custom_title);

        title(&mut client, &parent_id, "Parent manual title").await;
    }
}
