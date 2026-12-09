use super::*;
use continue_client::request_with_app_agent_config;
use continue_config::ProviderStore;
use continue_protocol::AgentEnvironment;
use std::collections::BTreeMap;
use tokio::sync::Mutex;

fn text_content(events: &[continue_protocol::Event]) -> String {
    events
        .iter()
        .filter_map(|e| match &e.event {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn stored_content(host: &Host, table: &str, id: &str) -> Vec<EventKind> {
    assert!(matches!(table, "events" | "subagent_history"));
    let database = rusqlite::Connection::open_with_flags(
        host.directory.path().join("state.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    database
        .prepare(&format!(
            "SELECT data FROM {table} WHERE session_id=?1 ORDER BY seq"
        ))
        .unwrap()
        .query_map([id], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn closed_environment_session_rename_uses_verified_directory_without_default_fallback() {
    for duplicate in [false, true] {
        let host = Host::start().await;
        let project = tempfile::tempdir().unwrap();
        let native = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();
        let environment = AgentEnvironment(BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".into(),
            native.path().to_string_lossy().into_owned(),
        )]));
        ProviderStore::open(app.path(), None)
            .unwrap()
            .save_environment("target", "claude", environment.clone())
            .unwrap();
        let mut client = host.client().await;
        let id = session(&mut client, project.path()).await;
        assert!(matches!(
            ask(
                &mut client,
                Request::Send {
                    session_id: id.clone(),
                    request_id: "original-context".into(),
                    text: "native-title".into(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    provider: Some(continue_protocol::TurnProvider::Configured {
                        provider: None,
                        environment
                    }),
                }
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &id, Status::Completed).await;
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
        let folder: String = project
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let relative = PathBuf::from("projects")
            .join(folder)
            .join("11111111-1111-4111-8111-111111111111.jsonl");
        let original = native.path().join(&relative);
        let default = host.directory.path().join("claude-config").join(&relative);
        let before = std::fs::read(&original).unwrap();
        if duplicate {
            std::fs::create_dir_all(default.parent().unwrap()).unwrap();
            std::fs::write(&default, &before).unwrap();
        }
        let rename = || Request::RenameSession {
            session_id: id.clone(),
            title: "Closed configured title".into(),
            provider: None,
        };
        // Omitted and changed snapshots cannot write a same-UUID default copy.
        assert!(matches!(
            ask(&mut client, rename()).await,
            Response::Error { .. }
        ));
        let target = Mutex::new(client);
        let app_path = app.path();
        let resolve = |agent: String| async move {
            ProviderStore::open(app_path, None)?.launch_for_host("target", &agent)
        };
        ProviderStore::open(app.path(), None)
            .unwrap()
            .save_environment(
                "target",
                "claude",
                AgentEnvironment(BTreeMap::from([(
                    "CLAUDE_CONFIG_DIR".into(),
                    host.directory
                        .path()
                        .join("claude-config")
                        .to_string_lossy()
                        .into_owned(),
                )])),
            )
            .unwrap();
        assert!(matches!(
            request_with_app_agent_config(&target, rename(), resolve)
                .await
                .unwrap(),
            Response::Error { .. }
        ));
        assert_eq!(std::fs::read(&original).unwrap(), before);
        if duplicate {
            assert_eq!(std::fs::read(&default).unwrap(), before);
        } else {
            assert!(!default.exists());
        }
        ProviderStore::open(app.path(), None)
            .unwrap()
            .save_environment(
                "target",
                "claude",
                AgentEnvironment(BTreeMap::from([(
                    "CLAUDE_CONFIG_DIR".into(),
                    native.path().to_string_lossy().into_owned(),
                )])),
            )
            .unwrap();
        assert!(
            matches!(request_with_app_agent_config(&target, rename(), resolve).await.unwrap(), Response::Session { session } if session.title == "Closed configured title" && session.custom_title && session.agent_session_open == Some(false))
        );
        assert!(
            std::fs::read_to_string(&original)
                .unwrap()
                .contains("Closed configured title")
        );
        if duplicate {
            assert_eq!(std::fs::read(&default).unwrap(), before);
        } else {
            assert!(!default.exists());
        }
    }
}

#[tokio::test]
async fn native_environment_history_and_titles_remain_redacted_after_restart() {
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let native = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let secret = "fixture-environment-secret";
    let provider = continue_protocol::TurnProvider::Configured {
        provider: None,
        environment: AgentEnvironment(BTreeMap::from([
            ("LATTE_TEST_SECRET".into(), secret.into()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                native.path().to_string_lossy().into(),
            ),
        ])),
    };
    assert!(matches!(
        ask(
            &mut client,
            Request::Send {
                session_id: id.clone(),
                request_id: "native-secrets".into(),
                text: "custom-environment-native".into(),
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
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Response::Session { session } = ask(
            &mut client,
            Request::Session {
                session_id: id.clone(),
            },
        )
        .await
        else {
            panic!("session")
        };
        assert!(!session.title.contains(secret));
        if session.title == "Native [redacted] title" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "configured native title was not refreshed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Response::Subagents { tasks, .. } = ask(
        &mut client,
        Request::Subagents {
            session_id: id.clone(),
            offset: None,
        },
    )
    .await
    else {
        panic!("children")
    };
    let task = &tasks[0];
    let request = Request::SubagentHistory {
        session_id: id.clone(),
        task_id: task.id.clone(),
        after: None,
        source: None,
        provider: Some(provider),
    };
    let Response::SubagentHistory { events, source, .. } = ask(&mut client, request.clone()).await
    else {
        panic!("native history")
    };
    assert_eq!(source, "native");
    let expected = text_content(&events);
    assert!(expected.starts_with("native before [redacted]"));
    assert!(expected.ends_with(" native after"));
    assert!(!expected.contains(secret));
    let transcript = Request::SubagentTranscript {
        session_id: id.clone(),
        task_id: task.id.clone(),
    };
    let Response::SubagentTranscript { events, .. } = ask(&mut client, transcript.clone()).await
    else {
        panic!("native snapshot")
    };
    assert_eq!(text_content(&events), expected);
    let stored_text: String = stored_content(&host, "subagent_history", &id)
        .into_iter()
        .filter_map(|event| match event {
            EventKind::Text { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(stored_text, expected);
    ask(
        &mut client,
        Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: None,
        },
    )
    .await;
    drop(client);
    // An unknown context must not adopt the host directory's title after restart.
    let folder: String = project
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let host_title = host
        .directory
        .path()
        .join("claude-config/projects")
        .join(folder)
        .join("11111111-1111-4111-8111-111111111111.jsonl");
    std::fs::create_dir_all(host_title.parent().unwrap()).unwrap();
    std::fs::write(
        host_title,
        format!(
            "{}\n",
            serde_json::json!({"type":"ai-title","aiTitle":format!("Unsafe {secret} title")})
        ),
    )
    .unwrap();
    host.process.kill().unwrap();
    host.process.wait().unwrap();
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
    let mut client = host.client().await;
    let Response::Session { session } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("restored session")
    };
    assert_eq!(session.title, "Native [redacted] title");
    assert_eq!(session.agent_session_open, Some(false));
    let Response::SubagentHistory { events, source, .. } = ask(&mut client, request).await else {
        panic!("native replay")
    };
    assert_eq!(source, "native");
    assert_eq!(text_content(&events), expected);
    let Response::SubagentTranscript { events, .. } = ask(&mut client, transcript).await else {
        panic!("snapshot replay")
    };
    assert_eq!(text_content(&events), expected);
    let database = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    let saved: String = database
        .query_row("SELECT data FROM sessions WHERE id=?1", [&id], |r| r.get(0))
        .unwrap();
    assert!(!saved.contains(secret));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&saved).unwrap()["title"],
        "Native [redacted] title"
    );
    assert_eq!(
        database
            .query_row(
                "SELECT count(*) FROM requests WHERE session_id=?1",
                [&id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn short_environment_values_preserve_confirmed_stream_reports_without_exposing_receipts() {
    let host = Host::start().await;
    let mut client = host.client().await;
    for token in ["success", "true"] {
        for failed in [false, true] {
            let project = tempfile::tempdir().unwrap();
            let id = session(&mut client, project.path()).await;
            let provider = continue_protocol::TurnProvider::Configured {
                provider: None,
                environment: AgentEnvironment(BTreeMap::from([
                    ("TOKEN".into(), token.into()),
                    (
                        "LATTE_TEST_SECRET".into(),
                        "fixture-environment-secret".into(),
                    ),
                ])),
            };
            ask(
                &mut client,
                Request::Send {
                    session_id: id.clone(),
                    request_id: format!("handback-{token}-{failed}"),
                    text: if failed {
                        "custom-environment-handback-failed"
                    } else {
                        "custom-environment-handback"
                    }
                    .into(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    provider: Some(provider.clone()),
                },
            )
            .await;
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
                panic!("children")
            };
            let request = Request::SubagentHistory {
                session_id: id.clone(),
                task_id: tasks[0].id.clone(),
                after: None,
                source: None,
                provider: Some(provider),
            };
            let Response::SubagentHistory { events, source, .. } =
                ask(&mut client, request.clone()).await
            else {
                panic!("stream history")
            };
            assert_eq!(source, "stream");
            assert_eq!(
                text_content(&events),
                if failed {
                    ""
                } else {
                    "Final [redacted] report"
                }
            );
            assert!(events.iter().any(|e| matches!(&e.event,EventKind::ToolResult {content,..} if content.to_string().contains("[redacted]"))));
            assert!(
                !serde_json::to_string(&events)
                    .unwrap()
                    .contains("fixture-environment-secret")
            );
            let Response::SubagentTranscript {
                events: snapshot, ..
            } = ask(
                &mut client,
                Request::SubagentTranscript {
                    session_id: id.clone(),
                    task_id: tasks[0].id.clone(),
                },
            )
            .await
            else {
                panic!("legacy stream snapshot")
            };
            assert_eq!(text_content(&snapshot), text_content(&events));
            let mut reconnected = host.client().await;
            let Response::SubagentHistory { events: replay, .. } =
                ask(&mut reconnected, request).await
            else {
                panic!("stream replay")
            };
            assert_eq!(text_content(&replay), text_content(&events));
        }
    }
}

#[tokio::test]
async fn complete_matches_redact_overlaps_and_escape_boundaries_before_storage_and_replay() {
    let host = Host::start().await;
    for (mode, secrets) in [("overlap", vec!["xab", "aba"]), ("escape", vec![r"\n\"])] {
        for child in [false, true] {
            for split in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let mut client = host.client().await;
                let id = session(&mut client, root.path()).await;
                let mut environment = BTreeMap::from([(
                    "LATTE_TEST_SECRET".into(),
                    secrets.last().unwrap().to_string(),
                )]);
                if mode == "overlap" {
                    environment.insert("LATTE_TEST_TOKEN".into(), secrets[0].into());
                }
                let provider = continue_protocol::TurnProvider::Configured {
                    provider: None,
                    environment: AgentEnvironment(environment),
                };
                assert!(matches!(
                    ask(
                        &mut client,
                        Request::Send {
                            session_id: id.clone(),
                            request_id: format!("complete-match-{id}"),
                            text: format!(
                                "custom-environment-complete-{mode}{}{}",
                                if split { "-split" } else { "" },
                                if child { "-child" } else { "" }
                            ),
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
                let table = if child { "subagent_history" } else { "events" };
                let saved: String = stored_content(&host, table, &id)
                    .iter()
                    .filter_map(|e| match e {
                        EventKind::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let assert_safe = |output: &str| {
                    assert!(output.contains("[redacted]"));
                    for secret in &secrets {
                        assert!(!output.contains(secret), "{table}: {output:?}");
                    }
                    if mode == "escape" {
                        let decoded: serde_json::Value = serde_json::from_str(output).unwrap();
                        let value = decoded["secret"].as_str().unwrap();
                        assert!(value.contains("[redacted]"));
                        for secret in &secrets {
                            assert!(
                                !value.contains(secret),
                                "recoverable from {table}: {value:?}"
                            );
                        }
                    }
                };
                assert_safe(&saved);
                let mut reconnected = host.client().await;
                let replay = if child {
                    let Response::SubagentHistory { events, .. } = ask(
                        &mut reconnected,
                        Request::SubagentHistory {
                            session_id: id.clone(),
                            task_id: "tool:complete-child".into(),
                            after: None,
                            source: None,
                            provider: Some(provider),
                        },
                    )
                    .await
                    else {
                        panic!("child replay")
                    };
                    let Response::SubagentTranscript { events: legacy, .. } = ask(
                        &mut reconnected,
                        Request::SubagentTranscript {
                            session_id: id.clone(),
                            task_id: "tool:complete-child".into(),
                        },
                    )
                    .await
                    else {
                        panic!("legacy child replay")
                    };
                    assert_eq!(text_content(&legacy), saved);
                    assert_safe(&text_content(&legacy));
                    events
                } else {
                    wait(&mut reconnected, &id, Status::Completed).await
                };
                assert_eq!(text_content(&replay), saved);
                assert_safe(&text_content(&replay));
            }
        }
    }
}

#[tokio::test]
async fn backslash_window_redaction_precedes_main_and_child_storage_and_replay() {
    let host = Host::start().await;
    let secret = r"\nAB";
    for child in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = session(&mut client, root.path()).await;
        let provider = continue_protocol::TurnProvider::Configured {
            provider: None,
            environment: AgentEnvironment(BTreeMap::from([(
                "LATTE_TEST_SECRET".into(),
                secret.into(),
            )])),
        };
        assert!(matches!(
            ask(
                &mut client,
                Request::Send {
                    session_id: id.clone(),
                    request_id: format!("escape-window-{id}"),
                    text: format!(
                        "custom-environment-escape-window{}",
                        if child { "-child" } else { "" }
                    ),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    provider: Some(provider.clone()),
                }
            )
            .await,
            Response::Accepted { .. }
        ));
        let table = if child { "subagent_history" } else { "events" };
        let text = |events: &[EventKind]| {
            events
                .iter()
                .filter_map(|e| match e {
                    EventKind::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let before = loop {
            let value = text(&stored_content(&host, table, &id));
            if !value.is_empty() {
                break value;
            }
            assert!(Instant::now() < deadline, "first delta was not stored");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        std::fs::write(root.path().join("environment-window-continue"), "").unwrap();
        wait(&mut client, &id, Status::Completed).await;
        let saved = text(&stored_content(&host, table, &id));
        let decoded: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(
            !decoded["secret"].as_str().unwrap().contains(secret),
            "recoverable credential in {table}"
        );
        assert!(decoded["secret"].as_str().unwrap().contains("[redacted]"));
        assert_eq!(
            before,
            format!("{{\"secret\":\"{}", "\\".repeat(16)),
            "the encoded secret prefix must not reach storage"
        );
        let mut reconnected = host.client().await;
        let replay = if child {
            let Response::SubagentHistory { events, .. } = ask(
                &mut reconnected,
                Request::SubagentHistory {
                    session_id: id.clone(),
                    task_id: "tool:escape-window-child".into(),
                    after: None,
                    source: None,
                    provider: Some(provider),
                },
            )
            .await
            else {
                panic!("child replay")
            };
            let Response::SubagentTranscript { events: legacy, .. } = ask(
                &mut reconnected,
                Request::SubagentTranscript {
                    session_id: id.clone(),
                    task_id: "tool:escape-window-child".into(),
                },
            )
            .await
            else {
                panic!("legacy child replay")
            };
            assert_eq!(text_content(&legacy), saved);
            events
        } else {
            wait(&mut reconnected, &id, Status::Completed).await
        };
        assert_eq!(text_content(&replay), saved);
        assert!(
            !serde_json::from_str::<serde_json::Value>(&text_content(&replay)).unwrap()["secret"]
                .as_str()
                .unwrap()
                .contains(secret)
        );
    }
}

#[tokio::test]
async fn environment_secrets_are_redacted_before_storage_across_json_and_stream_fragments() {
    let host = Host::start().await;
    for secret in ["fixture-environment-secret", "abc\"def", "a&b", "A&b<>中🔑"] {
        let project = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let id = session(&mut client, project.path()).await;
        let provider = continue_protocol::TurnProvider::Configured {
            provider: None,
            environment: AgentEnvironment(BTreeMap::from([
                ("TOKEN".into(), "text".into()),
                ("LATTE_TEST_SECRET".into(), secret.into()),
            ])),
        };
        assert!(matches!(
            ask(
                &mut client,
                Request::Send {
                    session_id: id.clone(),
                    request_id: format!("redaction-{id}"),
                    text: "custom-environment-stream".into(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                    provider: Some(provider.clone()),
                }
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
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
                panic!("events")
            };
            assert_ne!(session.status, Status::Failed);
            if text_content(&events).starts_with("public before ") {
                assert_eq!(text_content(&events), "public before ");
                break;
            }
            assert!(Instant::now() < deadline, "first delta was not observed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let stored = stored_content(&host, "events", &id);
        let initial_text: String = stored
            .iter()
            .filter_map(|e| match e {
                EventKind::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            initial_text, "public before ",
            "unmatched secret prefixes must not be stored"
        );
        std::fs::write(project.path().join("environment-stream-continue"), "").unwrap();
        let events = wait(&mut client, &id, Status::Completed).await;
        assert_eq!(
            text_content(&events),
            "public before [redacted] public after\n{\"secret\": \"[redacted]\"}\n{\"secret\": \"[redacted]\"}\n"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.event, EventKind::Tool { id, name, input }
            if id == "text" && name == "text" && input["body"] == "[redacted]"))
        );
        assert!(events.iter().any(
            |e| matches!(&e.event, EventKind::ToolResult { id, content, .. }
            if id == "text" && content[0]["type"] == "text" && content[0]["text"] == "[redacted]")
        ));
        let history = Request::SubagentHistory {
            session_id: id.clone(),
            task_id: "tool:secret-child".into(),
            after: None,
            source: None,
            provider: Some(provider),
        };
        let Response::SubagentHistory { events: child, .. } =
            ask(&mut client, history.clone()).await
        else {
            panic!("child history")
        };
        assert_eq!(text_content(&child), "child before [redacted] child after");
        for table in ["events", "subagent_history"] {
            let stored = stored_content(&host, table, &id);
            let text: String = stored
                .iter()
                .filter_map(|e| match e {
                    EventKind::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert!(!text.contains(secret));
            assert!(!serde_json::to_string(&stored).unwrap().contains(secret));
            assert!(text.contains("[redacted]"));
        }
        drop(client);
        let mut reconnected = host.client().await;
        let replay = wait(&mut reconnected, &id, Status::Completed).await;
        assert_eq!(text_content(&replay), text_content(&events));
        let Response::SubagentHistory { events: replay, .. } = ask(&mut reconnected, history).await
        else {
            panic!("child replay")
        };
        assert_eq!(
            serde_json::to_value(&replay).unwrap(),
            serde_json::to_value(&child).unwrap()
        );
    }
}

#[tokio::test]
async fn claude_model_labels_use_the_effective_app_environment_and_config_directory() {
    let host = Host::start_with_environment(&[
        (
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            std::ffi::OsStr::new("host/opus"),
        ),
        (
            "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
            std::ffi::OsStr::new("Host Opus"),
        ),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("settings.json"),
        serde_json::json!({"env": {
            "ANTHROPIC_DEFAULT_SONNET_MODEL":"session/sonnet",
            "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME":"Session Sonnet"
        }})
        .to_string(),
    )
    .unwrap();
    let mut client = host.client().await;
    let Response::Models { model_labels, .. } = ask(
        &mut client,
        Request::ModelsForProvider {
            agent: "claude".into(),
            project_id: None,
            model: None,
            provider: None,
            environment: AgentEnvironment(BTreeMap::from([
                (
                    "CLAUDE_CONFIG_DIR".into(),
                    directory.path().to_string_lossy().into(),
                ),
                ("ANTHROPIC_DEFAULT_OPUS_MODEL".into(), "app/opus".into()),
                (
                    "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME".into(),
                    "App Opus".into(),
                ),
            ])),
        },
    )
    .await
    else {
        panic!("models")
    };
    assert_eq!(
        model_labels.get("opus").map(String::as_str),
        Some("App Opus")
    );
    assert_eq!(
        model_labels.get("sonnet").map(String::as_str),
        Some("Session Sonnet")
    );
}

fn reported_environment(events: &[continue_protocol::Event]) -> serde_json::Value {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.event {
            EventKind::Text { text } => serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .filter(|v| v.get("pid").is_some()),
            _ => None,
        })
        .expect("native process environment report")
}

#[tokio::test]
async fn custom_agent_environment_reaches_all_adapters_and_reconfigures_without_replay() {
    let host = Host::start_with_environment(&[(
        "HTTP_PROXY",
        std::ffi::OsStr::new("http://inherited.test:80"),
    )])
    .await;
    let app = tempfile::tempdir().unwrap();
    let target = Mutex::new(host.client().await);
    let mut observer = host.client().await;
    let app_path = app.path();
    for agent in ["claude", "traex", "codex"] {
        let root = tempfile::tempdir().unwrap();
        let Response::Project { project } = ask(
            &mut observer,
            Request::AddProject {
                path: root.path().to_string_lossy().into_owned(),
                name: None,
            },
        )
        .await
        else {
            panic!()
        };
        let Response::Session { session } = ask(
            &mut observer,
            Request::CreateSession {
                project_id: project.id,
                agent: agent.into(),
                provider_selection: None,
                provider_name: None,
            },
        )
        .await
        else {
            panic!()
        };
        let resolve = |agent: String| async move {
            ProviderStore::open(app_path, None)?.launch_for_host("target", &agent)
        };
        let mut environment = AgentEnvironment(BTreeMap::from([
            ("HTTP_PROXY".into(), "http://custom.test:7890".into()),
            ("HTTPS_PROXY".into(), "http://custom.test:7890".into()),
            ("NO_PROXY".into(), "localhost,127.0.0.1".into()),
            (
                "LATTE_TEST_LITERAL".into(),
                " $(do-not-execute)=literal ".into(),
            ),
            ("LATTE_TEST_EMPTY".into(), String::new()),
            (
                "LATTE_TEST_SECRET".into(),
                "fixture-environment-secret".into(),
            ),
        ]));
        ProviderStore::open(app_path, None)
            .unwrap()
            .save_environment("target", agent, environment.clone())
            .unwrap();
        assert!(matches!(
            request_with_app_agent_config(
                &target,
                Request::OpenAgentSession {
                    session_id: session.id.clone(),
                    provider: None,
                },
                resolve
            )
            .await
            .unwrap(),
            Response::Ok
        ));
        let send = |id: &str| Request::Send {
            session_id: session.id.clone(),
            request_id: format!("{agent}-{id}"),
            text: "custom-environment".into(),
            model: None,
            effort: None,
            permission_mode: None,
            provider: None,
        };
        assert!(matches!(
            request_with_app_agent_config(&target, send("first"), resolve)
                .await
                .unwrap(),
            Response::Accepted { .. }
        ));
        let first_events = wait(&mut observer, &session.id, Status::Completed).await;
        let first = reported_environment(&first_events);
        assert_eq!(first["HTTP_PROXY"], "http://custom.test:7890");
        assert_eq!(first["HTTPS_PROXY"], "http://custom.test:7890");
        assert_eq!(first["NO_PROXY"], "localhost,127.0.0.1");
        assert_eq!(first["LATTE_TEST_LITERAL"], " $(do-not-execute)=literal ");
        assert_eq!(first["LATTE_TEST_EMPTY"], "");
        assert_eq!(first["LATTE_TEST_SECRET"], "[redacted]");
        assert!(matches!(
            request_with_app_agent_config(&target, send("second"), resolve)
                .await
                .unwrap(),
            Response::Accepted { .. }
        ));
        let second =
            reported_environment(&wait(&mut observer, &session.id, Status::Completed).await);
        assert_eq!(
            first["pid"], second["pid"],
            "same ENV must keep the process"
        );

        environment
            .0
            .insert("HTTP_PROXY".into(), "http://changed.test:7890".into());
        ProviderStore::open(app_path, None)
            .unwrap()
            .save_environment("target", agent, environment)
            .unwrap();
        assert!(
            matches!(
                request_with_app_agent_config(&target, send("first"), resolve)
                    .await
                    .unwrap(),
                Response::Error { .. }
            ),
            "a changed ENV cannot reuse an accepted request identity"
        );
        assert!(matches!(
            request_with_app_agent_config(&target, send("changed"), resolve)
                .await
                .unwrap(),
            Response::Accepted { .. }
        ));
        let changed =
            reported_environment(&wait(&mut observer, &session.id, Status::Completed).await);
        assert_eq!(changed["HTTP_PROXY"], "http://changed.test:7890");
        assert_ne!(
            first["pid"], changed["pid"],
            "changed ENV must replace the idle process"
        );

        ProviderStore::open(app_path, None)
            .unwrap()
            .save_environment("target", agent, AgentEnvironment::default())
            .unwrap();
        // Reconnect through a new real bridge, then explicitly submit a new request.
        let reconnected = Mutex::new(host.client().await);
        assert!(matches!(
            request_with_app_agent_config(&reconnected, send("cleared"), resolve)
                .await
                .unwrap(),
            Response::Accepted { .. }
        ));
        let cleared_events = wait(&mut observer, &session.id, Status::Completed).await;
        let cleared = reported_environment(&cleared_events);
        assert_eq!(cleared["HTTP_PROXY"], "http://inherited.test:80");
        assert_eq!(cleared["LATTE_TEST_LITERAL"], serde_json::Value::Null);
        assert_eq!(cleared["LATTE_TEST_SECRET"], serde_json::Value::Null);
        assert_eq!(
            cleared_events
                .iter()
                .filter(|e| matches!(&e.event, EventKind::User { .. }))
                .count(),
            4
        );
        assert!(
            !serde_json::to_string(&cleared_events)
                .unwrap()
                .contains("fixture-environment-secret")
        );
        ask(
            &mut observer,
            Request::CloseAgentSession {
                session_id: session.id,
                only_if_idle: None,
            },
        )
        .await;
    }
    assert!(!host.directory.path().join("providers.json").exists());
    for name in ["state.sqlite", "state.sqlite-wal"] {
        if let Ok(bytes) = std::fs::read(host.directory.path().join(name)) {
            assert!(
                !bytes
                    .windows(b"fixture-environment-secret".len())
                    .any(|b| b == b"fixture-environment-secret")
            );
        }
    }
}

#[tokio::test]
async fn custom_agent_environment_resolves_agent_commands_and_skill_info_for_cold_and_open_sessions()
 {
    let fake_home = tempfile::tempdir().unwrap();
    let fake_xdg = fake_home.path().join(".config");
    let empty = std::ffi::OsStr::new("");
    let host = Host::start_with_environment(&[
        ("HOME", fake_home.path().as_os_str()),
        ("XDG_CONFIG_HOME", fake_xdg.as_os_str()),
        ("CODEX_HOME", empty),
        ("OPENCODE_CONFIG_DIR", empty),
        ("CURSOR_CONFIG_DIR", empty),
        ("TRAEX_HOME", empty),
    ])
    .await;
    let app = tempfile::tempdir().unwrap();
    let app_path = app.path();
    let target = Mutex::new(host.client().await);
    let mut observer = host.client().await;
    let project_dir = tempfile::tempdir().unwrap();
    let Response::Project { project } = ask(
        &mut observer,
        Request::AddProject {
            path: project_dir.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project")
    };

    let write_skill = |dir: &std::path::Path, name: &str, desc: &str| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nbody\n"),
        )
        .unwrap();
    };
    // Seed a default copy of `dual-demo` in each agent's unconfigured default root so
    // configured overrides prove they replace (not duplicate) the default home root.
    for default_skill_dir in [
        fake_home.path().join(".codex/skills/dual-demo"),
        host.directory.path().join("claude-config/skills/dual-demo"),
        fake_home.path().join(".config/opencode/skills/dual-demo"),
        fake_home.path().join(".cursor/skills/dual-demo"),
        fake_home.path().join(".traex/skills/dual-demo"),
    ] {
        write_skill(&default_skill_dir, "dual-demo", "default home copy");
    }

    for (agent, env_key, rel_skill_dir, expected_desc) in [
        (
            "codex",
            "CODEX_HOME",
            "skills/configured-demo",
            "expected codex instance file",
        ),
        (
            "claude",
            "CLAUDE_CONFIG_DIR",
            "skills/configured-demo",
            "expected claude instance file",
        ),
        (
            "opencode",
            "OPENCODE_CONFIG_DIR",
            "skills/configured-demo",
            "expected opencode instance file",
        ),
        (
            "cursor",
            "CURSOR_CONFIG_DIR",
            "skills/configured-demo",
            "expected cursor instance file",
        ),
        (
            "traex",
            "TRAEX_HOME",
            "skills/configured-demo",
            "expected traex instance file",
        ),
    ] {
        let instance_dir = tempfile::tempdir().unwrap();
        let skill_dir = instance_dir.path().join(rel_skill_dir);
        write_skill(&skill_dir, "configured-demo", expected_desc);
        let custom_dual_desc = format!("custom {agent} override copy");
        write_skill(
            &instance_dir.path().join("skills/dual-demo"),
            "dual-demo",
            &custom_dual_desc,
        );

        let env = AgentEnvironment(BTreeMap::from([(
            env_key.into(),
            instance_dir.path().to_string_lossy().into_owned(),
        )]));
        ProviderStore::open(app_path, None)
            .unwrap()
            .save_environment("target", agent, env)
            .unwrap();
        let resolve = |agent: String| async move {
            ProviderStore::open(app_path, None)?.launch_for_host("target", &agent)
        };

        // 1. Desktop-style `AgentCommands` attaches configured environment for every agent.
        let catalog = request_with_app_agent_config(
            &target,
            Request::AgentCommands {
                agent: agent.into(),
                project_id: project.id.clone(),
                provider: None,
                provider_selection: None,
            },
            resolve,
        )
        .await
        .unwrap();
        match catalog {
            Response::AgentCommands { commands } => {
                for expected_slug in ["configured-demo", "dual-demo"] {
                    assert!(
                        commands.iter().any(|c| {
                            c.name == expected_slug
                                && c.kind == Some(continue_protocol::AgentCommandKind::Skill)
                        }),
                        "{agent} missing {expected_slug} in commands: {commands:?}"
                    );
                }
            }
            other => panic!("expected {agent} commands, got {other:?}"),
        }

        let Response::Session { session } = ask(
            &mut observer,
            Request::CreateSession {
                project_id: project.id.clone(),
                agent: agent.into(),
                provider_selection: None,
                provider_name: None,
            },
        )
        .await
        else {
            panic!("session")
        };

        // 2. Cold session without `provider` sees default host environment (`None` for
        //    `configured-demo`, `"default home copy"` for `dual-demo`), while
        //    `request_with_app_agent_config` attaches the configured override without ambiguity.
        assert!(matches!(
            ask(
                &mut observer,
                Request::SkillInfo {
                    provider: None,
                    session_id: session.id.clone(),
                    name: "configured-demo".into(),
                },
            )
            .await,
            Response::SkillInfo { skill: None }
        ));
        assert!(matches!(
            ask(
                &mut observer,
                Request::SkillInfo {
                    provider: None,
                    session_id: session.id.clone(),
                    name: "dual-demo".into(),
                },
            )
            .await,
            Response::SkillInfo { skill: Some(info) } if info.description == "default home copy"
        ));
        for (slug, desc) in [
            ("configured-demo", expected_desc),
            ("dual-demo", custom_dual_desc.as_str()),
        ] {
            let cold_info = request_with_app_agent_config(
                &target,
                Request::SkillInfo {
                    provider: None,
                    session_id: session.id.clone(),
                    name: slug.into(),
                },
                resolve,
            )
            .await
            .unwrap();
            assert!(
                matches!(
                    &cold_info,
                    Response::SkillInfo { skill: Some(info) } if info.description == desc
                ),
                "{agent} cold SkillInfo({slug}) mismatch: {cold_info:?}"
            );
        }

        // 3. Once the session is opened with the configured environment, direct RPC `SkillInfo`
        //    with `provider: None` also uses the active session's environment.
        if matches!(agent, "codex" | "claude" | "traex") {
            assert!(matches!(
                request_with_app_agent_config(
                    &target,
                    Request::OpenAgentSession {
                        session_id: session.id.clone(),
                        provider: None,
                    },
                    resolve,
                )
                .await
                .unwrap(),
                Response::Ok
            ));
            for (slug, desc) in [
                ("configured-demo", expected_desc),
                ("dual-demo", custom_dual_desc.as_str()),
            ] {
                let open_info = ask(
                    &mut observer,
                    Request::SkillInfo {
                        provider: None,
                        session_id: session.id.clone(),
                        name: slug.into(),
                    },
                )
                .await;
                assert!(
                    matches!(
                        &open_info,
                        Response::SkillInfo { skill: Some(info) } if info.description == desc
                    ),
                    "{agent} open-session SkillInfo({slug}) mismatch: {open_info:?}"
                );
            }
            if agent == "codex" {
                // Disabling a same-named project copy in Codex `config.toml` must keep
                // `AgentCommands` and `SkillInfo` aligned on the enabled user copy.
                let proj_dup_dir = project_dir.path().join(".codex/skills/dual-demo");
                write_skill(&proj_dup_dir, "dual-demo", "disabled project copy");
                std::fs::write(
                    instance_dir.path().join("config.toml"),
                    format!(
                        "[[skills.config]]\npath = \"{}\"\nenabled = false\n",
                        proj_dup_dir.join("SKILL.md").display()
                    ),
                )
                .unwrap();
                let Response::AgentCommands { commands } = request_with_app_agent_config(
                    &target,
                    Request::AgentCommands {
                        agent: "codex".into(),
                        project_id: project.id.clone(),
                        provider: None,
                        provider_selection: None,
                    },
                    resolve,
                )
                .await
                .unwrap() else {
                    panic!("expected codex commands")
                };
                assert!(commands.iter().any(|c| c.name == "dual-demo"));
                let disabled_check = ask(
                    &mut observer,
                    Request::SkillInfo {
                        provider: None,
                        session_id: session.id.clone(),
                        name: "dual-demo".into(),
                    },
                )
                .await;
                assert!(
                    matches!(
                        &disabled_check,
                        Response::SkillInfo { skill: Some(info) } if info.description == custom_dual_desc
                    ),
                    "expected enabled user copy when project copy is disabled, got {disabled_check:?}"
                );
                let _ = std::fs::remove_dir_all(&proj_dup_dir);

                // Cold-session `SkillInfo` must return the exact same directory selected by
                // `AgentCommands` for both `&id001 anchored` (project wins) and `space-title`
                // declaring `name: Release Tools` (user wins).
                let repo_anchored = project_dir.path().join(".codex/skills/anchored");
                let user_anchored = instance_dir.path().join("skills/anchored");
                std::fs::create_dir_all(&repo_anchored).unwrap();
                std::fs::create_dir_all(&user_anchored).unwrap();
                std::fs::write(
                    repo_anchored.join("SKILL.md"),
                    "---\nname: &id001 anchored\ndescription: repo anchored\n---\nbody\n",
                )
                .unwrap();
                std::fs::write(
                    user_anchored.join("SKILL.md"),
                    "---\nname: anchored\ndescription: user anchored\n---\nbody\n",
                )
                .unwrap();

                let repo_space_title = project_dir.path().join(".codex/skills/space-title");
                let user_space_title = instance_dir.path().join("skills/space-title");
                std::fs::create_dir_all(&repo_space_title).unwrap();
                std::fs::create_dir_all(&user_space_title).unwrap();
                std::fs::write(
                    repo_space_title.join("SKILL.md"),
                    "---\nname: Release Tools\ndescription: repo release tools\n---\nbody\n",
                )
                .unwrap();
                std::fs::write(
                    user_space_title.join("SKILL.md"),
                    "---\nname: space-title\ndescription: user space title\n---\nbody\n",
                )
                .unwrap();

                let Response::Session {
                    session: cold_codex,
                } = ask(
                    &mut observer,
                    Request::CreateSession {
                        project_id: project.id.clone(),
                        agent: "codex".into(),
                        provider_selection: None,
                        provider_name: None,
                    },
                )
                .await
                else {
                    panic!("cold codex session")
                };
                let Response::AgentCommands { commands } = request_with_app_agent_config(
                    &target,
                    Request::AgentCommands {
                        agent: "codex".into(),
                        project_id: project.id.clone(),
                        provider: None,
                        provider_selection: None,
                    },
                    resolve,
                )
                .await
                .unwrap() else {
                    panic!("expected codex commands")
                };
                assert!(commands.iter().any(|c| c.name == "anchored"));
                assert!(commands.iter().any(|c| c.name == "space-title"));

                for (skill_name, expected_dir) in [
                    ("anchored", repo_anchored.canonicalize().unwrap()),
                    ("space-title", user_space_title.canonicalize().unwrap()),
                ] {
                    let Response::SkillInfo { skill: Some(info) } = request_with_app_agent_config(
                        &target,
                        Request::SkillInfo {
                            provider: None,
                            session_id: cold_codex.id.clone(),
                            name: skill_name.into(),
                        },
                        resolve,
                    )
                    .await
                    .unwrap() else {
                        panic!("expected SkillInfo({skill_name})")
                    };
                    assert_eq!(
                        std::path::PathBuf::from(&info.directory),
                        expected_dir,
                        "cold SkillInfo({skill_name}) directory mismatch"
                    );
                }
                let _ = std::fs::remove_dir_all(&repo_anchored);
                let _ = std::fs::remove_dir_all(&repo_space_title);

                // P2 & P3 regressions:
                // 1) Read-only `Skills` (opening global skills settings) must NOT evict cached
                //    `AgentCommands` paths (tested with `"name": quoted-key`).
                // 2) Renaming a project skill across a branch switch (from `team-check` to
                //    `lint-check` at the same path) must revalidate and return the user copy of
                //    `team-check` without requiring a fresh `AgentCommands` probe.
                let repo_quoted = project_dir.path().join(".codex/skills/quoted-dir");
                let user_quoted = instance_dir.path().join("skills/quoted-key");
                std::fs::create_dir_all(&repo_quoted).unwrap();
                std::fs::create_dir_all(&user_quoted).unwrap();
                std::fs::write(
                    repo_quoted.join("SKILL.md"),
                    "---\n\"name\": quoted-key\ndescription: repo quoted key\n---\nbody\n",
                )
                .unwrap();
                std::fs::write(
                    user_quoted.join("SKILL.md"),
                    "---\nname: quoted-key\ndescription: user quoted key\n---\nbody\n",
                )
                .unwrap();

                let repo_branch_skill =
                    project_dir.path().join(".codex/skills/shared-branch-skill");
                let user_team_check = instance_dir.path().join("skills/team-check");
                std::fs::create_dir_all(&repo_branch_skill).unwrap();
                std::fs::create_dir_all(&user_team_check).unwrap();
                std::fs::write(
                    repo_branch_skill.join("SKILL.md"),
                    "---\nname: team-check\ndescription: repo team-check on branch A\n---\nbody\n",
                )
                .unwrap();
                std::fs::write(
                    user_team_check.join("SKILL.md"),
                    "---\nname: team-check\ndescription: user team-check\n---\nbody\n",
                )
                .unwrap();

                let Response::AgentCommands { commands } = request_with_app_agent_config(
                    &target,
                    Request::AgentCommands {
                        agent: "codex".into(),
                        project_id: project.id.clone(),
                        provider: None,
                        provider_selection: None,
                    },
                    resolve,
                )
                .await
                .unwrap() else {
                    panic!("expected codex commands")
                };
                assert!(commands.iter().any(|c| c.name == "quoted-key"));
                assert!(commands.iter().any(|c| c.name == "team-check"));

                // Read-only `Request::Skills` must keep the cached path intact.
                assert!(matches!(
                    ask(&mut observer, Request::Skills { project_id: None }).await,
                    Response::Skills { .. }
                ));
                let Response::SkillInfo {
                    skill: Some(quoted_after_skills),
                } = request_with_app_agent_config(
                    &target,
                    Request::SkillInfo {
                        provider: None,
                        session_id: cold_codex.id.clone(),
                        name: "quoted-key".into(),
                    },
                    resolve,
                )
                .await
                .unwrap()
                else {
                    panic!("expected SkillInfo(quoted-key)")
                };
                assert_eq!(
                    std::path::PathBuf::from(&quoted_after_skills.directory),
                    repo_quoted.canonicalize().unwrap()
                );

                // Simulate branch switch renaming the project skill at the same path to `lint-check`.
                std::fs::write(
                    repo_branch_skill.join("SKILL.md"),
                    "---\nname: lint-check\ndescription: repo lint-check on branch B\n---\nbody\n",
                )
                .unwrap();
                let Response::SkillInfo {
                    skill: Some(team_after_switch),
                } = request_with_app_agent_config(
                    &target,
                    Request::SkillInfo {
                        provider: None,
                        session_id: cold_codex.id.clone(),
                        name: "team-check".into(),
                    },
                    resolve,
                )
                .await
                .unwrap()
                else {
                    panic!("expected SkillInfo(team-check) after branch switch")
                };
                assert_eq!(
                    std::path::PathBuf::from(&team_after_switch.directory),
                    user_team_check.canonicalize().unwrap()
                );

                let _ = std::fs::remove_dir_all(&repo_quoted);
                let _ = std::fs::remove_dir_all(&repo_branch_skill);
            }
            if matches!(agent, "codex" | "traex") {
                // Plugin-provided skills (`<plugin>:<skill>`) whose `SKILL.md` declares only
                // the unprefixed `name: format-doc` must resolve both BEFORE and AFTER
                // refreshing `AgentCommands`, while honoring:
                // - Codex project-trust `[plugins]` overrides (global off + trusted project on,
                //   and global on + trusted project off)
                // - TraeX multi-marketplace enablement (`@local` disabled, `@team-market` enabled)
                let (plugin_format_dir, expected_desc) = if agent == "traex" {
                    for (mp_name, desc) in [
                        ("local", "Disabled local plugin copy"),
                        ("team-market", "Format doc via team-market plugin"),
                    ] {
                        let root = instance_dir
                            .path()
                            .join("plugins/cache")
                            .join(mp_name)
                            .join("doc-tools/0.1.0");
                        std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
                        std::fs::write(
                            root.join(".codex-plugin/plugin.json"),
                            r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
                        )
                        .unwrap();
                        write_skill(&root.join("skills/format-doc"), "format-doc", desc);
                    }
                    std::fs::write(
                        instance_dir.path().join("traecli.toml"),
                        "[plugins.\"doc-tools@local\"]\nenabled = false\n[plugins.\"doc-tools@team-market\"]\nenabled = true\n",
                    )
                    .unwrap();
                    // Coexisting legacy `config.toml` with opposite plugin toggles must NOT
                    // override `traecli.toml`.
                    std::fs::write(
                        instance_dir.path().join("config.toml"),
                        "[plugins.\"doc-tools@local\"]\nenabled = true\n[plugins.\"doc-tools@team-market\"]\nenabled = false\n",
                    )
                    .unwrap();
                    (
                        instance_dir
                            .path()
                            .join("plugins/cache/team-market/doc-tools/0.1.0/skills/format-doc"),
                        "Format doc via team-market plugin",
                    )
                } else {
                    let plugin_root = instance_dir
                        .path()
                        .join("plugins/cache/local-mp/doc-tools/0.1.0");
                    let dir = plugin_root.join("skills/format-doc");
                    std::fs::create_dir_all(plugin_root.join(".codex-plugin")).unwrap();
                    std::fs::write(
                        plugin_root.join(".codex-plugin/plugin.json"),
                        r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
                    )
                    .unwrap();
                    write_skill(&dir, "format-doc", "Format doc via plugin");
                    let existing_cfg =
                        std::fs::read_to_string(instance_dir.path().join("config.toml"))
                            .unwrap_or_default();
                    let canon_proj = project_dir.path().canonicalize().unwrap();
                    // Global disabled, trusted project explicitly enables `doc-tools@local-mp`:
                    std::fs::write(
                        instance_dir.path().join("config.toml"),
                        format!(
                            "{existing_cfg}\n[plugins.\"doc-tools@local-mp\"]\nenabled = false\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                            canon_proj.display()
                        ),
                    )
                    .unwrap();
                    std::fs::create_dir_all(project_dir.path().join(".codex")).unwrap();
                    std::fs::write(
                        project_dir.path().join(".codex/config.toml"),
                        "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n",
                    )
                    .unwrap();
                    (dir, "Format doc via plugin")
                };

                let Response::Session {
                    session: plugin_session,
                } = ask(
                    &mut observer,
                    Request::CreateSession {
                        project_id: project.id.clone(),
                        agent: agent.into(),
                        provider_selection: None,
                        provider_name: None,
                    },
                )
                .await
                else {
                    panic!("plugin {agent} session")
                };

                // Cold lookup BEFORE `AgentCommands` caches `skills/list`:
                let Response::SkillInfo {
                    skill: Some(cold_plugin_info),
                } = request_with_app_agent_config(
                    &target,
                    Request::SkillInfo {
                        provider: None,
                        session_id: plugin_session.id.clone(),
                        name: "doc-tools:format-doc".into(),
                    },
                    resolve,
                )
                .await
                .unwrap()
                else {
                    panic!("expected cold SkillInfo(doc-tools:format-doc) for {agent}")
                };
                assert_eq!(cold_plugin_info.name, "format-doc");
                assert_eq!(cold_plugin_info.description, expected_desc);
                assert_eq!(
                    std::path::PathBuf::from(&cold_plugin_info.directory),
                    plugin_format_dir.canonicalize().unwrap()
                );

                // Refresh `AgentCommands` so `CommandSkillCache` records the plugin path:
                let Response::AgentCommands { commands } = request_with_app_agent_config(
                    &target,
                    Request::AgentCommands {
                        agent: agent.into(),
                        project_id: project.id.clone(),
                        provider: None,
                        provider_selection: None,
                    },
                    resolve,
                )
                .await
                .unwrap() else {
                    panic!("expected {agent} commands with plugin skill")
                };
                assert!(
                    commands.iter().any(|c| c.name == "doc-tools:format-doc"),
                    "expected doc-tools:format-doc in {agent} commands: {commands:?}"
                );

                // Lookup AFTER `AgentCommands` (validating cached `SKILL.md` path):
                let Response::SkillInfo {
                    skill: Some(cached_plugin_info),
                } = request_with_app_agent_config(
                    &target,
                    Request::SkillInfo {
                        provider: None,
                        session_id: plugin_session.id.clone(),
                        name: "doc-tools:format-doc".into(),
                    },
                    resolve,
                )
                .await
                .unwrap()
                else {
                    panic!("expected cached SkillInfo(doc-tools:format-doc) for {agent}")
                };
                assert_eq!(cached_plugin_info.name, "format-doc");
                assert_eq!(cached_plugin_info.description, expected_desc);
                assert_eq!(
                    std::path::PathBuf::from(&cached_plugin_info.directory),
                    plugin_format_dir.canonicalize().unwrap()
                );

                // Open-session lookup with `provider: None`:
                let Response::SkillInfo {
                    skill: Some(open_plugin_info),
                } = ask(
                    &mut observer,
                    Request::SkillInfo {
                        provider: None,
                        session_id: session.id.clone(),
                        name: "doc-tools:format-doc".into(),
                    },
                )
                .await
                else {
                    panic!("expected open-session SkillInfo(doc-tools:format-doc) for {agent}")
                };
                assert_eq!(
                    std::path::PathBuf::from(&open_plugin_info.directory),
                    plugin_format_dir.canonicalize().unwrap()
                );

                if agent == "codex" {
                    // Flip to global enabled + trusted project disabled: both `AgentCommands`
                    // and `SkillInfo` must now treat the plugin skill as disabled (`None`).
                    let canon_proj = project_dir.path().canonicalize().unwrap();
                    std::fs::write(
                        instance_dir.path().join("config.toml"),
                        format!(
                            "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                            canon_proj.display()
                        ),
                    )
                    .unwrap();
                    std::fs::write(
                        project_dir.path().join(".codex/config.toml"),
                        "[plugins.\"doc-tools@local-mp\"]\nenabled = false\n",
                    )
                    .unwrap();
                    let Response::SkillInfo {
                        skill: disabled_by_proj,
                    } = request_with_app_agent_config(
                        &target,
                        Request::SkillInfo {
                            provider: None,
                            session_id: plugin_session.id.clone(),
                            name: "doc-tools:format-doc".into(),
                        },
                        resolve,
                    )
                    .await
                    .unwrap()
                    else {
                        panic!("expected SkillInfo response")
                    };
                    assert!(
                        disabled_by_proj.is_none(),
                        "trusted project disabling plugin must return None, got {disabled_by_proj:?}"
                    );
                    let Response::AgentCommands {
                        commands: after_proj_disable,
                    } = request_with_app_agent_config(
                        &target,
                        Request::AgentCommands {
                            agent: "codex".into(),
                            project_id: project.id.clone(),
                            provider: None,
                            provider_selection: None,
                        },
                        resolve,
                    )
                    .await
                    .unwrap()
                    else {
                        panic!("expected codex commands")
                    };
                    assert!(
                        !after_proj_disable
                            .iter()
                            .any(|c| c.name == "doc-tools:format-doc")
                    );
                    let _ = std::fs::remove_file(project_dir.path().join(".codex/config.toml"));

                    // A `[plugins."doc-tools@local-mp"]` table that omits `enabled` defaults to
                    // `enabled = true` both before and after refreshing `AgentCommands`.
                    std::fs::write(
                        instance_dir.path().join("config.toml"),
                        "[plugins.\"doc-tools@local-mp\"]\n",
                    )
                    .unwrap();
                    let Response::SkillInfo {
                        skill: Some(default_enabled_cold),
                    } = request_with_app_agent_config(
                        &target,
                        Request::SkillInfo {
                            provider: None,
                            session_id: plugin_session.id.clone(),
                            name: "doc-tools:format-doc".into(),
                        },
                        resolve,
                    )
                    .await
                    .unwrap()
                    else {
                        panic!("expected cold SkillInfo when plugin table omits enabled")
                    };
                    assert_eq!(
                        std::path::PathBuf::from(&default_enabled_cold.directory),
                        plugin_format_dir.canonicalize().unwrap()
                    );
                    let Response::AgentCommands {
                        commands: default_enabled_cmds,
                    } = request_with_app_agent_config(
                        &target,
                        Request::AgentCommands {
                            agent: "codex".into(),
                            project_id: project.id.clone(),
                            provider: None,
                            provider_selection: None,
                        },
                        resolve,
                    )
                    .await
                    .unwrap()
                    else {
                        panic!("expected codex commands")
                    };
                    assert!(
                        default_enabled_cmds
                            .iter()
                            .any(|c| c.name == "doc-tools:format-doc")
                    );
                    let Response::SkillInfo {
                        skill: Some(default_enabled_cached),
                    } = request_with_app_agent_config(
                        &target,
                        Request::SkillInfo {
                            provider: None,
                            session_id: plugin_session.id.clone(),
                            name: "doc-tools:format-doc".into(),
                        },
                        resolve,
                    )
                    .await
                    .unwrap()
                    else {
                        panic!("expected cached SkillInfo when plugin table omits enabled")
                    };
                    assert_eq!(
                        std::path::PathBuf::from(&default_enabled_cached.directory),
                        plugin_format_dir.canonicalize().unwrap()
                    );
                }
            }
            ask(
                &mut observer,
                Request::CloseAgentSession {
                    session_id: session.id,
                    only_if_idle: None,
                },
            )
            .await;
        }
    }
}
