//! Final server binary and deterministic Antigravity CLI, over the public host protocol.
mod common;
use common::*;
use continue_protocol::Effort;

async fn create(client: &mut Client, project_id: &str) -> String {
    match ask(
        client,
        Request::CreateSession {
            project_id: project_id.into(),
            agent: "agy".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    {
        Response::Session { session } => session.id,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn agy_catalog_settings_and_cross_process_resume() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let Response::Hello { agents, .. } = ask(
        &mut client,
        Request::Hello {
            version: VERSION,
            timeout_profile: None,
        },
    )
    .await
    else {
        panic!("hello")
    };
    for id in ["agy", "claude", "opencode"] {
        assert!(agents.iter().any(|a| a.id == id && a.available), "{id}");
    }
    assert!(
        agents
            .iter()
            .find(|a| a.id == "agy")
            .unwrap()
            .provider_protocols
            .is_empty()
    );
    let folder = tempfile::tempdir().unwrap();
    let project = terminal_project(&mut client, folder.path()).await;
    let catalog = ask(
        &mut client,
        Request::Models {
            agent: "agy".into(),
            model: Some("carbon".into()),
            project_id: Some(project.clone()),
            provider_selection: None,
        },
    )
    .await;
    let Response::Models {
        models,
        model_labels,
        default_model,
        effort_levels,
        ..
    } = catalog
    else {
        panic!("{catalog:?}")
    };
    assert_eq!(models, ["neon", "carbon"]);
    assert_eq!(model_labels["carbon"], "Carbon");
    assert_eq!(default_model.as_deref(), Some("neon"));
    assert_eq!(effort_levels, [Effort::Medium, Effort::Max]);
    let commands = ask(
        &mut client,
        Request::AgentCommands {
            agent: "agy".into(),
            project_id: project.clone(),
            provider_selection: None,
            provider: None,
        },
    )
    .await;
    let Response::AgentCommands { commands } = commands else {
        panic!("{commands:?}")
    };
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, "goal");
    assert_eq!(commands[0].argument_hint, "objective");
    let modes = ask(
        &mut client,
        Request::ProjectAgentPermissions {
            project_id: project.clone(),
            environment: Default::default(),
            agent: "agy".into(),
        },
    )
    .await;
    let Response::AgentPermissions { modes } = modes else {
        panic!("{modes:?}")
    };
    assert!(modes.iter().any(|mode| mode.id == "auto" && mode.elevated));
    assert!(modes.iter().any(|mode| mode.id == "plan" && !mode.elevated));
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    let id = create(&mut client, &project).await;
    assert!(matches!(
        send(&mut client, &id, "first", "first").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Completed).await;
    let Response::Events { session, .. } = ask(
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
    let native = session.native_id.unwrap();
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
    let sent = ask(
        &mut client,
        Request::Send {
            session_id: id.clone(),
            request_id: "second".into(),
            text: "/goal second".into(),
            model: Some("carbon".into()),
            effort: Some(Effort::Max),
            permission_mode: Some("plan".into()),
            provider: None,
        },
    )
    .await;
    assert!(matches!(sent, Response::Accepted { .. }), "{sent:?}");
    let events = wait(&mut client, &id, Status::Completed).await;
    let text: String = events
        .iter()
        .filter_map(|e| {
            if let EventKind::Text { text } = &e.event {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(text, "reply firstreply /goal second");
    let records = std::fs::read_to_string(folder.path().join(native)).unwrap();
    assert_eq!(
        records
            .lines()
            .map(|line| serde_json::from_str::<Vec<String>>(line).unwrap())
            .collect::<Vec<_>>(),
        [
            ["first", "neon", "high", "default"],
            ["/goal second", "carbon", "max", "plan"]
        ]
    );
}

#[tokio::test]
async fn agy_approval_cancel_exit_and_no_replay() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let project = terminal_project(&mut client, folder.path()).await;
    let id = create(&mut client, &project).await;
    let other_session = create(&mut client, &project).await;
    for (request, allow) in [("deny", false), ("allow", true)] {
        assert!(matches!(
            send(&mut client, &id, request, "permission").await,
            Response::Accepted { .. }
        ));
        let pending = wait(&mut client, &id, Status::Waiting).await;
        let token = permission(&pending);
        let tool_id = pending
            .iter()
            .find_map(|event| match &event.event {
                EventKind::Approval {
                    request_id,
                    tool_use_id,
                    ..
                } if *request_id == token => tool_use_id.as_deref(),
                _ => None,
            })
            .unwrap();
        let foreign = Request::Approve {
            session_id: other_session.clone(),
            request_id: token.clone(),
            allow: true,
        };
        assert!(matches!(
            ask(&mut client, foreign).await,
            Response::Error { .. }
        ));
        let decision = || Request::Approve {
            session_id: id.clone(),
            request_id: token.clone(),
            allow,
        };
        assert!(matches!(ask(&mut client, decision()).await, Response::Ok));
        let events = wait(&mut client, &id, Status::Completed).await;
        let selected = if allow {
            "allow_once-id"
        } else {
            "reject_once-id"
        };
        assert!(events.iter().any(|event| matches!(&event.event,
            EventKind::ToolResult { id, content, is_error } if id == tool_id && *is_error != allow && content == selected
        )));
        assert!(matches!(
            ask(&mut client, decision()).await,
            Response::Error { .. }
        ));
    }
    assert!(matches!(
        send(&mut client, &id, "stop", "cancel").await,
        Response::Accepted { .. }
    ));
    let token = permission(&wait(&mut client, &id, Status::Waiting).await);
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
                request_id: token,
                allow: true
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(matches!(
        send(&mut client, &id, "crash", "exit").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Failed).await;
    let Response::Events { session, .. } = ask(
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
    let log = std::fs::read_to_string(folder.path().join(session.native_id.unwrap())).unwrap();
    assert_eq!(log.lines().count(), 4);
}

#[tokio::test]
async fn agy_withdraws_only_the_finished_tool_and_rejects_same_turn_replays() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let dir = tempfile::tempdir().unwrap();
    let project = terminal_project(&mut client, dir.path()).await;
    let id = create(&mut client, &project).await;
    assert!(matches!(
        send(&mut client, &id, "two", "overlap").await,
        Response::Accepted { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !dir.path().join("cancelled-late").exists() {
        assert!(
            Instant::now() < deadline,
            "fixture did not receive both cancellations"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let events = wait(&mut client, &id, Status::Waiting).await;
    let mut cards = std::collections::BTreeMap::new();
    for event in &events {
        if let EventKind::Approval {
            request_id,
            tool_use_id: Some(t),
            tool,
            input,
        } = &event.event
        {
            match t.as_str() {
                "a" => {
                    assert_eq!(tool, "Read");
                    assert_eq!(input["path"], "a");
                }
                "b" => {
                    assert_eq!(tool, "Bash");
                    assert_eq!(input["command"], "list-fixtures");
                    assert_eq!(input["locations"][0]["path"], "fixture.txt");
                }
                _ => panic!("unexpected approval"),
            }
            assert!(cards.insert(t.as_str(), request_id.clone()).is_none());
        }
    }
    assert_eq!(cards.len(), 2);
    assert!(events.iter().any(|e| matches!(&e.event,EventKind::ApprovalResolved{request_id,expired:Some(true),..} if request_id==&cards["a"])));
    let decide = |token: &str, allow| Request::Approve {
        session_id: id.clone(),
        request_id: token.into(),
        allow,
    };
    assert!(matches!(
        ask(&mut client, decide(&cards["a"], true)).await,
        Response::Error { .. }
    ));
    assert!(matches!(
        ask(&mut client, decide(&cards["b"], true)).await,
        Response::Ok
    ));
    wait(&mut client, &id, Status::Completed).await;
    assert!(matches!(
        send(&mut client, &id, "deny", "deny-replay").await,
        Response::Accepted { .. }
    ));
    let token = permission(&wait(&mut client, &id, Status::Waiting).await);
    assert!(matches!(
        ask(&mut client, decide(&token, false)).await,
        Response::Ok
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, EventKind::Approval { .. }))
            .count(),
        3
    );
    assert!(matches!(
        send(&mut client, &id, "end", "end-with-pending").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    let tokens: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.event {
            EventKind::Approval {
                request_id,
                tool_use_id: Some(tool),
                ..
            } if tool.starts_with("pending-") => Some(request_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tokens.len(), 2);
    for token in tokens {
        assert!(matches!(
            ask(&mut client, decide(&token, true)).await,
            Response::Error { .. }
        ));
    }
    assert!(matches!(
        send(&mut client, &id, "after-end", "check-native-replies").await,
        Response::Accepted { .. }
    ));
    let events = wait(&mut client, &id, Status::Completed).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event,EventKind::Text{text} if text=="native replies verified"))
    );
}

#[tokio::test]
async fn agy_cancel_races_preserve_error_completion_and_confirm_process_reaping() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let dir = tempfile::tempdir().unwrap();
    let project = terminal_project(&mut client, dir.path()).await;
    for (prompt, status) in [
        ("cancel-error", Status::Failed),
        ("cancel-late", Status::Completed),
        ("cancel-silent", Status::Stopped),
    ] {
        let id = create(&mut client, &project).await;
        assert!(matches!(
            send(&mut client, &id, prompt, prompt).await,
            Response::Accepted { .. }
        ));
        wait(&mut client, &id, Status::Waiting).await;
        let response = ask(
            &mut client,
            Request::Cancel {
                session_id: id.clone(),
            },
        )
        .await;
        let events = wait(&mut client, &id, status).await;
        match prompt {
            "cancel-error" => {
                assert!(
                    matches!(&response,Response::Error{message,..} if message.contains("-32603") && !message.contains("private_fixture_value")),
                    "{response:?}"
                );
                assert!(events.iter().any(|e| matches!(&e.event,EventKind::State{status:Status::Failed,message:Some(m)} if m.contains("-32603") && !m.contains("private_fixture_value"))));
            }
            "cancel-late" => assert!(
                matches!(&response,Response::Error{message,..} if message.contains("已完成")),
                "{response:?}"
            ),
            _ => {
                assert!(matches!(response, Response::Ok), "{response:?}");
                let pid = std::fs::read_to_string(dir.path().join("silent-pid"))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert_gone(pid).await;
            }
        }
    }
}

#[tokio::test]
async fn agy_catalog_rejects_unconfirmed_model_and_isolates_mode_cache() {
    use continue_protocol::{AgentEnvironment, TurnProvider};
    let host = Host::start().await;
    let mut client = host.client().await;
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let a = terminal_project(&mut client, first.path()).await;
    let b = terminal_project(&mut client, second.path()).await;
    for marker in ["ignore-model", "missing-model-confirmation"] {
        let marker = first.path().join(marker);
        std::fs::write(&marker, []).unwrap();
        let response = ask(
            &mut client,
            Request::Models {
                agent: "agy".into(),
                model: Some("carbon".into()),
                project_id: Some(a.clone()),
                provider_selection: None,
            },
        )
        .await;
        assert!(matches!(response,Response::Error{message,..} if message.contains("未确认")));
        std::fs::remove_file(marker).unwrap();
    }
    std::fs::write(first.path().join("project-mode"), []).unwrap();
    let custom = AgentEnvironment(std::collections::BTreeMap::from([
        ("AGY_PROFILE".into(), "custom".into()),
        ("TEST_API_KEY".into(), "secret_fixture_value".into()),
    ]));
    for dir in [&first, &second] {
        std::fs::write(dir.path().join("log-probes"), []).unwrap();
    }
    for (project, env, has_project, has_profile) in [
        (&a, AgentEnvironment::default(), true, false),
        (&b, custom.clone(), false, true),
        (&a, custom.clone(), true, true),
        (&a, AgentEnvironment::default(), true, false),
    ] {
        let response = ask(
            &mut client,
            Request::ProjectAgentPermissions {
                agent: "agy".into(),
                project_id: project.clone(),
                environment: env,
            },
        )
        .await;
        let Response::AgentPermissions { modes } = response else {
            panic!("{response:?}")
        };
        assert_eq!(modes.iter().any(|m| m.id == "project-mode"), has_project);
        assert_eq!(modes.iter().any(|m| m.id == "profile-mode"), has_profile);
        assert!(
            !serde_json::to_string(&modes)
                .unwrap()
                .contains("secret_fixture_value")
        );
    }
    assert_eq!(
        std::fs::read_to_string(first.path().join("probes"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(second.path().join("probes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let id = create(&mut client, &a).await;
    let request = |rid: &str, mode: &str, environment: AgentEnvironment| Request::Send {
        session_id: id.clone(),
        request_id: rid.into(),
        text: rid.into(),
        model: None,
        effort: None,
        permission_mode: Some(mode.into()),
        provider: Some(TurnProvider::Configured {
            provider: None,
            environment,
        }),
    };
    assert!(matches!(
        ask(
            &mut client,
            request("invalid", "profile-mode", Default::default())
        )
        .await,
        Response::Error { .. }
    ));
    for (k, m, env) in [
        ("one", "profile-mode", custom),
        ("two", "project-mode", Default::default()),
    ] {
        let sent = ask(&mut client, request(k, m, env)).await;
        assert!(matches!(sent, Response::Accepted { .. }), "{sent:?}");
        wait(&mut client, &id, Status::Completed).await;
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
    std::fs::remove_file(first.path().join("project-mode")).unwrap();
    // Admission can see the cached mode while a newly attached native session no longer offers it.
    let sent = ask(
        &mut client,
        request("removed-mode", "project-mode", Default::default()),
    )
    .await;
    assert!(matches!(sent, Response::Accepted { .. }), "{sent:?}");
    let events = wait(&mut client, &id, Status::Failed).await;
    assert!(events.iter().any(|e| matches!(&e.event, EventKind::State {status:Status::Failed, message:Some(text)} if text.contains("不支持所选权限模式"))));
    let Response::Session { session } = ask(&mut client, Request::Session { session_id: id }).await
    else {
        panic!("session")
    };
    let prompts = std::fs::read_to_string(first.path().join(session.native_id.unwrap())).unwrap();
    assert_eq!(prompts.lines().count(), 2);
}

#[tokio::test]
async fn agy_catalogs_redact_display_fields_and_filter_sensitive_choices() {
    use continue_protocol::{AgentEnvironment, TurnProvider};
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    let project = terminal_project(&mut client, folder.path()).await;
    std::fs::write(folder.path().join("catalog-marker"), []).unwrap();
    let marker = "synthetic_catalog_marker";
    let environment = AgentEnvironment(std::collections::BTreeMap::from([(
        "TEST_API_KEY".into(),
        marker.into(),
    )]));
    let models = |model| Request::ModelsForProvider {
        agent: "agy".into(),
        model,
        project_id: Some(project.clone()),
        provider: None,
        environment: environment.clone(),
    };
    let list = ask(&mut client, models(None)).await;
    let selected = ask(&mut client, models(Some("carbon".into()))).await;
    let commands = ask(
        &mut client,
        Request::AgentCommands {
            agent: "agy".into(),
            project_id: project.clone(),
            provider_selection: None,
            provider: Some(TurnProvider::Configured {
                provider: None,
                environment: environment.clone(),
            }),
        },
    )
    .await;
    let modes = ask(
        &mut client,
        Request::ProjectAgentPermissions {
            agent: "agy".into(),
            project_id: project,
            environment,
        },
    )
    .await;
    for response in [&list, &selected, &commands, &modes] {
        assert!(
            !serde_json::to_string(response).unwrap().contains(marker),
            "catalog contained synthetic marker"
        );
    }
    let Response::Models {
        models,
        model_labels,
        default_model,
        effort_levels,
        ..
    } = list
    else {
        panic!("model catalog")
    };
    assert_eq!(models, ["neon", "carbon"]);
    assert_eq!(model_labels.len(), 2);
    assert!(model_labels["neon"].starts_with("Label "));
    assert!(default_model.is_none() && effort_levels.is_empty());
    assert!(
        matches!(selected,Response::Models{effort_levels,..} if effort_levels.contains(&Effort::Max))
    );
    assert!(
        matches!(commands,Response::AgentCommands{commands} if commands.len()==1 && commands[0].name=="goal" && commands[0].description.starts_with("Description ") && commands[0].argument_hint.starts_with("Hint "))
    );
    assert!(
        matches!(modes,Response::AgentPermissions{modes} if modes.len()==3 && modes.iter().any(|m|m.id=="plan"))
    );
}

#[tokio::test]
async fn missing_agy_is_reported_without_disabling_other_agents() {
    let host = Host::start_with_environment(&[(
        "CONTINUE_AGY",
        std::ffi::OsStr::new("/no-such-fixture/agy"),
    )])
    .await;
    let mut client = host.client().await;
    let Response::Hello { agents, .. } = ask(
        &mut client,
        Request::Hello {
            version: VERSION,
            timeout_profile: None,
        },
    )
    .await
    else {
        panic!("hello")
    };
    assert!(
        agents
            .iter()
            .any(|a| a.id == "agy" && !a.available && a.detail.contains("CONTINUE_AGY"))
    );
    assert!(agents.iter().any(|a| a.id == "opencode" && a.available));
}

#[tokio::test]
async fn agy_reports_native_authentication_errors_without_private_data() {
    let host = Host::start().await;
    let mut client = host.client().await;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("login-required"), []).unwrap();
    let project = terminal_project(&mut client, folder.path()).await;
    let response = ask(
        &mut client,
        Request::Models {
            agent: "agy".into(),
            model: None,
            project_id: Some(project),
            provider_selection: None,
        },
    )
    .await;
    assert!(
        matches!(response,Response::Error{message,..} if message.contains("agy acp --login") && !message.contains("private_fixture_value"))
    );
}
