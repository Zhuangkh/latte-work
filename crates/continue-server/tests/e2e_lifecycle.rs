//! Server lifecycle, graceful drain, upgrades, and bridge teardown E2E tests.
mod common;
use common::*;

#[tokio::test]
async fn upgrade_refuses_tasks_and_terminals_then_drains_existing_clients() {
    use serde_json::json;
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let dir = host.directory.path();
    let status = lifecycle(dir, json!({"method":"server_status"})).await;
    assert_eq!(status["build_id"].as_str().unwrap().len(), 64);
    let prepare = json!({"method":"prepare_upgrade", "server_id":status["server_id"]});
    let stale = lifecycle(dir, json!({"method":"prepare_upgrade","server_id":"stale"})).await;
    assert_eq!(stale["kind"], "error");
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    send(&mut client, &id, "upgrade-approval", "approve").await;
    wait(&mut client, &id, Status::Waiting).await;
    assert_eq!(
        lifecycle(dir, prepare.clone()).await["code"],
        "upgrade_blocked"
    );
    assert_eq!(
        lifecycle(dir, json!({"method":"server_status"})).await["draining"],
        false
    );
    assert!(host.process.try_wait().unwrap().is_none());
    ask(
        &mut client,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    wait(&mut client, &id, Status::Stopped).await;
    let project_id = terminal_project(&mut client, project.path()).await;
    let terminal_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id,
                terminal_id: terminal_id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            }
        )
        .await,
        Response::Terminal { .. }
    ));
    assert_eq!(
        lifecycle(dir, prepare.clone()).await["code"],
        "upgrade_blocked"
    );
    // Refused upgrades must leave the real shell usable.
    terminal_write(&mut client, &terminal_id, b"printf 'upgrade:%s\\n' alive\n").await;
    terminal_until(&mut client, &terminal_id, &mut 0.0, "upgrade:alive").await;
    ask(&mut client, Request::CloseTerminal { terminal_id }).await;
    assert_eq!(lifecycle(dir, prepare).await["kind"], "upgrade_ready");
    assert!(
        matches!(send(&mut client, &id, "must-not-start", "hello").await, Response::Error { code, .. } if code == "server_upgrading")
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while host.process.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn upgrade_prepare_dropped_client_socket_still_exits_daemon_instead_of_wedging_in_draining() {
    let mut host = Host::start().await;
    let dir = host.directory.path();
    let status = lifecycle(dir, serde_json::json!({"method": "server_status"})).await;
    assert_eq!(status["draining"], false);
    {
        use tokio::io::AsyncWriteExt;
        let mut stream = tokio::net::UnixStream::connect(dir.join("control.sock"))
            .await
            .unwrap();
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "method": "prepare_upgrade",
            "server_id": status["server_id"],
        }))
        .unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).await.unwrap();
        stream.shutdown().await.unwrap();
        drop(stream);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(exit) = host.process.try_wait().unwrap() {
            assert!(exit.success(), "expected clean upgrade exit, got {exit:?}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon wedged in draining after prepare_upgrade socket dropped"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn upgrade_local_coordinator_replaces_idle_build_once_for_concurrent_clients() {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let directory = tempfile::Builder::new()
        .prefix("ct-upgrade-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = directory.path().to_path_buf();
    // A deterministic old-daemon fixture holds the same real singleton lock.
    let guard = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("server.lock"))
        .unwrap();
    guard.try_lock().unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    let old_dir = dir.clone();
    let old = tokio::spawn(async move {
        for expected in ["server_status", "prepare_upgrade"] {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], expected);
            let response = if expected == "server_status" {
                json!({"kind":"server_status","server_id":"old-instance","build_id":"old-build","draining":false})
            } else {
                assert_eq!(request["server_id"], "old-instance");
                json!({"kind":"upgrade_ready"})
            };
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
        drop(listener);
        std::fs::remove_file(old_dir.join("control.sock")).unwrap();
        drop(guard);
    });
    let bridge = fixture_bridge::prepare(
        &dir,
        &[],
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
    );
    // Prepare once before concurrent clients, keeping every CLI deterministic on upgrade.
    async fn connect(binary: &Path, dir: &Path) -> (tokio::process::Child, serde_json::Value) {
        let mut child = tokio::process::Command::new(binary)
            .args(["connect-local", "--state-dir"])
            .arg(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{{\"method\":\"hello\",\"version\":{VERSION}}}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(
            Duration::from_secs(22),
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        (child, serde_json::from_str(&line).unwrap())
    }
    let ((a, hello_a), (b, hello_b)) = tokio::join!(connect(&bridge, &dir), connect(&bridge, &dir));
    old.await.unwrap();
    let status = lifecycle(&dir, json!({"method":"server_status"})).await;
    // Stop the disposable daemon before assertions, including on a failed comparison.
    let stop = lifecycle(
        &dir,
        json!({"method":"prepare_upgrade","server_id":status["server_id"]}),
    )
    .await;
    drop((a, b));
    assert_eq!(stop["kind"], "upgrade_ready");
    let deadline = Instant::now() + Duration::from_secs(5);
    while dir.join("control.sock").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(hello_a["kind"], "hello", "{hello_a}");
    assert_eq!(hello_a["server_id"], hello_b["server_id"]);
    assert_eq!(hello_a["version"], 1);
    let agents = hello_a["agents"].as_array().unwrap();
    let mut ids: Vec<_> = agents
        .iter()
        .map(|agent| agent["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        ["agy", "claude", "codex", "cursor", "opencode", "traex"]
    );
    assert!(agents.iter().all(|agent| agent["available"] == true));
    assert_ne!(status["build_id"], "old-build");
}

#[tokio::test]
async fn upgrade_legacy_daemon_returns_actionable_error_without_stopping_it() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let directory = tempfile::Builder::new()
        .prefix("ct-legacy-")
        .tempdir_in("/tmp")
        .unwrap();
    let listener = tokio::net::UnixListener::bind(directory.path().join("control.sock")).unwrap();
    let old = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).await.unwrap();
        assert!(line.contains("server_status"));
        writer
            .write_all(
                b"{\"kind\":\"error\",\"code\":\"invalid_request\",\"message\":\"old server\"}\n",
            )
            .await
            .unwrap();
        listener
    });
    let result = Client::local(
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
        Some(directory.path()),
    )
    .await;
    let error = match result {
        Ok(_) => panic!("must reject legacy daemon"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("旧版本机后台"), "{error}");
    assert!(error.contains("仅重启桌面应用不会停止后台"));
    let listener = old.await.unwrap();
    assert!(directory.path().join("control.sock").exists());
    assert!(
        tokio::net::UnixStream::connect(directory.path().join("control.sock"))
            .await
            .is_ok()
    );
    drop(listener);
}

#[tokio::test]
async fn upgrade_busy_daemon_defers_replacement_and_still_requires_compatible_hello() {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for compatible in [true, false] {
        let directory = tempfile::Builder::new()
            .prefix("ct-defer-")
            .tempdir_in("/tmp")
            .unwrap();
        let listener =
            tokio::net::UnixListener::bind(directory.path().join("control.sock")).unwrap();
        let old = tokio::spawn(async move {
            let status = json!({
                "kind":"server_status", "server_id":"busy-instance",
                "build_id":"old-build", "draining":false,
            });
            for requests in [
                vec!["server_status"],
                vec!["prepare_upgrade"],
                vec!["server_status", "hello"],
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                for method in requests {
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(request["method"], method);
                    let response = match method {
                        "server_status" => status.clone(),
                        "prepare_upgrade" => {
                            assert_eq!(request["server_id"], "busy-instance");
                            json!({"kind":"error","code":"upgrade_blocked","message":"conversation busy"})
                        }
                        "hello" if compatible => json!({
                            "kind":"hello","version":VERSION,"server_id":"busy-instance","agents":[],
                        }),
                        _ => {
                            json!({"kind":"error","code":"version_mismatch","message":"fixture protocol mismatch"})
                        }
                    };
                    reader
                        .get_mut()
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        let result = Client::local(
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
            Some(directory.path()),
        )
        .await;
        if compatible {
            assert_eq!(result.unwrap().server_id(), "busy-instance");
        } else {
            let Err(error) = result else {
                panic!("an incompatible daemon must not serve application requests");
            };
            assert!(error.to_string().contains("fixture protocol mismatch"));
        }
        old.await.unwrap();
    }
}

#[tokio::test]
async fn quit_and_reconnect_keep_live_conversations_isolated_from_slow_or_unknown_closes() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let mut app = host.client().await;
    let server_id = app.server_id().to_owned();
    let good = tempfile::tempdir().unwrap();
    let uncertain = tempfile::tempdir().unwrap();
    let good_id = session(&mut app, good.path()).await;
    let uncertain_id = session(&mut app, uncertain.path()).await;
    let resources = vec![
        Resource::AgentSession(uncertain_id.clone()),
        Resource::AgentSession(good_id.clone()),
    ];
    app.claim_resources("first-app".into(), resources.clone())
        .await
        .unwrap();
    let mut processes = Vec::new();
    for (id, root, input) in [
        (&good_id, good.path(), "background-detached"),
        (&uncertain_id, uncertain.path(), "background-stop-uncertain"),
    ] {
        send(&mut app, id, input, input).await;
        let events = wait(&mut app, id, Status::Completed).await;
        let pid = events
            .iter()
            .find_map(|entry| match &entry.event {
                EventKind::Text { text } => text.strip_prefix("background:")?.parse::<i32>().ok(),
                _ => None,
            })
            .unwrap();
        processes.push((agent_pid(root), pid));
    }
    drop(app);

    // Reopening from a new client takes over the existing actor with no prompt.
    let mut reopened = host.client().await;
    assert_eq!(reopened.server_id(), server_id);
    assert!(
        matches!(ask(&mut reopened, Request::Projects).await, Response::Projects { projects } if projects.len() == 2)
    );
    reopened
        .claim_resources("reopened-app".into(), resources.clone())
        .await
        .unwrap();
    for (id, root, (pid, background)) in [
        (&good_id, good.path(), processes[0]),
        (&uncertain_id, uncertain.path(), processes[1]),
    ] {
        assert!(matches!(
            ask(
                &mut reopened,
                Request::OpenAgentSession {
                    session_id: id.clone(),
                    provider: None,
                }
            )
            .await,
            Response::Ok
        ));
        assert_eq!(agent_pid(root), pid);
        assert!(kill(Pid::from_raw(background), None).is_ok());
        assert!(matches!(ask(&mut reopened, Request::Poll {
            session_id: id.clone(), after: 0.0,
        }).await, Response::Events { session, events, .. }
            if session.agent_session_busy == Some(true)
                && events.iter().filter(|e| matches!(e.event, EventKind::User { .. })).count() == 1));
    }

    let mut cleanup = Client::local_cleanup(
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
        Some(host.directory.path()),
    )
    .await
    .unwrap();
    let close = tokio::spawn(async move {
        cleanup
            .close_owned_resources(server_id, "reopened-app".into(), resources)
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    while !good.path().join("fixture-stop-started").exists() {
        assert!(
            Instant::now() < deadline,
            "quit skipped the other conversation"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut another = tokio::time::timeout(Duration::from_millis(600), async {
        let mut client = Client::local_cleanup(
            Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
            Some(host.directory.path()),
        )
        .await
        .unwrap();
        assert!(matches!(
            ask(&mut client, Request::Projects).await,
            Response::Projects { .. }
        ));
        client
    })
    .await
    .expect("one closing conversation blocked access to the daemon");
    assert!(!close.is_finished());
    std::fs::write(good.path().join("fixture-stop-release"), "").unwrap();
    assert!(
        close
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("待确认")
    );
    for &(agent, child) in &processes {
        assert_gone(agent).await;
        assert_gone(child).await;
    }
    assert!(
        matches!(ask(&mut another, Request::Session { session_id: uncertain_id }).await,
        Response::Session { session } if session.agent_close_pending.is_some())
    );
    assert!(matches!(
        ask(
            &mut another,
            Request::OpenAgentSession {
                session_id: good_id,
                provider: None,
            }
        )
        .await,
        Response::Ok
    ));
    assert_ne!(agent_pid(good.path()), processes[0].0);
}

#[tokio::test]
async fn busy_server_with_one_pending_close_releases_other_owned_processes() {
    use continue_protocol::lifecycle::Resource;
    let current = Path::new(env!("CARGO_BIN_EXE_latte-continue-server"));
    let baseline = std::env::var_os("CONTINUE_TEST_LEGACY_SERVER")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let binary = baseline.as_deref().unwrap_or(current);
    let directory = tempfile::Builder::new()
        .prefix("ct-")
        .tempdir_in("/tmp")
        .unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude.py");
    let legacy_env = if baseline.is_some() {
        vec![
            ("LATTE_WORK_AGENT_ENV", std::ffi::OsStr::new("inherit")),
            ("LATTE_WORK_CLAUDE", fixture.as_os_str()),
        ]
    } else {
        vec![]
    };
    let process = Host::spawn_binary(binary, directory.path(), &legacy_env, &[]);
    let host = Host { directory, process };
    host.wait_ready().await;
    let mut app = Client::local_cleanup(current, Some(host.directory.path()))
        .await
        .unwrap();
    let server = app.server_id().to_owned();
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut app, project.path()).await;
    let pending_root = tempfile::tempdir().unwrap();
    let pending = session(&mut app, pending_root.path()).await;
    let running_project = tempfile::tempdir().unwrap();
    let running = session(&mut app, running_project.path()).await;
    let terminal = uuid::Uuid::new_v4().to_string();
    let reclaimed = uuid::Uuid::new_v4().to_string();
    let resources = vec![
        Resource::AgentSession(pending.clone()),
        Resource::AgentSession(running.clone()),
        Resource::Terminal(terminal.clone()),
        Resource::Terminal(reclaimed.clone()),
    ];
    app.claim_resources("old-app".into(), resources.clone())
        .await
        .unwrap();
    for id in [&terminal, &reclaimed] {
        assert!(matches!(
            ask(
                &mut app,
                Request::CreateTerminal {
                    project_id: project_id.clone(),
                    terminal_id: id.clone(),
                    cols: 80,
                    rows: 24,
                    session_id: None,
                    repo_path: None,
                    cwd: None,
                }
            )
            .await,
            Response::Terminal { .. }
        ));
    }
    // Model the durable close left after A lost its actor.
    rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap().execute(
        "INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,'close unknown','verify-a')",
        [&pending]).unwrap();
    send(&mut app, &running, "run-b", "background").await;
    let events = wait(&mut app, &running, Status::Completed).await;
    let child: i32 = events
        .iter()
        .find_map(|e| match &e.event {
            EventKind::Text { text } => text.strip_prefix("background:")?.parse().ok(),
            _ => None,
        })
        .unwrap();
    let agent = agent_pid(running_project.path());
    drop(app);
    let mut reopened = host.client().await;
    assert_eq!(reopened.server_id(), server);
    // Reattach on the new bridge. A different App subsequently claims one terminal.
    reopened
        .claim_resources("reopened-app".into(), resources.clone())
        .await
        .unwrap();
    let mut other = host.client().await;
    other
        .claim_resources(
            "other-app".into(),
            vec![Resource::Terminal(reclaimed.clone())],
        )
        .await
        .unwrap();
    if baseline.is_some() {
        // Positive control: on the actual legacy build the blocked first item
        // leaves the later native process and its child running.
        assert!(
            reopened
                .close_owned_resources(server.clone(), "reopened-app".into(), resources.clone())
                .await
                .is_err()
        );
        assert!(process_is_running(Pid::from_raw(agent)));
        assert!(process_is_running(Pid::from_raw(child)));
    }
    let mut remaining = resources.clone();
    let mut blocked = Vec::new();
    let mut closes = reopened.close_owned_inventory(&server, "reopened-app", &resources);
    while let Some(receipt) = closes.next_receipt().await.unwrap() {
        match receipt {
            continue_client::CloseReceipt::Closed(closed) => {
                remaining.retain(|r| !closed.contains(r))
            }
            continue_client::CloseReceipt::Blocked(resource, reason) => {
                blocked.push((resource.clone(), reason))
            }
        }
    }
    assert_eq!(remaining, [Resource::AgentSession(pending.clone())]);
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].0, remaining[0]);
    assert!(
        matches!(ask(&mut reopened, Request::Session { session_id: pending }).await,
        Response::Session { session } if session.agent_close_pending.as_deref() == Some("verify-a"))
    );
    assert_gone(agent).await;
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_is_running(Pid::from_raw(child)) {
        assert!(
            Instant::now() < deadline,
            "B's background child survived its close"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        matches!(ask(&mut other, Request::Terminals { project_id }).await,
        Response::Terminals { terminals } if terminals.len() == 1 && terminals[0].id == reclaimed && !terminals[0].exited)
    );
}

#[tokio::test]
async fn quit_drains_late_task_starts_and_preserves_unconfirmed_shutdown() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let mut client = host.client().await;
    let server = client.server_id().to_owned();
    for confirmed in [true, false] {
        let project = tempfile::tempdir().unwrap();
        let id = session(&mut client, project.path()).await;
        let resources = vec![Resource::AgentSession(id.clone())];
        client
            .claim_resources("app".into(), resources.clone())
            .await
            .unwrap();
        let input = if confirmed {
            "background-detached-late"
        } else {
            "background-detached-late-unconfirmed"
        };
        send(&mut client, &id, input, input).await;
        let deadline = Instant::now() + Duration::from_secs(4);
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(project.path().join("late-background-pid"))
                && let Ok(pid) = text.parse::<i32>()
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "detached task did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let claude = agent_pid(project.path());
        assert!(kill(Pid::from_raw(pid), None).is_ok());
        let mut cleanup = host.client().await;
        let closed = cleanup
            .close_owned_resources(server.clone(), "app".into(), resources)
            .await;
        assert_gone(claude).await;
        assert_gone(pid).await;
        assert_eq!(closed.is_ok(), confirmed);
        assert!(
            matches!(ask(&mut cleanup, Request::Session { session_id: id }).await,
            Response::Session { session } if session.agent_session_open == Some(false)
                && session.agent_close_pending.is_none() == confirmed)
        );
    }
}

#[tokio::test]
async fn rejected_send_at_64_session_cap_preserves_unconfirmed_close_record() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let Response::Project { project: proj } = ask(
        &mut client,
        Request::AddProject {
            path: project.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project");
    };

    // Retain 64 live session actors on the host.
    let mut retained_ids = Vec::with_capacity(64);
    for _ in 0..64 {
        let Response::Session { session: s } = ask(
            &mut client,
            Request::CreateSession {
                project_id: proj.id.clone(),
                agent: "claude".into(),
                provider_selection: None,
                provider_name: None,
            },
        )
        .await
        else {
            panic!("create session");
        };
        assert!(matches!(
            ask(
                &mut client,
                Request::OpenAgentSession {
                    session_id: s.id.clone(),
                    provider: None,
                }
            )
            .await,
            Response::Ok
        ));
        retained_ids.push(s.id);
    }

    // Create 65th session with a durable unconfirmed close token and no live actor.
    let Response::Session { session: target } = ask(
        &mut client,
        Request::CreateSession {
            project_id: proj.id,
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("target session");
    };
    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute(
        "INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,'close unconfirmed','preserved-close-64')",
        [&target.id],
    )
    .unwrap();

    for method_queued in [false, true] {
        let req = if method_queued {
            Request::SendQueued {
                session_id: target.id.clone(),
                request_id: "rejected-queued".into(),
                text: "hello".into(),
                model: None,
                provider: Some(continue_protocol::TurnProvider::Cli),
                effort: None,
                permission_mode: None,
            }
        } else {
            Request::Send {
                session_id: target.id.clone(),
                request_id: "rejected-send".into(),
                text: "hello".into(),
                model: None,
                provider: None,
                effort: None,
                permission_mode: None,
            }
        };
        assert!(
            matches!(ask(&mut client, req).await, Response::Error { message, .. } if message.contains("64")),
            "65th session send must fail at the 64-actor cap"
        );
    }

    let Response::Session { session: after } = ask(
        &mut client,
        Request::Session {
            session_id: target.id.clone(),
        },
    )
    .await
    else {
        panic!("session after rejected send");
    };
    assert_eq!(
        after.agent_close_pending.as_deref(),
        Some("preserved-close-64"),
        "rejected send must not erase or rotate unconfirmed_agent_closes"
    );
    let raw_close_id: Option<String> = db
        .query_row(
            "SELECT close_id FROM unconfirmed_agent_closes WHERE session_id=?1",
            [&target.id],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(raw_close_id.as_deref(), Some("preserved-close-64"));

    for id in retained_ids {
        let _ = ask(
            &mut client,
            Request::CloseAgentSession {
                session_id: id,
                only_if_idle: Some(false),
            },
        )
        .await;
    }
}

#[tokio::test]
async fn cancel_timeout_propagates_stopped_persistence_failure() {
    let host = Host::start_with_environment(&[(
        "LATTE_FIXTURE_INTERRUPT_DELAY",
        std::ffi::OsStr::new("15"),
    )])
    .await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;
    // Delay native interrupt past 10s so Cancel exercises the Stop-timeout path.
    send(&mut client, &id, "hang-stop-db-fail", "hang").await;
    wait(&mut client, &id, Status::Running).await;
    // Wait until the native fixture process has actually launched before cancelling so
    // this test deterministically exercises the 10s Stop-timeout persistence path.
    let launch_deadline = Instant::now() + Duration::from_secs(10);
    while !project.path().join("fixture-agent-pid").exists() {
        assert!(
            Instant::now() < launch_deadline,
            "fixture agent did not launch"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_stopped_persist
         BEFORE UPDATE OF data ON sessions
         WHEN instr(NEW.data, '\"status\":\"stopped\"') > 0
         BEGIN
             SELECT RAISE(ABORT, 'disk full on stopped');
         END;",
    )
    .unwrap();

    let cancel_res = ask(
        &mut client,
        Request::Cancel {
            session_id: id.clone(),
        },
    )
    .await;
    assert!(
        matches!(&cancel_res, Response::Error { message, .. } if message.contains("disk full on stopped")),
        "Cancel must return an error when Stopped state persistence fails, got: {cancel_res:?}"
    );
    db.execute_batch("DROP TRIGGER fail_stopped_persist;")
        .unwrap();
}

#[tokio::test]
async fn sibling_session_turn_overlapping_unconfirmed_exit_stays_undo_fenced_after_confirmation() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let Response::Project { project: proj } = ask(
        &mut client,
        Request::AddProject {
            path: project.path().to_string_lossy().into_owned(),
            name: None,
        },
    )
    .await
    else {
        panic!("project");
    };
    let Response::Session { session: session_a } = ask(
        &mut client,
        Request::CreateSession {
            project_id: proj.id.clone(),
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("session A");
    };
    let Response::Session { session: session_b } = ask(
        &mut client,
        Request::CreateSession {
            project_id: proj.id,
            agent: "claude".into(),
            provider_selection: None,
            provider_name: None,
        },
    )
    .await
    else {
        panic!("session B");
    };

    // Session B starts first and pauses waiting for tool approval.
    send(&mut client, &session_b.id, "b-overlap-turn", "approve").await;
    let b_events = wait(&mut client, &session_b.id, Status::Waiting).await;
    let approval_id = b_events
        .iter()
        .find_map(|e| match &e.event {
            EventKind::Approval { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .expect("approval request id");

    // Session A crashes leaving an unconfirmed detached background writer.
    send(
        &mut client,
        &session_a.id,
        "a-crash-turn",
        "background-detached-crash",
    )
    .await;
    wait(&mut client, &session_a.id, Status::Failed).await;
    let detached_pid = Pid::from_raw(
        std::fs::read_to_string(project.path().join("crashed-background-pid"))
            .unwrap()
            .parse()
            .unwrap(),
    );

    // Simulate external/detached file creation while A's background writes are unconfirmed.
    let parallel_note = project.path().join("parallel-note.txt");
    std::fs::write(&parallel_note, "from unconfirmed background window\n").unwrap();

    // Approve B so B finishes and freezes its turn snapshot while A is unconfirmed.
    assert!(matches!(
        ask(
            &mut client,
            Request::Approve {
                session_id: session_b.id.clone(),
                request_id: approval_id,
                allow: true,
            }
        )
        .await,
        Response::Ok
    ));
    wait(&mut client, &session_b.id, Status::Completed).await;

    let Response::LastTurnChanges {
        changes: Some(b_changes),
    } = ask(
        &mut client,
        Request::LastTurnChanges {
            session_id: session_b.id.clone(),
            offset: None,
            path: None,
        },
    )
    .await
    else {
        panic!("B turn changes");
    };
    assert!(
        b_changes.background_pending,
        "sibling session turn overlapping A's unconfirmed exit must persist background_pending=true"
    );

    // Reap A's detached child and confirm A closed.
    let _ = kill(detached_pid, Signal::SIGTERM);
    assert_gone(detached_pid.as_raw()).await;
    let Response::Session { session: a_state } = ask(
        &mut client,
        Request::Session {
            session_id: session_a.id.clone(),
        },
    )
    .await
    else {
        panic!("session A state");
    };
    let close_a = a_state.agent_close_pending.expect("A close_id");
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: session_a.id.clone(),
                close_id: close_a,
            }
        )
        .await,
        Response::Session { session } if session.agent_close_pending.is_none()
    ));

    // Even after A is confirmed, reverting B's overlapping turn must stay blocked and keep parallel-note.txt!
    assert!(matches!(
        ask(
            &mut client,
            Request::UndoTurnChanges {
                session_id: session_b.id.clone(),
                request_id: "b-overlap-turn".into(),
            }
        )
        .await,
        Response::Error { .. }
    ));
    assert!(
        parallel_note.exists(),
        "parallel-note.txt must never be deleted by reverting B's overlapping turn"
    );
}

#[tokio::test]
async fn consecutive_unconfirmed_exits_rotate_close_id_and_reject_stale_confirmation() {
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;

    send(&mut client, &id, "crash-1", "background-detached-crash").await;
    wait(&mut client, &id, Status::Failed).await;
    let pid_1 = Pid::from_raw(
        std::fs::read_to_string(project.path().join("crashed-background-pid"))
            .unwrap()
            .parse()
            .unwrap(),
    );
    let _ = kill(pid_1, Signal::SIGTERM);
    assert_gone(pid_1.as_raw()).await;

    let Response::Session { session: s1 } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("s1");
    };
    let close_1 = s1.agent_close_pending.expect("first close_id");

    // Second abnormal exit on the same session without confirming the first.
    send(&mut client, &id, "crash-2", "background-detached-crash").await;
    wait(&mut client, &id, Status::Failed).await;
    let pid_2 = Pid::from_raw(
        std::fs::read_to_string(project.path().join("crashed-background-pid"))
            .unwrap()
            .parse()
            .unwrap(),
    );
    let _ = kill(pid_2, Signal::SIGTERM);
    assert_gone(pid_2.as_raw()).await;

    let Response::Session { session: s2 } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("s2");
    };
    let close_2 = s2.agent_close_pending.expect("second close_id");
    assert_ne!(
        close_1, close_2,
        "second unconfirmed exit must rotate close_id"
    );

    // Confirming with the stale first close_id must fail and keep close_2 pending.
    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: id.clone(),
                close_id: close_1,
            }
        )
        .await,
        Response::Error { .. }
    ));
    let Response::Session {
        session: still_pending,
    } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("still_pending");
    };
    assert_eq!(
        still_pending.agent_close_pending.as_deref(),
        Some(close_2.as_str())
    );

    assert!(matches!(
        ask(
            &mut client,
            Request::ConfirmAgentClosed {
                session_id: id.clone(),
                close_id: close_2,
            }
        )
        .await,
        Response::Session { session } if session.agent_close_pending.is_none()
    ));
}

#[tokio::test]
async fn failed_close_promotion_rolls_back_admission_and_allows_clean_retry_across_send_and_queue()
{
    let host = Host::start().await;
    let project = tempfile::tempdir().unwrap();
    let mut client = host.client().await;
    let id = session(&mut client, project.path()).await;

    let db = rusqlite::Connection::open(host.directory.path().join("state.sqlite")).unwrap();
    db.execute(
        "INSERT INTO unconfirmed_agent_closes(session_id,reason,close_id) VALUES (?1,'close unconfirmed','atomic-close-token')",
        [&id],
    )
    .unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_bg_promotion
         BEFORE INSERT ON unconfirmed_background_writes
         BEGIN
             SELECT RAISE(ABORT, 'bg promotion failed');
         END;",
    )
    .unwrap();

    // Direct Send fails during close promotion -> request & Running status must NOT commit.
    let failed_send = send(&mut client, &id, "atomic-req-1", "hello").await;
    assert!(
        matches!(&failed_send, Response::Error { message, .. } if message.contains("bg promotion failed")),
        "expected atomic rollback error, got: {failed_send:?}"
    );
    let Response::Session {
        session: rolled_back,
    } = ask(
        &mut client,
        Request::Session {
            session_id: id.clone(),
        },
    )
    .await
    else {
        panic!("rolled_back");
    };
    assert!(!rolled_back.status.active());
    assert_eq!(
        rolled_back.agent_close_pending.as_deref(),
        Some("atomic-close-token")
    );

    // Remove fault and retry with the exact same request_id -> must launch Agent and complete!
    db.execute_batch("DROP TRIGGER fail_bg_promotion;").unwrap();
    let retry_send = send(&mut client, &id, "atomic-req-1", "hello").await;
    assert!(
        matches!(retry_send, Response::Accepted { duplicate: false }),
        "retrying after rolled-back admission must be accepted as fresh, got: {retry_send:?}"
    );
    wait(&mut client, &id, Status::Completed).await;

    // Also verify Subagents per-page `truncated` flag and active-first Page 1 for 513 items:
    // items 0..512 are Completed, item 512 is Running (with an older timestamp than Completed items).
    for n in 0..513 {
        let is_running = n == 512;
        let status = if is_running {
            continue_protocol::SubagentStatus::Running
        } else {
            continue_protocol::SubagentStatus::Completed
        };
        let ts = if is_running { 0.5 } else { (n + 1) as f64 };
        db.execute(
            "INSERT INTO subagents(session_id,id,native_id,tool_use_id,active,at,data) VALUES (?1,?2,?2,NULL,?3,?4,?5)",
            rusqlite::params![
                &id,
                format!("wire-sub-{n}"),
                i32::from(is_running),
                ts,
                serde_json::to_string(&continue_protocol::Subagent {
                    id: format!("wire-sub-{n}"),
                    native_id: format!("wire-sub-{n}"),
                    tool_use_id: None,
                    title: format!("Task {n}"),
                    agent_type: None,
                    status,
                    summary: None,
                    last_tool: None,
                    started_at: Some(0.5),
                    updated_at: ts,
                })
                .unwrap()
            ],
        )
        .unwrap();
    }
    let Response::Subagents {
        tasks: p1,
        truncated: t1,
        next_offset: next1,
        ..
    } = ask(
        &mut client,
        Request::Subagents {
            session_id: id.clone(),
            offset: None,
        },
    )
    .await
    else {
        panic!("subagents page 1");
    };
    assert_eq!(p1.len(), 512);
    assert_eq!(
        p1[0].id, "wire-sub-512",
        "Page 1 must surface the running 513th subagent first for legacy single-page clients"
    );
    assert_eq!(p1[0].status, continue_protocol::SubagentStatus::Running);
    assert!(
        t1,
        "first page of 513 must set truncated=true for legacy single-page clients"
    );
    assert!(next1.is_some());

    // Promote the single remaining Page-2 item (`wire-sub-0`) to active=1 between pages;
    // snapshot cursor must still return all 513 distinct subagents without duplicates.
    db.execute(
        "UPDATE subagents SET active=1, at=9999.0 WHERE session_id=?1 AND id='wire-sub-0'",
        rusqlite::params![&id],
    )
    .unwrap();

    let Response::Subagents {
        tasks: p2,
        truncated: t2,
        next_offset: next2,
        ..
    } = ask(
        &mut client,
        Request::Subagents {
            session_id: id,
            offset: next1,
        },
    )
    .await
    else {
        panic!("subagents page 2");
    };
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].id, "wire-sub-0");
    assert!(!t2, "final page must clear truncated=false");
    assert!(next2.is_none());
    let unique: std::collections::HashSet<_> =
        p1.iter().chain(p2.iter()).map(|t| t.id.as_str()).collect();
    assert_eq!(unique.len(), 513);
}

#[tokio::test]
async fn upgrade_racing_send_either_preserves_task_or_rejects_before_launch() {
    use serde_json::json;
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let status = lifecycle(host.directory.path(), json!({"method":"server_status"})).await;
    let (upgrade, sent) = tokio::join!(
        lifecycle(
            host.directory.path(),
            json!({"method":"prepare_upgrade", "server_id":status["server_id"]})
        ),
        send(&mut client, &id, "race-upgrade", "approve")
    );
    match sent {
        Response::Accepted { duplicate: false } => {
            assert_eq!(upgrade["code"], "upgrade_blocked");
            wait(&mut client, &id, Status::Waiting).await;
            ask(
                &mut client,
                Request::Cancel {
                    session_id: id.clone(),
                },
            )
            .await;
            wait(&mut client, &id, Status::Stopped).await;
        }
        Response::Error { code, .. } => {
            assert_eq!(code, "server_upgrading");
            assert_eq!(upgrade["kind"], "upgrade_ready");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn native_idle_shutdown_preserves_busy_terminal_then_exits_after_close() {
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let project_id = terminal_project(&mut client, project.path()).await;
    let id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        ask(
            &mut client,
            Request::CreateTerminal {
                project_id,
                terminal_id: id.clone(),
                cols: 80,
                rows: 24,
                session_id: None,
                repo_path: None,
                cwd: None,
            }
        )
        .await,
        Response::Terminal { .. }
    ));
    assert!(!client.shutdown_if_idle().await.unwrap());
    terminal_write(
        &mut client,
        &id,
        b"echo $$ > shell.pid; printf '\\nIDLE:%s\\n' alive\n",
    )
    .await;
    terminal_until(&mut client, &id, &mut 0.0, "IDLE:alive\r\n").await;
    let pid = Pid::from_raw(
        std::fs::read_to_string(project.path().join("shell.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    assert!(matches!(
        ask(&mut client, Request::CloseTerminal { terminal_id: id }).await,
        Response::Ok
    ));
    assert!(client.shutdown_if_idle().await.unwrap());
    let deadline = Instant::now() + Duration::from_secs(6);
    while host.process.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        kill(pid, None).is_err(),
        "terminal shell survived idle shutdown"
    );
}

#[tokio::test]
async fn disconnected_app_quit_preserves_remote_execution_and_reattaches_without_replay() {
    use continue_protocol::lifecycle::Resource;
    let host = Host::start().await;
    let mut client = host.client().await;
    let project = tempfile::tempdir().unwrap();
    let id = session(&mut client, project.path()).await;
    let resource = Resource::AgentSession(id.clone());
    let server_id = client.server_id().to_owned();
    client
        .claim_resources("old-app".into(), vec![resource.clone()])
        .await
        .unwrap();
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
    let pid = agent_pid(project.path());
    assert!(matches!(
        send(&mut client, &id, "remote-task", "hang").await,
        Response::Accepted { .. }
    ));
    wait(&mut client, &id, Status::Running).await;
    // EOF is only a lost transport. No synthetic quit/close or lease expiry.
    drop(client);
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    let mut restored = host.client().await;
    assert_eq!(restored.server_id(), server_id);
    for _ in 0..2 {
        assert_eq!(
            restored
                .adopt_resources(
                    server_id.clone(),
                    "old-app".into(),
                    "new-app".into(),
                    vec![resource.clone()]
                )
                .await
                .unwrap(),
            vec![resource.clone()]
        );
    }
    assert_eq!(
        agent_pid(project.path()),
        pid,
        "reattach must not respawn the Agent"
    );
    assert!(
        matches!(ask(&mut restored, Request::Poll { session_id: id.clone(), after: 0.0 }).await,
        Response::Events { session, events, .. } if session.status == Status::Running && session.agent_session_open == Some(true) && session.agent_session_busy == Some(true)
        && events.iter().filter(|e| matches!(&e.event, EventKind::User { .. })).count() == 1)
    );
    // A delayed close from the old App cannot kill the newly attached resource.
    restored
        .close_owned_resources(server_id.clone(), "old-app".into(), vec![resource.clone()])
        .await
        .unwrap();
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    assert!(
        restored
            .adopt_resources(
                server_id.clone(),
                "unrelated-owner".into(),
                "other-app".into(),
                vec![resource.clone()]
            )
            .await
            .unwrap()
            .is_empty()
    );
    restored
        .close_owned_resources(
            "old-daemon".into(),
            "new-app".into(),
            vec![resource.clone()],
        )
        .await
        .unwrap();
    assert!(kill(Pid::from_raw(pid), None).is_ok());
    restored
        .close_owned_resources(server_id, "new-app".into(), vec![resource])
        .await
        .unwrap();
    assert_gone(pid).await;
    wait(&mut restored, &id, Status::Stopped).await;
}

#[tokio::test]
async fn orphan_daemon_exits_when_control_socket_is_removed_while_idle() {
    let dir = tempfile::Builder::new()
        .prefix("ct-orphan-")
        .tempdir_in("/tmp")
        .unwrap();
    let env = [("CONTINUE_ORPHAN_CHECK_MS", std::ffi::OsStr::new("50"))];
    let bridge = fixture_bridge::prepare(
        dir.path(),
        &env,
        Path::new(env!("CARGO_BIN_EXE_latte-continue-server")),
    );
    let mut child = Host::spawn(dir.path(), &env);
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !dir.path().join("control.sock").exists() {
        assert!(Instant::now() < ready_deadline, "server readiness timeout");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let project = tempfile::tempdir().unwrap();
    let mut client = Client::local(&bridge, Some(dir.path())).await.unwrap();
    let sid = session(&mut client, project.path()).await;
    assert!(matches!(
        ask(
            &mut client,
            Request::OpenAgentSession {
                session_id: sid,
                provider: None,
            }
        )
        .await,
        Response::Ok
    ));
    let opened_pid = agent_pid(project.path());
    drop(client);

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "daemon must remain running while control.sock is intact"
    );

    std::fs::remove_file(dir.path().join("control.sock")).unwrap();
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("orphaned idle daemon did not exit after control.sock removal");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(status.success(), "orphaned daemon exited with {status}");
    assert_gone(opened_pid).await;
}

#[tokio::test]
async fn bridge_exits_promptly_when_server_closes_socket_while_stdin_stays_open() {
    let mut host = Host::start().await;
    let mut client = host.client().await;
    let mut events = client
        .subscribe_events()
        .expect("multiplexed client must expose transport events");

    // Terminate the daemon while `client` still keeps the bridge's stdin pipe open.
    assert!(client.shutdown_if_idle().await.unwrap());
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while host.process.try_wait().unwrap().is_none() {
        assert!(Instant::now() < exit_deadline, "daemon did not exit");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // `connect-local` must flush and exit immediately on server EOF instead of blocking
    // in Tokio runtime shutdown on `tokio::io::stdin()` (which used to keep stdout open
    // and turn disconnects into 25-second RPC timeouts).
    let disconnected = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Ok(continue_client::TransportEvent::Disconnected(_)) | Err(_) => return,
                Ok(continue_client::TransportEvent::Server(_)) => {}
            }
        }
    })
    .await;
    assert!(
        disconnected.is_ok(),
        "bridge failed to close stdout promptly after daemon exit"
    );

    let started = Instant::now();
    let err = client.request(Request::Projects).await.unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "post-exit RPC waited too long: {:?}",
        started.elapsed()
    );
    assert!(
        !err.to_string().contains("超时"),
        "expected immediate disconnect error, got timeout: {err:#}"
    );
}
