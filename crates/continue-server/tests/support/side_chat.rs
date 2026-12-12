use super::*;
use continue_protocol::{AgentEnvironment, Session, TurnProvider, TurnUndoStatus};

#[tokio::test]
async fn side_chat_forks_while_parent_waits_and_resumes_independently() {
    for agent in ["codex", "traex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        assert!(matches!(
            ask(
                &mut client,
                Request::Hello {
                    version: 1,
                    timeout_profile: None
                }
            )
            .await,
            Response::Hello {
                side_chat_inherit_permission: true,
                ..
            }
        ));
        let project = terminal_project(&mut client, root.path()).await;
        let Response::Session { session: parent } = ask(
            &mut client,
            Request::CreateSession {
                project_id: project.clone(),
                agent: agent.into(),
                provider_selection: None,
                provider_name: None,
            },
        )
        .await
        else {
            panic!("main session")
        };
        let open = || Request::OpenSideChat {
            session_id: parent.id.clone(),
            side_id: None,
        };
        assert!(matches!(
            ask(&mut client, open()).await,
            Response::Error { .. }
        ));
        assert!(matches!(
            send(&mut client, &parent.id, "main", "approval").await,
            Response::Accepted { .. }
        ));
        let pending = permission(&wait(&mut client, &parent.id, Status::Waiting).await);
        let Response::Session { session: side } = ask(&mut client, open()).await else {
            panic!("side session")
        };
        assert_ne!(side.id, parent.id);
        assert!(side.native_id.is_none());
        assert_eq!(side.permission_mode.as_deref(), Some("inherit"));
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenSideChat {
                    session_id: side.id.clone(),
                    side_id: None,
                }
            )
            .await,
            Response::Error { .. }
        ));
        assert!(
            matches!(ask(&mut client, Request::Sessions {project_id:project}).await,Response::Sessions{sessions} if sessions.len()==1 && sessions[0].id==parent.id)
        );
        assert!(matches!(
            send(&mut client, &side.id, "side", "side-only").await,
            Response::Accepted { duplicate: false }
        ));
        let events = wait(&mut client, &side.id, Status::Completed).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.event, EventKind::Text{text} if text.contains("side-only")))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(&e.event, EventKind::TurnChanges { .. }))
        );
        let mut reconnect = host.client().await;
        assert!(
            matches!(ask(&mut reconnect,open()).await,Response::Session{session} if session.id==side.id && session.native_id.as_deref().is_some_and(|id| id.starts_with("side-thread-")))
        );
        assert!(matches!(
            send(&mut reconnect, &side.id, "side", "side-only").await,
            Response::Accepted { duplicate: true }
        ));
        assert!(matches!(
            ask(
                &mut reconnect,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(true)
                }
            )
            .await,
            Response::Ok
        ));
        assert!(matches!(
            send(&mut reconnect, &side.id, "follow", "question").await,
            Response::Accepted { .. }
        ));
        wait(&mut reconnect, &side.id, Status::Waiting).await;
        assert!(matches!(
            ask(
                &mut reconnect,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(false),
                }
            )
            .await,
            Response::Ok
        ));
        wait(&mut reconnect, &side.id, Status::Stopped).await;
        assert!(matches!(
            ask(&mut reconnect, Request::Session { session_id: side.id.clone() }).await,
            Response::Session { session } if session.agent_session_open == Some(false)
        ));
        let next_id = uuid::Uuid::new_v4().to_string();
        let new_chat = || Request::OpenSideChat {
            session_id: parent.id.clone(),
            side_id: Some(next_id.clone()),
        };
        for _ in 0..2 {
            assert!(
                matches!(ask(&mut reconnect, new_chat()).await, Response::Session{session} if session.id == next_id)
            );
        }
        assert!(
            matches!(ask(&mut reconnect, Request::SideChats{session_id:parent.id.clone()}).await, Response::Sessions{sessions} if sessions.len() == 2 && sessions[0].id == next_id && sessions[1].id == side.id)
        );
        assert!(matches!(
            ask(
                &mut reconnect,
                Request::Send {
                    session_id: next_id.clone(),
                    request_id: "side-approval".into(),
                    text: "approval".into(),
                    model: None,
                    effort: None,
                    permission_mode: Some("default".into()),
                    provider: Some(TurnProvider::Cli),
                }
            )
            .await,
            Response::Accepted { .. }
        ));
        let side_approval = permission(&wait(&mut reconnect, &next_id, Status::Waiting).await);
        assert!(matches!(
            ask(
                &mut reconnect,
                Request::Approve {
                    session_id: next_id.clone(),
                    request_id: side_approval,
                    allow: true,
                }
            )
            .await,
            Response::Ok
        ));
        wait(&mut reconnect, &next_id, Status::Completed).await;
        assert!(matches!(
            ask(
                &mut reconnect,
                Request::Send {
                    session_id: next_id.clone(),
                    request_id: "side-full-access".into(),
                    text: "full-access follow-up".into(),
                    model: None,
                    effort: None,
                    permission_mode: Some("bypass_permissions".into()),
                    provider: Some(TurnProvider::Cli),
                }
            )
            .await,
            Response::Accepted { .. }
        ));
        wait(&mut reconnect, &next_id, Status::Completed).await;
        assert!(
            matches!(ask(&mut reconnect, Request::Session {session_id:next_id.clone()}).await,
            Response::Session{session} if session.permission_mode.as_deref()==Some("bypass_permissions"))
        );
        let original = wait(&mut client, &parent.id, Status::Waiting).await;
        assert_eq!(permission(&original), pending);
        assert_eq!(
            original
                .iter()
                .filter(|e| matches!(e.event, EventKind::User { .. }))
                .count(),
            1
        );
        assert!(matches!(
            ask(
                &mut client,
                Request::Approve {
                    session_id: parent.id.clone(),
                    request_id: pending,
                    allow: true
                }
            )
            .await,
            Response::Ok
        ));
        wait(&mut client, &parent.id, Status::Completed).await;
        assert!(matches!(ask(&mut client, Request::UndoTurnChanges {
            session_id: parent.id.clone(), request_id: "main".into(),
        }).await, Response::Error { message, .. } if message.contains("具备写权限的侧边聊天")));
        assert!(
            matches!(ask(&mut client,Request::RecentSessions{before:None}).await,Response::RecentSessions{sessions,..} if sessions.len()==1 && sessions[0].session.id==parent.id)
        );
    }
}

#[tokio::test]
async fn claude_side_chat_resumes_its_own_native_session_and_denies_readonly_approval() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project_id = terminal_project(&mut client, root.path()).await;
    let Response::Session { session: parent } = ask(
        &mut client,
        Request::CreateSession {
            project_id,
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("Claude main session");
    };
    let open = Request::OpenSideChat {
        session_id: parent.id.clone(),
        side_id: None,
    };
    assert!(matches!(
        send(&mut client, &parent.id, "main", "approve").await,
        Response::Accepted { .. }
    ));
    let pending = permission(&wait(&mut client, &parent.id, Status::Waiting).await);
    let Response::Session { session: side } = ask(&mut client, open).await else {
        panic!("Claude side session");
    };
    assert_eq!(side.permission_mode.as_deref(), Some("inherit"));
    let read_session = |id: &str| Request::Session {
        session_id: id.into(),
    };
    let Response::Session {
        session: running_parent,
    } = ask(&mut client, read_session(&parent.id)).await
    else {
        panic!("running Claude main session");
    };
    assert!(matches!(
        send(&mut client, &side.id, "side", "approve").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &side.id, Status::Completed).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event, EventKind::Approval { .. }))
    );
    assert!(!root.path().join("approved.txt").exists());
    let Response::Session {
        session: completed_side,
    } = ask(&mut client, read_session(&side.id)).await
    else {
        panic!("completed Claude side session");
    };
    assert_eq!(completed_side.permission_mode, None);
    assert!(completed_side.native_id.is_some());
    assert_ne!(completed_side.native_id, running_parent.native_id);
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: side.id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
    // Reopening a historical read-only (`permission_mode: None`) side chat keeps it read-only.
    let mut reconnect = host.client().await;
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::OpenSideChat {
                session_id: parent.id.clone(),
                side_id: Some(side.id.clone()),
            }
        )
        .await,
        Response::Session { session } if session.permission_mode.is_none()
    ));
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::Send {
                session_id: side.id.clone(),
                request_id: "side-inherit".into(),
                text: "approve".into(),
                model: None,
                effort: None,
                permission_mode: Some("inherit".into()),
                provider: Some(TurnProvider::Cli),
            }
        )
        .await,
        Response::Accepted { .. }
    ));
    let side_pending = permission(&wait(&mut reconnect, &side.id, Status::Waiting).await);
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::Approve {
                session_id: side.id.clone(),
                request_id: side_pending,
                allow: true
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut reconnect, &side.id, Status::Completed).await;
    assert!(root.path().join("approved.txt").exists());
    assert!(
        matches!(ask(&mut reconnect, read_session(&side.id)).await, Response::Session { session } if session.native_id == completed_side.native_id && session.permission_mode.as_deref() == Some("inherit"))
    );
    assert_eq!(
        permission(&wait(&mut client, &parent.id, Status::Waiting).await),
        pending
    );
}

async fn create_session(client: &mut Client, project_id: String, agent: &str) -> Session {
    match ask(
        client,
        Request::CreateSession {
            project_id,
            agent: agent.into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    {
        Response::Session { session } => session,
        other => panic!("create session: {other:?}"),
    }
}

async fn open_side(client: &mut Client, parent: &Session) -> Session {
    match ask(
        client,
        Request::OpenSideChat {
            session_id: parent.id.clone(),
            side_id: Some(uuid::Uuid::new_v4().to_string()),
        },
    )
    .await
    {
        Response::Session { session } => session,
        other => panic!("open side chat: {other:?}"),
    }
}

#[tokio::test]
async fn legacy_cli_parent_with_missing_request_digest_forks_without_recording_proof() {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project, "codex").await;
    assert!(matches!(
        send(&mut client, &parent.id, "legacy-cli", "hello").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut client, &parent.id, Status::Completed).await;
    wait_for_agent_idle(&mut client, &parent.id, Status::Completed).await;
    let turn = |session_id: &str, request_id: &str, provider: TurnProvider| Request::Send {
        permission_mode: None,
        provider: Some(provider),
        session_id: session_id.into(),
        request_id: request_id.into(),
        text: request_id.into(),
        model: None,
        effort: None,
    };
    assert!(matches!(
        ask(
            &mut client,
            turn(&parent.id, "explicit-cli", TurnProvider::Cli)
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut client, &parent.id, Status::Completed).await;

    drop(client);
    kill(Pid::from_raw(host.process.id() as i32), Signal::SIGINT).unwrap();
    assert!(host.process.wait().unwrap().success());
    let db_path = host.directory.path().join("state.sqlite");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM requests WHERE session_id=?1 AND provider_fingerprint IS NULL",
            [&parent.id],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.execute(
            "DELETE FROM native_session_contexts WHERE session_id=?1",
            [&parent.id],
        )
        .unwrap(),
        1
    );
    drop(db);

    host.process = Host::spawn(host.directory.path(), &[]);
    host.wait_ready().await;
    let mut client = host.client().await;
    let side = open_side(&mut client, &parent).await;
    assert!(matches!(
        ask(
            &mut client,
            turn(&side.id, "legacy-cli-fork", TurnProvider::Cli)
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut client, &side.id, Status::Completed).await;

    let changed = open_side(&mut client, &parent).await;
    let provider = serde_json::from_value(serde_json::json!({
        "provider": {
            "id": "fixture-custom", "name": "Fixture", "protocol": "openai_responses",
            "base_url": "http://fixture.test/v1", "model": "codex-test",
            "auth": "none", "has_credential": false
        },
        "credential": ""
    }))
    .unwrap();
    for (request_id, config) in [
        ("legacy-new-provider", TurnProvider::Snapshot(provider)),
        (
            "legacy-custom-environment",
            TurnProvider::Configured {
                provider: None,
                environment: AgentEnvironment(
                    [("HTTPS_PROXY".into(), "http://fixture.test:8000".into())].into(),
                ),
            },
        ),
    ] {
        assert!(matches!(
            ask(&mut client, turn(&changed.id, request_id, config)).await,
            Response::Accepted { duplicate: false }
        ));
        let rejected = wait(&mut client, &changed.id, Status::Failed).await;
        assert!(rejected.iter().any(|event| matches!(&event.event,
            EventKind::State { message: Some(message), .. } if message.contains("请用原 Provider 和 Agent 环境续接一次")
        )));
    }
    let db = rusqlite::Connection::open(&db_path).unwrap();
    assert!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_session_contexts WHERE session_id=?1)",
            [&parent.id],
            |row| row.get::<_, bool>(0)
        )
        .unwrap()
    );
    let inputs = std::fs::read_to_string(root.path().join("codex-inputs")).unwrap();
    assert!(
        !inputs.contains("legacy-new-provider") && !inputs.contains("legacy-custom-environment")
    );
}

#[tokio::test]
async fn side_chat_forks_and_resumes_after_switching_providers() {
    use continue_protocol::{Provider, ProviderSnapshot};
    use serde_json::{Value, json};

    // After migration, an existing side chat must prove its original
    // environment before accepting a Provider change.
    for legacy in [false, true] {
        let mut host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("check-side-provider-resume"), "").unwrap();
        let mut client = host.client().await;
        let project = terminal_project(&mut client, root.path()).await;
        let parent = create_session(&mut client, project, "codex").await;
        let environment =
            AgentEnvironment([("HTTPS_PROXY".into(), "http://fixture.test:8000".into())].into());
        let turn = |session: &Session,
                    request_id: &str,
                    version: &str,
                    environment: &AgentEnvironment| {
            let model = if version == "old" {
                "codex-test"
            } else {
                "custom-codex"
            };
            let provider: Provider = serde_json::from_value(json!({
                "id": format!("fixture-{version}"), "name": "Fixture", "protocol": "openai_responses",
                "base_url": format!("http://{version}.test/v1"),
                "model": model, "auth": "bearer", "has_credential": true
            }))
            .unwrap();
            let snapshot = Box::new(ProviderSnapshot {
                provider,
                credential: format!("fixture-{version}"),
            });
            Request::Send {
                session_id: session.id.clone(),
                request_id: request_id.into(),
                text: request_id.into(),
                model: Some(model.into()),
                effort: None,
                permission_mode: None,
                provider: Some(TurnProvider::Configured {
                    provider: Some(snapshot),
                    environment: environment.clone(),
                }),
            }
        };
        assert!(matches!(
            ask(
                &mut client,
                turn(&parent, "parent-first", "old", &environment)
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &parent.id, Status::Completed).await;
        wait_for_agent_idle(&mut client, &parent.id, Status::Completed).await;
        let existing = open_side(&mut client, &parent).await;
        assert!(matches!(
            ask(
                &mut client,
                turn(&existing, "side-first", "old", &environment)
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &existing.id, Status::Completed).await;
        let before = wait_for_agent_idle(&mut client, &existing.id, Status::Completed).await;
        let existing_native_id = before.native_id.unwrap();

        if legacy {
            drop(client);
            kill(Pid::from_raw(host.process.id() as i32), Signal::SIGINT).unwrap();
            assert!(host.process.wait().unwrap().success());
            let db =
                rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
            db.execute(
                "ALTER TABLE native_session_contexts DROP COLUMN environment_proof",
                [],
            )
            .unwrap();
            assert_eq!(
                db.execute(
                    "DELETE FROM native_session_contexts WHERE session_id=?1",
                    [&parent.id],
                )
                .unwrap(),
                1
            );
            drop(db);
            host.process = Host::spawn(host.directory.path(), &[]);
            host.wait_ready().await;
            client = host.client().await;

            assert!(matches!(
                ask(
                    &mut client,
                    turn(
                        &existing,
                        "cleared-environment",
                        "old",
                        &AgentEnvironment::default()
                    ),
                )
                .await,
                Response::Accepted { duplicate: false }
            ));
            let rejected = wait(&mut client, &existing.id, Status::Failed).await;
            assert!(rejected.iter().any(|event| matches!(&event.event,
                EventKind::State { message: Some(message), .. } if message.contains("请用原 Provider 和 Agent 环境续接一次")
            )));
            let confirmation = open_side(&mut client, &parent).await;
            assert!(matches!(
                ask(
                    &mut client,
                    turn(
                        &confirmation,
                        "cleared-parent-environment",
                        "old",
                        &AgentEnvironment::default()
                    ),
                )
                .await,
                Response::Accepted { duplicate: false }
            ));
            let rejected = wait(&mut client, &confirmation.id, Status::Failed).await;
            assert!(rejected.iter().any(|event| matches!(&event.event,
                EventKind::State { message: Some(message), .. } if message.contains("请用原 Provider 和 Agent 环境续接一次")
            )));
            // The historical parent can establish its environment from the
            // matching ledger without sending a new message in the main chat.
            for (side, request) in [
                (&existing, "confirm-child"),
                (&confirmation, "confirm-parent"),
            ] {
                assert!(matches!(
                    ask(&mut client, turn(side, request, "old", &environment)).await,
                    Response::Accepted { duplicate: false }
                ));
                wait(&mut client, &side.id, Status::Completed).await;
                wait_for_agent_idle(&mut client, &side.id, Status::Completed).await;
            }
        }

        let fresh = open_side(&mut client, &parent).await;
        assert!(matches!(
            ask(
                &mut client,
                turn(&fresh, "fork-after-change", "new", &environment)
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &fresh.id, Status::Completed).await;
        let forked = wait_for_agent_idle(&mut client, &fresh.id, Status::Completed).await;
        assert!(
            forked
                .native_id
                .as_deref()
                .is_some_and(|id| id != existing_native_id)
        );

        assert!(matches!(
            ask(
                &mut client,
                turn(&existing, "resume-after-change", "new", &environment)
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &existing.id, Status::Completed).await;
        let resumed = wait_for_agent_idle(&mut client, &existing.id, Status::Completed).await;
        let resumed_native_id = resumed.native_id.unwrap();
        assert_ne!(resumed_native_id, existing_native_id);
        assert_eq!(resumed.title, "Provider [redacted] / [redacted]");

        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: existing.id.clone(),
                    only_if_idle: Some(true),
                }
            )
            .await,
            Response::Ok
        ));
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenSideChat {
                    session_id: parent.id.clone(),
                    side_id: Some(existing.id.clone()),
                }
            )
            .await,
            Response::Session { session } if session.native_id.as_deref() == Some(&resumed_native_id)
        ));
        assert!(matches!(
            ask(
                &mut client,
                turn(&existing, "cold-resume-same-provider", "new", &environment)
            )
            .await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &existing.id, Status::Completed).await;
        let reopened = wait_for_agent_idle(&mut client, &existing.id, Status::Completed).await;
        assert_eq!(
            reopened.native_id.as_deref(),
            Some(resumed_native_id.as_str())
        );

        let inputs = std::fs::read_to_string(root.path().join("codex-inputs")).unwrap();
        let inputs: Vec<Value> = inputs
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(inputs.len(), if legacy { 7 } else { 5 });
        assert!(!inputs.iter().any(|input| matches!(
            input["prompt"].as_str(),
            Some("cleared-environment" | "cleared-parent-environment")
        )));
        for (input, prompt) in inputs[inputs.len() - 3..].iter().zip([
            "fork-after-change",
            "resume-after-change",
            "cold-resume-same-provider",
        ]) {
            assert_eq!(input["prompt"], prompt);
            assert_eq!(input["params"]["model"], "custom-codex");
        }
        assert_eq!(
            inputs.last().unwrap()["params"]["threadId"],
            resumed_native_id
        );
    }
}

async fn start_writable_side(client: &mut Client, side: &Session, prompt: &str) {
    send_writable_side(client, side, prompt, "default", TurnProvider::Cli).await;
    wait(client, &side.id, Status::Completed).await;
}

async fn send_writable_side(
    client: &mut Client,
    side: &Session,
    prompt: &str,
    permission: &str,
    provider: TurnProvider,
) {
    assert!(matches!(
        ask(
            client,
            Request::Send {
                session_id: side.id.clone(),
                request_id: "side-write".into(),
                text: prompt.into(),
                model: None,
                effort: None,
                permission_mode: Some(permission.into()),
                provider: Some(provider),
            }
        )
        .await,
        Response::Accepted { .. }
    ));
}

async fn check_side_write_undo(background: bool, main_in_subdir: Option<bool>) {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("sub");
    std::fs::create_dir(&nested).unwrap();
    let mut client = host.client().await;
    let root_id = terminal_project(&mut client, root.path()).await;
    let nested_id = terminal_project(&mut client, &nested).await;
    let (main_project, side_project, side_dir) = match main_in_subdir {
        Some(true) => (nested_id, root_id, root.path()),
        Some(false) => (root_id, nested_id, nested.as_path()),
        None => (root_id.clone(), root_id, root.path()),
    };
    let file = if main_in_subdir == Some(true) {
        nested.join("shared.txt")
    } else {
        side_dir.join("shared.txt")
    };
    std::fs::write(&file, "before\n").unwrap();
    let parent = create_session(&mut client, side_project.clone(), "codex").await;
    assert_eq!(parent.parent_session_id, None);
    send(&mut client, &parent.id, "parent-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    assert_eq!(side.parent_session_id.as_deref(), Some(parent.id.as_str()));
    if background {
        start_writable_side(&mut client, &side, "side-background-write").await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
    }
    let main = create_session(&mut client, main_project, "codex").await;
    assert_eq!(main.parent_session_id, None);
    send(&mut client, &main.id, "main-write", "approval").await;
    let pending = permission(&wait(&mut client, &main.id, Status::Waiting).await);
    if background {
        std::fs::write(side_dir.join("release-side-writer"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                ask(
                    &mut client,
                    Request::CloseAgentSession {
                        session_id: side.id.clone(),
                        only_if_idle: Some(true),
                    }
                )
                .await,
                Response::SideChatClosed
            ) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "background writer never became idle"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    } else {
        let prompt = if main_in_subdir == Some(true) {
            "side-foreground-write-nested"
        } else {
            "side-foreground-write"
        };
        start_writable_side(&mut client, &side, prompt).await;
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: main.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut client, &main.id, Status::Completed).await;
    assert!(events.iter().any(|event| matches!(&event.event,
        EventKind::TurnChanges { changes } if changes.summary.entries.iter().any(|entry| entry.path.ends_with("shared.txt"))
    )));
    assert!(matches!(ask(&mut client, Request::UndoTurnChanges {
        session_id: main.id.clone(), request_id: "main-write".into(),
    }).await, Response::Error { message, .. } if message.contains("具备写权限的侧边聊天")));
    assert!(matches!(
        ask(
            &mut client,
            Request::Session {
                session_id: side.id.clone(),
            }
        )
        .await,
        Response::Session { session }
            if session.project_id == side_project
                && session.parent_session_id.as_deref() == Some(parent.id.as_str())
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::Session {
                session_id: parent.id.clone(),
            }
        )
        .await,
        Response::Session { session } if session.parent_session_id.is_none()
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");

    if background {
        assert!(matches!(
            ask(
                &mut client,
                Request::ConfirmSideWritesEnded {
                    session_id: side.id.clone(),
                    request_id: "side-write".into(),
                }
            )
            .await,
            Response::Session { session } if session.side_write_pending.is_none()
        ));
        send(&mut client, &main.id, "main-later", "main-foreground-write").await;
        wait(&mut client, &main.id, Status::Completed).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
        let response = ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.id,
                request_id: "main-later".into(),
            },
        )
        .await;
        assert!(
            matches!(response, Response::TurnChanges { .. }),
            "{response:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    }
}

#[tokio::test]
async fn undo_preserves_background_side_writes_after_native_exit() {
    check_side_write_undo(true, None).await;
}

#[tokio::test]
async fn undo_fences_writable_side_chats_in_both_directions_of_nested_roots() {
    check_side_write_undo(false, Some(false)).await;
    check_side_write_undo(false, Some(true)).await;
}

#[tokio::test]
async fn cross_project_unconfirmed_side_writes_expose_owning_parent_for_confirmation() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let project_a_dir = root.path().join("project-a");
    let project_b_dir = root.path().join("project-b");
    std::fs::create_dir(&project_a_dir).unwrap();
    std::fs::create_dir(&project_b_dir).unwrap();
    let file_b = project_b_dir.join("shared.txt");
    std::fs::write(&file_b, "before\n").unwrap();

    let mut client = host.client().await;
    let project_a = terminal_project(&mut client, &project_a_dir).await;
    let parent_a = create_session(&mut client, project_a.clone(), "codex").await;
    send(&mut client, &parent_a.id, "parent-a-init", "hello").await;
    wait(&mut client, &parent_a.id, Status::Completed).await;
    let side_a = open_side(&mut client, &parent_a).await;
    assert_eq!(
        side_a.parent_session_id.as_deref(),
        Some(parent_a.id.as_str())
    );

    // Project A's side chat exits with an unconfirmed background write interval.
    start_writable_side(&mut client, &side_a, "side-background-write").await;
    std::fs::write(project_a_dir.join("release-side-writer"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side_a.id.clone(),
                    only_if_idle: Some(true),
                }
            )
            .await,
            Response::SideChatClosed
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "project A background writer never became idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Project B runs a foreground write and tries to undo while Project A's side write is unconfirmed.
    let project_b = terminal_project(&mut client, &project_b_dir).await;
    let main_b = create_session(&mut client, project_b.clone(), "codex").await;
    send(
        &mut client,
        &main_b.id,
        "main-b-first",
        "main-foreground-write",
    )
    .await;
    wait(&mut client, &main_b.id, Status::Completed).await;
    assert_eq!(std::fs::read_to_string(&file_b).unwrap(), "main edit\n");

    let blocked = ask(
        &mut client,
        Request::UndoTurnChanges {
            session_id: main_b.id.clone(),
            request_id: "main-b-first".into(),
        },
    )
    .await;
    let expected_tag = format!("具备写权限的侧边聊天（{}）", side_a.id);
    assert!(
        matches!(&blocked, Response::Error { message, .. } if message.contains(&expected_tag)),
        "{blocked:?}"
    );

    // Navigating from Project B's error resolves Project A's side chat and owning parent session.
    let side_lookup = ask(
        &mut client,
        Request::Session {
            session_id: side_a.id.clone(),
        },
    )
    .await;
    assert!(
        matches!(
            &side_lookup,
            Response::Session { session }
                if session.project_id == project_a
                    && session.parent_session_id.as_deref() == Some(parent_a.id.as_str())
                    && session.side_write_pending.as_deref() == Some("side-write")
        ),
        "{side_lookup:?}"
    );
    let side_poll = ask(
        &mut client,
        Request::Poll {
            session_id: side_a.id.clone(),
            after: 0.0,
        },
    )
    .await;
    assert!(
        matches!(
            &side_poll,
            Response::Events { session, .. }
                if session.project_id == project_a
                    && session.parent_session_id.as_deref() == Some(parent_a.id.as_str())
        ),
        "{side_poll:?}"
    );

    // Confirming Project A's side writes clears the host-wide fence for subsequent turns in Project B.
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmSideWritesEnded {
                session_id: side_a.id,
                request_id: "side-write".into(),
            }
        )
        .await,
        Response::Session { session } if session.side_write_pending.is_none()
    ));
    std::fs::write(&file_b, "clean\n").unwrap();
    send(
        &mut client,
        &main_b.id,
        "main-b-after",
        "main-foreground-write",
    )
    .await;
    wait(&mut client, &main_b.id, Status::Completed).await;
    assert_eq!(std::fs::read_to_string(&file_b).unwrap(), "main edit\n");
    let reverted = ask(
        &mut client,
        Request::UndoTurnChanges {
            session_id: main_b.id,
            request_id: "main-b-after".into(),
        },
    )
    .await;
    assert!(
        matches!(
            reverted,
            Response::TurnChanges { ref changes } if changes.undo == TurnUndoStatus::Reverted
        ),
        "{reverted:?}"
    );
    assert_eq!(std::fs::read_to_string(&file_b).unwrap(), "clean\n");
}

#[tokio::test]
async fn default_inherit_side_chat_launches_and_reopens_for_codex_and_traex() {
    for agent in ["codex", "traex"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut client = host.client().await;
        let project = terminal_project(&mut client, root.path()).await;
        let parent = create_session(&mut client, project, agent).await;
        assert!(parent.permission_mode.is_none());
        assert!(matches!(
            send(&mut client, &parent.id, "main-init", "hello").await,
            Response::Accepted { duplicate: false }
        ));
        wait(&mut client, &parent.id, Status::Completed).await;

        let side = open_side(&mut client, &parent).await;
        assert_eq!(side.permission_mode.as_deref(), Some("inherit"));
        assert!(side.native_id.is_none());

        // New side chat sends the default `Some("inherit")` mode assigned by Store::open_side_chat.
        let created_send = ask(
            &mut client,
            Request::Send {
                session_id: side.id.clone(),
                request_id: "side-inherit-create".into(),
                text: "side-inherit-create".into(),
                model: None,
                effort: None,
                permission_mode: side.permission_mode.clone(),
                provider: Some(TurnProvider::Cli),
            },
        )
        .await;
        assert!(
            matches!(created_send, Response::Accepted { duplicate: false }),
            "{agent} create send: {created_send:?}"
        );
        let first_events = wait(&mut client, &side.id, Status::Completed).await;
        assert!(
            first_events.iter().any(|e| {
                matches!(&e.event, EventKind::Text { text } if text.contains("side-inherit-create"))
            }),
            "{agent} first events: {first_events:?}"
        );
        let Response::Session {
            session: created_side,
        } = ask(
            &mut client,
            Request::Session {
                session_id: side.id.clone(),
            },
        )
        .await
        else {
            panic!("{agent} side session after create");
        };
        assert_eq!(created_side.permission_mode.as_deref(), Some("inherit"));
        assert!(
            created_side
                .native_id
                .as_deref()
                .is_some_and(|id| id.starts_with("side-thread-"))
        );

        // Close and reopen via OpenAgentSession using the persisted `Some("inherit")` mode.
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(true),
                }
            )
            .await,
            Response::SideChatClosed
        ));
        let reopened = ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: side.id.clone(),
                provider: Some(TurnProvider::Cli),
            },
        )
        .await;
        assert!(
            matches!(reopened, Response::Ok),
            "{agent} reopen: {reopened:?}"
        );
        assert!(matches!(
            ask(
                &mut client,
                Request::Session {
                    session_id: side.id.clone()
                }
            )
            .await,
            Response::Session { session } if session.agent_session_open == Some(true)
        ));

        // Close again and reopen via a follow-up Send that explicitly passes `Some("inherit")`.
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(true),
                }
            )
            .await,
            Response::SideChatClosed
        ));
        let resumed_send = ask(
            &mut client,
            Request::Send {
                session_id: side.id.clone(),
                request_id: "side-inherit-reopen".into(),
                text: "side-inherit-reopen".into(),
                model: None,
                effort: None,
                permission_mode: Some("inherit".into()),
                provider: Some(TurnProvider::Cli),
            },
        )
        .await;
        assert!(
            matches!(resumed_send, Response::Accepted { duplicate: false }),
            "{agent} reopen send: {resumed_send:?}"
        );
        let resumed_events = wait(&mut client, &side.id, Status::Completed).await;
        assert!(
            resumed_events.iter().any(|e| {
                matches!(&e.event, EventKind::Text { text } if text.contains("side-inherit-reopen"))
            }),
            "{agent} resumed events: {resumed_events:?}"
        );
        assert!(matches!(
            ask(
                &mut client,
                Request::Session {
                    session_id: side.id.clone()
                }
            )
            .await,
            Response::Session { session }
                if session.native_id == created_side.native_id
                    && session.permission_mode.as_deref() == Some("inherit")
        ));
    }
}

#[tokio::test]
async fn undo_preserves_full_access_side_writes_in_an_unrelated_project() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let main_dir = root.path().join("main-project");
    let side_dir = root.path().join("side-project");
    std::fs::create_dir(&main_dir).unwrap();
    std::fs::create_dir(&side_dir).unwrap();
    let file = main_dir.join("shared.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut client = host.client().await;
    let side_project = terminal_project(&mut client, &side_dir).await;
    let parent = create_session(&mut client, side_project, "codex").await;
    send(&mut client, &parent.id, "parent-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;

    let main_project = terminal_project(&mut client, &main_dir).await;
    let main = create_session(&mut client, main_project, "codex").await;
    send(&mut client, &main.id, "main-write", "approval").await;
    let pending = permission(&wait(&mut client, &main.id, Status::Waiting).await);
    send_writable_side(
        &mut client,
        &side,
        "side-cross-project-write",
        "bypass_permissions",
        TurnProvider::Cli,
    )
    .await;
    wait(&mut client, &side.id, Status::Completed).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: main.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut client, &main.id, Status::Completed).await;
    assert!(events.iter().any(|event| matches!(&event.event,
        EventKind::TurnChanges { changes } if changes.summary.entries.iter().any(|entry| entry.path == "shared.txt")
    )));
    let undo = ask(
        &mut client,
        Request::UndoTurnChanges {
            session_id: main.id,
            request_id: "main-write".into(),
        },
    )
    .await;
    assert!(
        matches!(&undo, Response::Error { message, .. }
        if message.contains("具备写权限的侧边聊天")),
        "{undo:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
}

#[tokio::test]
async fn undo_ignores_prelaunch_rejection_and_fences_unconfirmed_native_exit() {
    for launch in [false, true] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("shared.txt");
        std::fs::write(&file, "before\n").unwrap();
        let mut client = host.client().await;
        let project = terminal_project(&mut client, root.path()).await;
        let parent = create_session(&mut client, project, "codex").await;
        send(&mut client, &parent.id, "parent-init", "hello").await;
        wait(&mut client, &parent.id, Status::Completed).await;
        let side = open_side(&mut client, &parent).await;

        let main = &parent.id;
        send(&mut client, main, "main-write", "approval-then-main-write").await;
        let pending = permission(&wait(&mut client, main, Status::Waiting).await);
        let provider = if launch {
            TurnProvider::Cli
        } else {
            TurnProvider::Configured {
                provider: None,
                environment: AgentEnvironment(
                    [("LATTE_TEST_LITERAL".into(), "changed".into())].into(),
                ),
            }
        };
        if launch {
            // Hold recovery at the native initialization boundary, not at a
            // guessed delay after the persisted Failed event.
            std::fs::write(root.path().join("hold-side-resume"), "").unwrap();
        }
        send_writable_side(&mut client, &side, "eof", "default", provider).await;
        let events = wait(&mut client, &side.id, Status::Failed).await;
        let inputs = std::fs::read_to_string(root.path().join("codex-inputs")).unwrap();
        assert_eq!(inputs.contains(r#""prompt": "eof""#), launch);
        if !launch {
            assert!(events.iter().any(|event| matches!(&event.event,
                EventKind::State { message: Some(message), .. } if message.contains("Agent 环境无法与原会话匹配")
            )));
        }
        assert!(matches!(
            ask(
                &mut client,
                Request::Approve {
                    session_id: main.clone(),
                    request_id: pending,
                    allow: true,
                }
            )
            .await,
            Response::Ok
        ));
        wait(&mut client, main, Status::Completed).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
        wait_for_agent_idle(&mut client, main, Status::Completed).await;
        if launch {
            wait_for_marker(&root.path().join("side-resume-entered")).await;
            let recovering = ask(
                &mut client,
                Request::Session {
                    session_id: side.id.clone(),
                },
            )
            .await;
            assert!(
                matches!(&recovering, Response::Session { session }
                if session.status == Status::Failed && session.agent_session_busy == Some(true)),
                "{recovering:?}"
            );
            let busy_undo = ask(
                &mut client,
                Request::UndoTurnChanges {
                    session_id: main.clone(),
                    request_id: "main-write".into(),
                },
            )
            .await;
            assert!(
                matches!(&busy_undo, Response::Error { message, .. }
                if message.contains("此主机仍有运行任务")),
                "{busy_undo:?}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
            std::fs::write(root.path().join("release-side-resume"), "").unwrap();
        }
        let settled = wait_for_agent_idle(&mut client, &side.id, Status::Failed).await;
        assert_eq!(settled.side_write_pending.is_some(), launch);
        let undo = ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.clone(),
                request_id: "main-write".into(),
            },
        )
        .await;
        if launch {
            assert!(
                matches!(&undo, Response::Error { message, .. }
                if message.contains("具备写权限的侧边聊天")),
                "{undo:?}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
        } else {
            assert!(
                matches!(&undo, Response::TurnChanges { changes }
                if changes.undo == TurnUndoStatus::Reverted),
                "{undo:?}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
        }
    }
}

/// Durable turn status can precede native recovery/queue settlement. Observe the
/// same live evidence as Undo without closing an actor or retrying a mutation.
async fn wait_for_agent_idle(client: &mut Client, id: &str, status: Status) -> Session {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = ask(
            client,
            Request::Session {
                session_id: id.into(),
            },
        )
        .await;
        let Response::Session { session } = response else {
            panic!("{response:?}")
        };
        assert_eq!(
            session.status, status,
            "unexpected recovery outcome: {session:?}"
        );
        if session.agent_session_busy == Some(false) {
            return session;
        }
        assert!(
            Instant::now() < deadline,
            "native runtime did not settle: {session:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn closing_a_side_chat_with_detached_writes_stays_unconfirmed_and_fences_undo() {
    check_detached_side_writes(false, false).await;
}

#[tokio::test]
async fn completed_side_turn_can_leave_detached_writes() {
    check_detached_side_writes(true, false).await;
    check_detached_side_writes(true, true).await;
}

async fn wait_for_marker(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "missing fixture marker: {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn pending_side_writes_started_after_main_completion_still_block_undo() {
    for open_only in [false, true] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("shared.txt");
        std::fs::write(&file, "before\n").unwrap();
        let mut client = host.client().await;
        let project = terminal_project(&mut client, root.path()).await;
        let main = create_session(&mut client, project, "codex").await;
        send(&mut client, &main.id, "main-init", "hello").await;
        wait(&mut client, &main.id, Status::Completed).await;
        let side = open_side(&mut client, &main).await;
        if open_only {
            send_writable_side(
                &mut client,
                &side,
                "hello",
                "bypass_permissions",
                TurnProvider::Cli,
            )
            .await;
            wait(&mut client, &side.id, Status::Completed).await;
            assert!(matches!(
                ask(
                    &mut client,
                    Request::ConfirmSideWritesEnded {
                        session_id: side.id.clone(),
                        request_id: "side-write".into(),
                    }
                )
                .await,
                Response::Session { session } if session.side_write_pending.is_none()
            ));
        }
        send(&mut client, &main.id, "main-write", "main-foreground-write").await;
        wait(&mut client, &main.id, Status::Completed).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
        if open_only {
            std::fs::write(root.path().join("side-open-detached-writer"), "").unwrap();
            assert!(matches!(
                ask(
                    &mut client,
                    Request::OpenAgentSession {
                        session_id: side.id.clone(),
                        provider: Some(TurnProvider::Cli),
                    }
                )
                .await,
                Response::Ok
            ));
        } else {
            send_writable_side(
                &mut client,
                &side,
                "side-detached-writer-complete",
                "bypass_permissions",
                TurnProvider::Cli,
            )
            .await;
            wait(&mut client, &side.id, Status::Completed).await;
        }
        let pids = std::fs::read_to_string(root.path().join("side-writer-pids")).unwrap();
        let worker = pids.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert!(matches!(
            ask(
                &mut client,
                Request::CloseAgentSession {
                    session_id: side.id.clone(),
                    only_if_idle: Some(false),
                }
            )
            .await,
            Response::SideChatClosed
        ));
        assert!(kill(Pid::from_raw(worker), None).is_ok());
        assert!(matches!(
            ask(
                &mut client,
                Request::UndoTurnChanges {
                    session_id: main.id.clone(),
                    request_id: "main-write".into(),
                }
            )
            .await,
            Response::Error { message, .. } if message.contains("写入结束时间待确认")
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
        std::fs::write(root.path().join("release-detached-writer"), "").unwrap();
        wait_for_marker(&root.path().join("detached-write-done")).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    }
}

#[tokio::test]
async fn concurrent_side_confirmation_preserves_a_new_resource_claim() {
    use continue_protocol::lifecycle::Resource;
    for new_owner in ["reopened", "writer"] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut writer = host.client().await;
        let mut reopened = host.client().await;
        let project = terminal_project(&mut writer, root.path()).await;
        let parent = create_session(&mut writer, project, "codex").await;
        send(&mut writer, &parent.id, "main-init", "hello").await;
        wait(&mut writer, &parent.id, Status::Completed).await;
        let side = open_side(&mut writer, &parent).await;
        let resource = Resource::AgentSession(side.id.clone());
        let server_id = writer.server_id().to_owned();
        writer
            .claim_resources("writer".into(), vec![resource.clone()])
            .await
            .unwrap();
        start_writable_side(&mut writer, &side, "hello").await;
        std::fs::write(root.path().join("hold-side-close"), "").unwrap();
        let id = side.id.clone();
        let closing = tokio::spawn(async move {
            ask(
                &mut writer,
                Request::ConfirmSideWritesEnded {
                    session_id: id,
                    request_id: "side-write".into(),
                },
            )
            .await
        });
        // The native SIGTERM handler holds the old actor open while the other
        // connection acknowledges a new claim, establishing the exact interleave.
        wait_for_marker(&root.path().join("side-close-entered")).await;
        reopened
            .claim_resources(new_owner.into(), vec![resource.clone()])
            .await
            .unwrap();
        std::fs::write(root.path().join("release-side-close"), "").unwrap();
        assert!(
            matches!(closing.await.unwrap(), Response::Session { session }
            if session.agent_closed_by_confirmation == Some(true))
        );
        assert!(matches!(
            ask(
                &mut reopened,
                Request::OpenAgentSession {
                    session_id: side.id.clone(),
                    provider: Some(TurnProvider::Cli),
                }
            )
            .await,
            Response::Ok
        ));
        reopened
            .close_owned_resources(server_id, new_owner.into(), vec![resource])
            .await
            .unwrap();
        assert!(
            matches!(ask(&mut reopened, Request::Session { session_id: side.id }).await,
            Response::Session { session } if session.agent_session_open == Some(false)),
            "the newer claim must retain responsibility for closing the new actor"
        );
    }
}

#[tokio::test]
async fn claim_before_confirmation_retains_ownership_when_open_or_send_follows() {
    use continue_protocol::lifecycle::Resource;
    for send_turn in [false, true] {
        let host = Host::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut writer = host.client().await;
        let mut reopened = host.client().await;
        let project = terminal_project(&mut writer, root.path()).await;
        let parent = create_session(&mut writer, project, "codex").await;
        send(&mut writer, &parent.id, "main-init", "hello").await;
        wait(&mut writer, &parent.id, Status::Completed).await;
        let side = open_side(&mut writer, &parent).await;
        let resource = Resource::AgentSession(side.id.clone());
        let server_id = writer.server_id().to_owned();
        writer
            .claim_resources("writer".into(), vec![resource.clone()])
            .await
            .unwrap();
        start_writable_side(&mut writer, &side, "hello").await;

        reopened
            .claim_resources("reopened".into(), vec![resource.clone()])
            .await
            .unwrap();
        // Model the desktop's Session lookup and Provider work between Claim and
        // Open/Send. A different connection completes the old actor's close here.
        assert!(
            matches!(ask(&mut reopened, Request::Session { session_id: side.id.clone() }).await,
            Response::Session { session } if session.agent_session_open == Some(true))
        );
        assert!(matches!(
            ask(
                &mut writer,
                Request::ConfirmSideWritesEnded {
                    session_id: side.id.clone(),
                    request_id: "side-write".into(),
                }
            )
            .await,
            Response::Session { session } if session.agent_closed_by_confirmation == Some(true)
        ));
        if send_turn {
            assert!(matches!(
                send(&mut reopened, &side.id, "after-close", "hello").await,
                Response::Accepted { duplicate: false }
            ));
            wait(&mut reopened, &side.id, Status::Completed).await;
        } else {
            assert!(matches!(
                ask(
                    &mut reopened,
                    Request::OpenAgentSession {
                        session_id: side.id.clone(),
                        provider: Some(TurnProvider::Cli),
                    }
                )
                .await,
                Response::Ok
            ));
        }
        assert!(
            matches!(ask(&mut reopened, Request::Session { session_id: side.id.clone() }).await,
            Response::Session { session } if session.agent_session_open == Some(true))
        );
        reopened
            .close_owned_resources(server_id, "reopened".into(), vec![resource])
            .await
            .unwrap();
        assert!(
            matches!(ask(&mut reopened, Request::Session { session_id: side.id }).await,
            Response::Session { session } if session.agent_session_open == Some(false))
        );
    }
}

#[tokio::test]
async fn superseded_connection_claim_cannot_admit_a_turn_or_steal_ownership() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut old = host.client().await;
    let mut current = host.client().await;
    let project = terminal_project(&mut old, root.path()).await;
    let main = create_session(&mut old, project, "codex").await;
    let resource = Resource::AgentSession(main.id.clone());
    old.claim_resources("old".into(), vec![resource.clone()])
        .await
        .unwrap();
    current
        .claim_resources("current".into(), vec![resource.clone()])
        .await
        .unwrap();
    assert!(matches!(send(&mut old, &main.id, "stale", "hello").await,
        Response::Error { message, .. } if message.contains("资源认领已变化")));
    assert!(
        matches!(ask(&mut old, Request::Poll { session_id: main.id.clone(), after: 0.0 }).await,
        Response::Events { session, events, .. } if session.agent_session_open == Some(false) && events.is_empty())
    );
    assert!(matches!(
        send(&mut current, &main.id, "current", "hello").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut current, &main.id, Status::Completed).await;
    current
        .close_owned_resources(
            current.server_id().to_owned(),
            "current".into(),
            vec![resource],
        )
        .await
        .unwrap();
    assert!(
        matches!(ask(&mut current, Request::Session { session_id: main.id }).await,
        Response::Session { session } if session.agent_session_open == Some(false))
    );
}

#[tokio::test]
async fn project_runtime_inventory_includes_side_chat_beyond_parent_history_limit() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project.clone(), "codex").await;
    send(&mut client, &parent.id, "init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    send_writable_side(&mut client, &side, "approval", "default", TurnProvider::Cli).await;
    wait(&mut client, &side.id, Status::Waiting).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: parent.id.clone(),
                only_if_idle: Some(true),
            }
        )
        .await,
        Response::Ok
    ));
    for _ in 0..500 {
        create_session(&mut client, project.clone(), "codex").await;
    }
    assert!(
        matches!(ask(&mut client, Request::Sessions { project_id: project.clone() }).await,
        Response::Sessions { sessions } if sessions.len() == 500 && !sessions.iter().any(|s| s.id == parent.id))
    );
    let Response::ProjectAgentSessions { sessions, next } = ask(
        &mut client,
        Request::ProjectAgentSessions {
            project_id: project.clone(),
            after: None,
        },
    )
    .await
    else {
        panic!("managed inventory");
    };
    assert!(next.is_none());
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, side.id);
    assert_eq!(sessions[0].agent_session_open, Some(true));
    assert_eq!(sessions[0].agent_session_busy, Some(true));
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: side.id,
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::SideChatClosed
    ));
    assert!(
        matches!(ask(&mut client, Request::ProjectAgentSessions { project_id: project, after: None }).await,
        Response::ProjectAgentSessions { sessions, next: None } if sessions.is_empty())
    );
}

#[tokio::test]
async fn cross_connection_cleanup_reclaims_capacity_without_reviving_old_claims() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut control = host.client().await;
    let mut cleanup = host.client().await;
    let project = terminal_project(&mut control, root.path()).await;
    let session = create_session(&mut control, project, "codex").await;
    let resource = Resource::AgentSession(session.id.clone());
    let server_id = control.server_id().to_owned();
    control
        .claim_resources("app".into(), vec![resource.clone()])
        .await
        .unwrap();
    cleanup
        .close_owned_resources(server_id.clone(), "app".into(), vec![resource.clone()])
        .await
        .unwrap();
    // Resource intents are claimed before creation. Releasing them on another
    // native lane must not exhaust this long-lived connection's 4096-entry bound.
    for batch in 0..33 {
        let resources: Vec<_> = (0..128)
            .map(|n| Resource::AgentSession(format!("intent-{batch}-{n}")))
            .collect();
        control
            .claim_resources("app".into(), resources.clone())
            .await
            .unwrap();
        cleanup
            .close_owned_resources(server_id.clone(), "app".into(), resources)
            .await
            .unwrap();
    }
    assert!(
        matches!(send(&mut control, &session.id, "stale", "hello").await,
        Response::Error { message, .. } if message.contains("资源认领已变化"))
    );
    control
        .claim_resources("app".into(), vec![resource.clone()])
        .await
        .unwrap();
    assert!(matches!(
        send(&mut control, &session.id, "fresh", "hello").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut control, &session.id, Status::Completed).await;
    cleanup
        .close_owned_resources(server_id, "app".into(), vec![resource])
        .await
        .unwrap();
    assert!(
        matches!(ask(&mut control, Request::Session { session_id: session.id }).await,
        Response::Session { session } if session.agent_session_open == Some(false))
    );
}

#[tokio::test]
async fn archive_retires_parent_and_side_ownership_before_unowned_reopen() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut control = host.client().await;
    let mut archive = host.client().await;
    let project = terminal_project(&mut control, root.path()).await;
    let parent = create_session(&mut control, project, "codex").await;
    let main_resource = Resource::AgentSession(parent.id.clone());
    control
        .claim_resources("old-app".into(), vec![main_resource.clone()])
        .await
        .unwrap();
    send(&mut control, &parent.id, "init", "hello").await;
    wait(&mut control, &parent.id, Status::Completed).await;
    let side = open_side(&mut control, &parent).await;
    let side_resource = Resource::AgentSession(side.id.clone());
    control
        .claim_resources("old-app".into(), vec![side_resource.clone()])
        .await
        .unwrap();
    send(&mut control, &side.id, "side", "hello").await;
    wait(&mut control, &side.id, Status::Completed).await;
    assert!(
        matches!(ask(&mut archive, Request::ArchiveSession { session_id: parent.id.clone(), archived: true }).await,
        Response::Session { session } if session.archived)
    );
    assert!(
        matches!(ask(&mut archive, Request::ProjectAgentSessions { project_id: parent.project_id.clone(), after: None }).await,
        Response::ProjectAgentSessions { sessions, .. } if sessions.is_empty())
    );
    ask(
        &mut archive,
        Request::ArchiveSession {
            session_id: parent.id.clone(),
            archived: false,
        },
    )
    .await;
    let mut unowned = host.client().await;
    for id in [&parent.id, &side.id] {
        assert!(matches!(
            ask(
                &mut unowned,
                Request::OpenAgentSession {
                    session_id: id.clone(),
                    provider: Some(TurnProvider::Cli)
                }
            )
            .await,
            Response::Ok
        ));
    }
    assert!(
        unowned
            .adopt_resources(
                unowned.server_id().to_owned(),
                "old-app".into(),
                "new-app".into(),
                vec![main_resource, side_resource]
            )
            .await
            .unwrap()
            .is_empty(),
        "archived child ownership must not survive into unrelated reopens"
    );
}

#[tokio::test]
async fn durable_unknown_main_close_blocks_undo_quit_and_replacement_until_confirmed() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let main = create_session(&mut client, project, "codex").await;
    send(&mut client, &main.id, "edit", "main-foreground-write").await;
    wait(&mut client, &main.id, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: main.id.clone(),
                only_if_idle: Some(true)
            }
        )
        .await,
        Response::Ok
    ));
    let resource = Resource::AgentSession(main.id.clone());
    client
        .claim_resources("app".into(), vec![resource.clone()])
        .await
        .unwrap();
    // Model a close which has lost its actor but retained its durable uncertainty.
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute("INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,'close unconfirmed','close-token')", [&main.id]).unwrap();
    for _ in 0..2 {
        assert!(
            client
                .close_owned_resources(
                    client.server_id().to_owned(),
                    "app".into(),
                    vec![resource.clone()]
                )
                .await
                .is_err()
        );
        assert!(
            matches!(ask(&mut client, Request::UndoTurnChanges { session_id: main.id.clone(), request_id: "edit".into() }).await,
            Response::Error { message, .. } if message.contains("关闭状态待确认"))
        );
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenAgentSession {
                    session_id: main.id.clone(),
                    provider: Some(TurnProvider::Cli)
                }
            )
            .await,
            Response::Error { .. }
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: main.id.clone(),
                close_id: "close-token".into()
            }
        )
        .await,
        Response::Session { .. }
    ));
    assert!(
        matches!(ask(&mut client, Request::UndoTurnChanges { session_id: main.id.clone(), request_id: "edit".into() }).await,
        Response::TurnChanges { changes } if changes.undo == TurnUndoStatus::Reverted)
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");

    // Direct user continuation is admitted without requiring prior manual close
    // confirmation, while atomically promoting the unconfirmed close token into
    // durable unconfirmed_background_writes so Undo and Quit stay fenced until
    // explicitly confirmed.
    std::fs::write(root.path().join("codex-inputs"), "").unwrap();
    db.execute(
        "INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,'close unconfirmed','close-token-2')",
        [&main.id],
    )
    .unwrap();
    assert!(matches!(
        send(&mut client, &main.id, "continue-directly", "hello").await,
        Response::Accepted { duplicate: false }
    ));
    client
        .claim_resources("app".into(), vec![resource.clone()])
        .await
        .unwrap();
    wait(&mut client, &main.id, Status::Completed).await;
    assert!(matches!(
        ask(&mut client, Request::Session { session_id: main.id.clone() }).await,
        Response::Session { session }
            if session.agent_close_pending.as_deref() == Some("close-token-2")
    ));
    assert!(
        client
            .close_owned_resources(
                client.server_id().to_owned(),
                "app".into(),
                vec![resource.clone()]
            )
            .await
            .is_err(),
        "Quit must stay fenced until unconfirmed background work is confirmed"
    );
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.id.clone(),
                request_id: "continue-directly".into()
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: main.id.clone(),
                close_id: "close-token-2".into()
            }
        )
        .await,
        Response::Session { session } if session.agent_close_pending.is_none()
    ));
    client
        .close_owned_resources(client.server_id().to_owned(), "app".into(), vec![resource])
        .await
        .unwrap();
}

async fn check_detached_side_writes(completed: bool, restart_server: bool) {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let main = create_session(&mut client, project, "codex").await;
    send(&mut client, &main.id, "main-init", "hello").await;
    wait(&mut client, &main.id, Status::Completed).await;
    let side = open_side(&mut client, &main).await;
    send_writable_side(
        &mut client,
        &side,
        if completed {
            "side-detached-writer-complete"
        } else {
            "side-detached-writer"
        },
        "bypass_permissions",
        TurnProvider::Cli,
    )
    .await;
    let status = if completed {
        Status::Completed
    } else {
        Status::Waiting
    };
    wait(&mut client, &side.id, status.clone()).await;
    if !completed {
        assert!(matches!(
            ask(
                &mut client,
                Request::ConfirmSideWritesEnded {
                    session_id: side.id.clone(),
                    request_id: "side-write".into(),
                }
            )
            .await,
            Response::Error { .. }
        ));
    }
    let pids = std::fs::read_to_string(root.path().join("side-writer-pids")).unwrap();
    let mut pids = pids.split_whitespace().map(|pid| pid.parse().unwrap());
    let cli = pids.next().unwrap();
    let worker = pids.next().unwrap();
    let close = || Request::CloseAgentSession {
        session_id: side.id.clone(),
        only_if_idle: Some(false),
    };
    assert!(matches!(
        ask(&mut client, close()).await,
        Response::SideChatClosed
    ));
    assert_gone(cli).await;
    assert!(kill(Pid::from_raw(worker), None).is_ok());
    let mut reconnect = if restart_server {
        drop(client);
        kill(Pid::from_raw(host.process.id() as i32), Signal::SIGINT).unwrap();
        assert!(host.process.wait().unwrap().success());
        host.process = Host::spawn(host.directory.path(), &[]);
        host.wait_ready().await;
        client = host.client().await;
        host.client().await
    } else {
        host.client().await
    };
    assert!(kill(Pid::from_raw(worker), None).is_ok());
    assert!(matches!(
        ask(&mut reconnect, close()).await,
        Response::SideChatClosed
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
    send(&mut client, &main.id, "main-write", "approval").await;
    let pending = permission(&wait(&mut client, &main.id, Status::Waiting).await);
    std::fs::write(root.path().join("release-detached-writer"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.path().join("detached-write-done").exists() {
        assert!(Instant::now() < deadline, "detached writer did not finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: main.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    let events = wait(&mut client, &main.id, Status::Completed).await;
    assert!(events.iter().any(|event| matches!(&event.event,
        EventKind::TurnChanges { changes } if changes.summary.entries.iter().any(|entry| entry.path == "shared.txt")
    )));
    let response = ask(
        &mut client,
        Request::UndoTurnChanges {
            session_id: main.id.clone(),
            request_id: "main-write".into(),
        },
    )
    .await;
    assert!(
        matches!(&response, Response::Error { message, .. }
        if message.contains(&side.id) && message.contains("写入结束时间待确认")),
        "{response:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "side edit\n");
    assert!(matches!(
        ask(
            &mut reconnect,
            Request::ConfirmSideWritesEnded {
                session_id: side.id.clone(),
                request_id: "side-write".into(),
            }
        )
        .await,
        Response::Session { session } if session.side_write_pending.is_none()
            && session.agent_closed_by_confirmation == Some(false)
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.id,
                request_id: "main-write".into(),
            }
        )
        .await,
        Response::Error { message, .. } if message.contains("与本轮同时执行")
    ));
    wait(
        &mut client,
        &side.id,
        if completed { status } else { Status::Unknown },
    )
    .await;
}

#[tokio::test]
async fn an_interrupted_writable_side_chat_can_reopen_and_archive_its_parent() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project, "codex").await;
    send(&mut client, &parent.id, "main-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    send_writable_side(&mut client, &side, "wait", "default", TurnProvider::Cli).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let path = root.path().join("codex-inputs");
        if std::fs::read_to_string(path)
            .is_ok_and(|contents| contents.contains("\"prompt\": \"wait\""))
        {
            break;
        }
        assert!(Instant::now() < deadline, "side chat did not reach the CLI");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: side.id.clone(),
                only_if_idle: Some(false),
            }
        )
        .await,
        Response::SideChatClosed
    ));
    assert!(matches!(ask(&mut client, Request::OpenSideChat {
        session_id: parent.id.clone(), side_id: Some(side.id.clone()),
    }).await, Response::Session { session } if session.id == side.id && session.status == Status::Unknown));
    assert!(matches!(
        send(&mut client, &side.id, "resumed-side", "hello").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &side.id, Status::Completed).await;
    assert!(matches!(ask(&mut client, Request::ArchiveSession {
        session_id: parent.id.clone(), archived: true,
    }).await, Response::Session { session } if session.archived));
    assert!(matches!(ask(&mut client, Request::Poll {
        session_id: side.id, after: 0.0,
    }).await, Response::Events { session, .. } if session.agent_session_open == Some(false) &&
        session.side_write_pending.as_deref() == Some("side-write")));
}

#[tokio::test]
async fn side_write_confirmation_handles_an_actor_without_a_native_process() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project, "codex").await;
    send(&mut client, &parent.id, "main-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    std::fs::write(root.path().join("fail-side-initialization"), "").unwrap();
    send_writable_side(
        &mut client,
        &side,
        "never sent",
        "default",
        TurnProvider::Cli,
    )
    .await;
    wait(&mut client, &side.id, Status::Failed).await;
    assert!(matches!(ask(&mut client, Request::Poll {
        session_id: side.id.clone(), after: 0.0
    }).await, Response::Events { session, .. } if session.agent_session_open == Some(false) &&
        session.side_write_pending.as_deref() == Some("side-write")));
    assert!(matches!(ask(&mut client, Request::ConfirmSideWritesEnded {
        session_id: side.id, request_id: "side-write".into(),
    }).await, Response::Session { session } if session.side_write_pending.is_none()
        && session.agent_closed_by_confirmation == Some(true)));
}

#[tokio::test]
async fn retrying_a_side_write_confirmation_preserves_reopened_resource_ownership() {
    use continue_protocol::lifecycle::Resource;

    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut writer = host.client().await;
    let project = terminal_project(&mut writer, root.path()).await;
    let parent = create_session(&mut writer, project, "codex").await;
    send(&mut writer, &parent.id, "main-init", "hello").await;
    wait(&mut writer, &parent.id, Status::Completed).await;
    let side = open_side(&mut writer, &parent).await;
    let resource = Resource::AgentSession(side.id.clone());
    let server_id = writer.server_id().to_owned();
    writer
        .claim_resources("writer".into(), vec![resource.clone()])
        .await
        .unwrap();
    start_writable_side(&mut writer, &side, "hello").await;
    let confirm = || Request::ConfirmSideWritesEnded {
        session_id: side.id.clone(),
        request_id: "side-write".into(),
    };
    assert!(matches!(
        ask(&mut writer, confirm()).await,
        Response::Session { session } if session.side_write_pending.is_none()
            && session.agent_session_open == Some(false)
            && session.agent_closed_by_confirmation == Some(true)
    ));

    let mut reopened = host.client().await;
    reopened
        .claim_resources("reopened".into(), vec![resource.clone()])
        .await
        .unwrap();
    assert!(matches!(
        send(
            &mut reopened,
            &side.id,
            "read-only-after-confirmation",
            "hello"
        )
        .await,
        Response::Accepted { .. }
    ));
    wait(&mut reopened, &side.id, Status::Completed).await;
    assert!(matches!(
        ask(&mut writer, confirm()).await,
        Response::Session { session } if session.side_write_pending.is_none()
            && session.agent_session_open == Some(true)
            && session.agent_closed_by_confirmation == Some(false)
    ));
    reopened
        .close_owned_resources(server_id, "reopened".into(), vec![resource])
        .await
        .unwrap();
    assert!(
        matches!(
            ask(&mut reopened, Request::Session { session_id: side.id }).await,
            Response::Session { session } if session.agent_session_open == Some(false)
                && session.agent_closed_by_confirmation.is_none()
        ),
        "the reopened owner's exit must close the side chat"
    );
}

#[tokio::test]
async fn main_and_read_only_side_closes_can_be_verified_after_a_restart() {
    let mut host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project, "codex").await;
    send(&mut client, &parent.id, "main-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    send(&mut client, &side.id, "read-only", "hello").await;
    wait(&mut client, &side.id, Status::Completed).await;
    drop(client);

    // Simulate interruption after the close journal commits and before its
    // acknowledgement. Use the previous Server's record format as well.
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    for id in [&parent.id, &side.id] {
        db.execute(
            "INSERT INTO unconfirmed_agent_closes(session_id,reason) VALUES (?1,'close unknown')",
            [id],
        )
        .unwrap();
    }
    drop(db);
    host.process.kill().unwrap();
    host.process.wait().unwrap();
    std::fs::remove_file(host.directory.path().join("control.sock")).unwrap();
    host.process = Host::spawn(host.directory.path(), &[]);
    host.wait_ready().await;
    let mut client = host.client().await;
    for id in [&side.id, &parent.id] {
        let lookup = || Request::Session {
            session_id: id.clone(),
        };
        let close = || Request::CloseAgentSession {
            session_id: id.clone(),
            only_if_idle: Some(false),
        };
        let Response::Session { session } = ask(&mut client, lookup()).await else {
            panic!("session")
        };
        assert!(session.side_write_pending.is_none());
        let close_id = session.agent_close_pending.expect("durable close");
        assert!(matches!(
            ask(&mut client, close()).await,
            Response::Error { .. }
        ));
        assert!(matches!(ask(&mut client, Request::ConfirmAgentClosed {
            session_id: id.clone(), close_id,
        }).await, Response::Session { session } if session.agent_close_pending.is_none()));
        assert!(matches!(
            send(&mut client, id, &format!("resumed-{id}"), "hello").await,
            Response::Accepted { .. }
        ));
        wait(&mut client, id, Status::Completed).await;
        assert!(matches!(ask(&mut client, close()).await, Response::Ok));
    }
    assert!(
        matches!(ask(&mut client, Request::ArchiveSession { session_id: parent.id, archived: true }).await,
        Response::Session { session } if session.archived)
    );
}

#[tokio::test]
async fn a_missing_side_cli_does_not_block_undo() {
    use std::os::unix::fs::PermissionsExt;

    let cli_dir = tempfile::tempdir().unwrap();
    let cli = cli_dir.path().join("claude");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
if [ "$1" = "--help" ]; then
    rm -- "$0"
fi
exec "$LATTE_FIXTURE_CLAUDE" "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py");
    let host = Host::start_with_environment(&[
        ("CONTINUE_CLAUDE", cli.as_os_str()),
        ("LATTE_FIXTURE_CLAUDE", fixture.as_os_str()),
    ])
    .await;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project.clone(), "claude").await;
    send(&mut client, &parent.id, "parent-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;

    let main = create_session(&mut client, project, "codex").await;
    send(
        &mut client,
        &main.id,
        "main-write",
        "approval-then-main-write",
    )
    .await;
    let pending = permission(&wait(&mut client, &main.id, Status::Waiting).await);
    send_writable_side(&mut client, &side, "hello", "default", TurnProvider::Cli).await;
    assert!(!cli.exists());
    let events = wait(&mut client, &side.id, Status::Failed).await;
    assert!(events.iter().any(|event| matches!(&event.event,
        EventKind::State { message: Some(message), .. } if message.contains("无法启动 Agent claude")
    )));
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: main.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &main.id, Status::Completed).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "main edit\n");
    let response = ask(
        &mut client,
        Request::UndoTurnChanges {
            session_id: main.id,
            request_id: "main-write".into(),
        },
    )
    .await;
    assert!(
        matches!(&response, Response::TurnChanges { changes }
        if changes.undo == TurnUndoStatus::Reverted),
        "{response:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
}

#[tokio::test]
async fn history_pages_past_one_hundred_and_can_reopen_the_oldest_chat() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project, "codex").await;
    send(&mut client, &parent.id, "parent-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let oldest = open_side(&mut client, &parent).await;
    for _ in 0..100 {
        open_side(&mut client, &parent).await;
    }
    let history = |before| Request::SideChatHistory {
        session_id: parent.id.clone(),
        before,
    };
    let Response::SideChatHistory {
        sessions,
        next: Some(next),
    } = ask(&mut client, history(None)).await
    else {
        panic!("first page")
    };
    assert_eq!(sessions.len(), 100);
    assert_eq!(sessions.last().unwrap().id, next);
    assert!(!sessions.iter().any(|entry| entry.id == oldest.id));
    open_side(&mut client, &parent).await;
    assert!(matches!(ask(&mut client, history(Some(next))).await,
        Response::SideChatHistory { sessions, next: None } if sessions.len() == 1 && sessions[0].id == oldest.id
    ));
    assert!(matches!(ask(&mut client, Request::OpenSideChat {
        session_id: parent.id, side_id: Some(oldest.id.clone()),
    }).await, Response::Session { session } if session.id == oldest.id));
}

#[tokio::test]
async fn failed_close_journal_keeps_actor_for_repeated_close_and_reconfigure_attempts() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let main = create_session(&mut client, project, "codex").await;
    send(&mut client, &main.id, "init", "hello").await;
    wait(&mut client, &main.id, Status::Completed).await;
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_close_journal BEFORE INSERT ON unconfirmed_agent_closes BEGIN SELECT RAISE(FAIL, 'injected close journal write failure'); END;").unwrap();
    // Configuration replacement also must retain the old handle if it cannot
    // first journal the close. The rejected request cannot enter the ledger.
    assert!(matches!(ask(&mut client, Request::Send {
        session_id: main.id.clone(), request_id: "reconfigure".into(), text: "hello".into(),
        model: None, effort: None, permission_mode: Some("bypass_permissions".into()), provider: Some(TurnProvider::Cli),
    }).await, Response::Error { message, .. } if message.contains("injected")));
    for _ in 0..2 {
        assert!(matches!(ask(&mut client, Request::CloseAgentSession {
            session_id: main.id.clone(), only_if_idle: Some(false),
        }).await, Response::Error { message, .. } if message.contains("injected")));
        assert!(
            matches!(ask(&mut client, Request::Session { session_id: main.id.clone() }).await,
            Response::Session { session } if session.agent_session_open == Some(true) && session.agent_close_pending.is_none())
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM requests WHERE id='reconfigure'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER fail_close_journal").unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: main.id.clone(),
                only_if_idle: Some(false)
            }
        )
        .await,
        Response::Ok
    ));
    assert!(
        matches!(ask(&mut client, Request::Session { session_id: main.id }).await,
        Response::Session { session } if session.agent_session_open == Some(false))
    );
}

#[tokio::test]
async fn open_only_side_resume_journals_hook_writes_without_a_user_turn() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;
    let parent = create_session(&mut client, project.clone(), "claude").await;
    send(&mut client, &parent.id, "parent-init", "hello").await;
    wait(&mut client, &parent.id, Status::Completed).await;
    let side = open_side(&mut client, &parent).await;
    start_writable_side(&mut client, &side, "hello").await;
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmSideWritesEnded {
                session_id: side.id.clone(),
                request_id: "side-write".into(),
            }
        )
        .await,
        Response::Session { session } if session.side_write_pending.is_none()
    ));

    let main = create_session(&mut client, project, "codex").await;
    send(&mut client, &main.id, "main-write", "approval").await;
    let pending = permission(&wait(&mut client, &main.id, Status::Waiting).await);
    std::fs::write(root.path().join("side-resume-hook-enabled"), "").unwrap();
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: side.id.clone(),
                provider: Some(TurnProvider::Cli),
            }
        )
        .await,
        Response::Ok
    ));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "side resume hook edit\n"
    );
    let Response::Events {
        session, events, ..
    } = ask(
        &mut client,
        Request::Poll {
            session_id: side.id.clone(),
            after: 0.0,
        },
    )
    .await
    else {
        panic!("side history");
    };
    let launch_id = session
        .side_write_pending
        .expect("open-only write interval");
    assert_ne!(launch_id, "side-write");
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
            Request::ConfirmSideWritesEnded {
                session_id: side.id.clone(),
                request_id: "side-write".into(),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: side.id.clone(),
                only_if_idle: Some(true),
            }
        )
        .await,
        Response::SideChatClosed
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: main.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &main.id, Status::Completed).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.id.clone(),
                request_id: "main-write".into(),
            }
        )
        .await,
        Response::Error { message, .. } if message.contains("写入结束时间待确认")
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmSideWritesEnded {
                session_id: side.id,
                request_id: launch_id,
            }
        )
        .await,
        Response::Session { session } if session.side_write_pending.is_none()
    ));
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: main.id.clone(),
                request_id: "main-write".into(),
            }
        )
        .await,
        Response::Error { message, .. } if message.contains("与本轮同时执行")
    ));
    send(&mut client, &main.id, "later", "main-foreground-write").await;
    wait(&mut client, &main.id, Status::Completed).await;
    assert!(matches!(ask(&mut client, Request::UndoTurnChanges {
        session_id: main.id, request_id: "later".into(),
    }).await, Response::TurnChanges { changes } if changes.undo == TurnUndoStatus::Reverted));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "side resume hook edit\n"
    );
}

#[tokio::test]
async fn side_chat_supports_model_and_slash_skills_while_rejecting_control_commands() {
    let host = Host::start().await;
    let root = tempfile::tempdir().unwrap();
    let claude_skill = root.path().join(".claude/skills/review-code-changes");
    std::fs::create_dir_all(&claude_skill).unwrap();
    std::fs::write(
        claude_skill.join("SKILL.md"),
        "---\nname: review-code-changes\ndescription: Review diffs\n---\nBody\n",
    )
    .unwrap();
    let codex_skill = root.path().join(".codex/skills/fixture-codex-skill");
    std::fs::create_dir_all(&codex_skill).unwrap();
    std::fs::write(
        codex_skill.join("SKILL.md"),
        "---\nname: fixture-codex-skill\ndescription: Fixture Codex skill\n---\nBody\n",
    )
    .unwrap();

    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;

    // 1. Claude side chat: model-initiated Skill tool (both read-only and writable) + explicit /skill + /compact blocked.
    let claude_parent = create_session(&mut client, project.clone(), "claude").await;
    assert!(matches!(
        send(&mut client, &claude_parent.id, "claude-init", "approve").await,
        Response::Accepted { duplicate: false }
    ));
    let pending = permission(&wait(&mut client, &claude_parent.id, Status::Waiting).await);

    // While parent waits on approval, an `inherit` side chat downgrades to read-only (`permission_mode: None`).
    let claude_readonly_side = open_side(&mut client, &claude_parent).await;
    assert!(matches!(
        send(
            &mut client,
            &claude_readonly_side.id,
            "claude-readonly-model-skill",
            "model-skill-call"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let ro_events = wait(&mut client, &claude_readonly_side.id, Status::Completed).await;
    assert!(ro_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Tool { name, input, .. }
            if name == "Skill" && input["skill"] == "review-code-changes"
    )));
    assert!(ro_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("SIDE_MODEL_SKILL_OK")
    )));
    assert!(matches!(
        ask(
            &mut client,
            Request::Session {
                session_id: claude_readonly_side.id.clone()
            }
        )
        .await,
        Response::Session { session } if session.permission_mode.is_none()
    ));

    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: claude_parent.id.clone(),
                request_id: pending,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &claude_parent.id, Status::Completed).await;

    let claude_side = open_side(&mut client, &claude_parent).await;
    assert!(matches!(
        send(
            &mut client,
            &claude_side.id,
            "claude-side-model-skill",
            "model-skill-call"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let events = wait(&mut client, &claude_side.id, Status::Completed).await;
    assert!(events.iter().any(|e| matches!(
        &e.event,
        EventKind::Tool { name, input, .. }
            if name == "Skill" && input["skill"] == "review-code-changes"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("SIDE_MODEL_SKILL_OK")
    )));

    // Explicit `/review-code-changes` skill succeeds while `/compact` fails closed without tearing down the warm side chat.
    assert!(matches!(
        send(
            &mut client,
            &claude_side.id,
            "claude-side-slash-skill",
            "/review-code-changes 评审下"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let slash_events = wait(&mut client, &claude_side.id, Status::Completed).await;
    assert!(slash_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("/review-code-changes 评审下")
    )));

    assert!(matches!(
        send(
            &mut client,
            &claude_side.id,
            "claude-side-compact",
            "/compact"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let blocked_events = wait(&mut client, &claude_side.id, Status::Failed).await;
    assert!(blocked_events.iter().any(|e| matches!(
        &e.event,
        EventKind::State { message: Some(msg), .. } if msg.contains("侧边聊天不支持原生控制命令 /compact")
    )));

    assert!(matches!(
        send(
            &mut client,
            &claude_side.id,
            "claude-side-slash-skill-followup",
            "/review-code-changes 第二轮评审"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let followup_events = wait(&mut client, &claude_side.id, Status::Completed).await;
    assert!(followup_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("/review-code-changes 第二轮评审")
    )));

    // 2. Codex side chat: explicit `/fixture-codex-skill` succeeds while `/compact` and `/review` fail closed.
    let codex_parent = create_session(&mut client, project, "codex").await;
    assert!(matches!(
        send(&mut client, &codex_parent.id, "codex-init", "hello").await,
        Response::Accepted { duplicate: false }
    ));
    wait(&mut client, &codex_parent.id, Status::Completed).await;

    let codex_side = open_side(&mut client, &codex_parent).await;
    assert!(matches!(
        send(
            &mut client,
            &codex_side.id,
            "codex-side-skill",
            "/fixture-codex-skill 评审侧聊\n\n> 引用片段"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let codex_events = wait(&mut client, &codex_side.id, Status::Completed).await;
    assert!(codex_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("CODEX:SKILL:fixture-codex-skill:") && text.contains("评审侧聊")
    )));

    assert!(matches!(
        send(
            &mut client,
            &codex_side.id,
            "codex-side-compact",
            "/compact"
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let codex_blocked = wait(&mut client, &codex_side.id, Status::Failed).await;
    assert!(codex_blocked.iter().any(|e| matches!(
        &e.event,
        EventKind::State { message: Some(msg), .. } if msg.contains("侧边聊天不支持原生控制命令 /compact")
    )));
}

#[tokio::test]
async fn claude_side_chat_disables_cron_on_fork_and_resume_while_main_keeps_cron_enabled() {
    let directory = tempfile::Builder::new()
        .prefix("continue-")
        .tempdir_in("/tmp")
        .unwrap();
    fixture_bridge::prepare(
        directory.path(),
        &[],
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
    );
    let process =
        Host::spawn_with_removed_environment(directory.path(), &[], &["CLAUDE_CODE_DISABLE_CRON"]);
    let host = Host { directory, process };
    host.wait_ready().await;
    let root = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let project = terminal_project(&mut client, root.path()).await;

    let parent = create_session(&mut client, project, "claude").await;
    assert!(matches!(
        send(&mut client, &parent.id, "main-cron", "cron-status").await,
        Response::Accepted { duplicate: false }
    ));
    let main_events = wait(&mut client, &parent.id, Status::Completed).await;
    assert!(main_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("cron:unset:unset")
    )));

    // Turn 1 (`--fork-session`, default read-only side chat): cron disabled in env and settings.
    let side = open_side(&mut client, &parent).await;
    assert!(matches!(
        send(&mut client, &side.id, "side-cron-fork", "cron-status").await,
        Response::Accepted { duplicate: false }
    ));
    let fork_events = wait(&mut client, &side.id, Status::Completed).await;
    assert!(fork_events.iter().any(|e| matches!(
        &e.event,
        EventKind::Text { text } if text.contains("cron:1:1")
    )));
    let turn1_end = fork_events.last().expect("turn 1 events").seq;

    // Close and resume Turn 2 with `permission_mode: inherit`: cron must remain disabled.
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
        ask(
            &mut client,
            Request::Send {
                session_id: side.id.clone(),
                request_id: "side-cron-resume".into(),
                text: "cron-status".into(),
                model: None,
                effort: None,
                permission_mode: Some("inherit".into()),
                provider: Some(TurnProvider::Cli),
            }
        )
        .await,
        Response::Accepted { duplicate: false }
    ));
    let resume_events = wait(&mut client, &side.id, Status::Completed).await;
    assert!(
        resume_events
            .iter()
            .filter(|e| e.seq > turn1_end)
            .any(|e| matches!(
                &e.event,
                EventKind::Text { text } if text.contains("cron:1:1")
            ))
    );
}
